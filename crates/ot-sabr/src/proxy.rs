//! Authenticated localhost-only HTTP media & manifest proxy (`127.0.0.1:0`).
//!
//! Proxying media segments, DASH manifests, and captions through Rust eliminates
//! WebView CORS restrictions, ensures consistent YouTube `Referer`/`Origin`/`Cookie`
//! headers, and surfaces upstream HTTP 403/429 responses cleanly for fallback detection.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use uuid::Uuid;

use ot_domain::{CaptionTrack, StreamFormat};

use crate::dash::build_dash_mpd_with_options;
use crate::error::Result;
use crate::sabr_stream::{
    parse_http_range, SabrBackoffCallback, SabrSessionConfig, SabrSessionState,
};

/// Callback invoked when a proxied SABR session waits on a server-imposed backoff timer
/// (`(video_id, remaining_ms)`, with `0` once the wait clears).
pub type ProxyBackoffCallback = Arc<dyn Fn(&str, u64) + Send + Sync>;

/// Playback session data registered with the localhost media proxy.
#[derive(Debug, Clone)]
pub struct RegisteredSession {
    pub video_id: String,
    pub title: String,
    pub author: String,
    pub thumbnail_url: Option<String>,
    pub is_live: bool,
    pub is_upcoming: bool,
    pub duration_seconds: i64,
    pub formats: Vec<StreamFormat>,
    pub captions: Vec<CaptionTrack>,
    pub user_agent: String,
    pub send_browser_headers: bool,
    pub cookie_header: Option<String>,
    pub sabr: Option<SabrSessionConfig>,
}

struct StoredSession {
    meta: RegisteredSession,
    sabr_state: Option<Arc<SabrSessionState>>,
}

struct ProxyState {
    addr: SocketAddr,
    token: String,
    http: reqwest::Client,
    sessions: RwLock<HashMap<String, StoredSession>>,
    backoff_cb: StdRwLock<Option<ProxyBackoffCallback>>,
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

/// Running loopback media proxy server bound strictly to `127.0.0.1`.
pub struct MediaProxyServer {
    addr: SocketAddr,
    token: String,
    state: Arc<ProxyState>,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl MediaProxyServer {
    /// Starts the proxy server on `127.0.0.1:0` with a fresh random access token.
    pub async fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let token = Uuid::new_v4().to_string();

        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .tcp_keepalive(Some(Duration::from_secs(15)))
            .pool_idle_timeout(Duration::from_secs(60))
            .build()?;
        let state = Arc::new(ProxyState {
            addr,
            token: token.clone(),
            http,
            sessions: RwLock::new(HashMap::new()),
            backoff_cb: StdRwLock::new(None),
        });

        let app = Router::new()
            .route("/health", get(handle_health))
            .route("/manifest/:session_id", get(handle_manifest))
            .route("/stream/:session_id/:itag", get(handle_stream))
            .route("/caption/:session_id/:index", get(handle_caption))
            .with_state(Arc::clone(&state));

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        Ok(Self {
            addr,
            token,
            state,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Installs a listener notified whenever any SABR session pauses for a server backoff timer.
    pub fn set_backoff_callback(&self, cb: ProxyBackoffCallback) {
        if let Ok(mut guard) = self.state.backoff_cb.write() {
            *guard = Some(cb);
        }
    }

    /// Registers a playback session and returns its unique `session_id` and manifest URL.
    pub async fn register_session(&self, session: RegisteredSession) -> (String, String) {
        let session_id = Uuid::new_v4().to_string();
        let state_for_cb = Arc::clone(&self.state);
        let vid_for_cb = session.video_id.clone();
        let session_backoff_cb: SabrBackoffCallback = Arc::new(move |remaining_ms| {
            let cb = state_for_cb
                .backoff_cb
                .read()
                .ok()
                .and_then(|g| g.clone());
            if let Some(cb) = cb {
                cb(&vid_for_cb, remaining_ms);
            }
        });
        let sabr_state = session.sabr.clone().map(|cfg| {
            Arc::new(SabrSessionState::with_backoff_callback(
                cfg,
                Some(session_backoff_cb),
            ))
        });
        {
            let mut guard = self.state.sessions.write().await;
            // Keep memory bounded by retaining only the latest few active sessions.
            if guard.len() >= 16 {
                if let Some(oldest) = guard.keys().next().cloned() {
                    guard.remove(&oldest);
                }
            }
            guard.insert(
                session_id.clone(),
                StoredSession {
                    meta: session,
                    sabr_state,
                },
            );
        }
        let manifest_url = format!(
            "{}/manifest/{session_id}?token={}",
            self.base_url(),
            self.token
        );
        (session_id, manifest_url)
    }

    pub async fn remove_session(&self, session_id: &str) {
        self.state.sessions.write().await.remove(session_id);
    }

    pub async fn get_session(&self, session_id: &str) -> Option<RegisteredSession> {
        self.state
            .sessions
            .read()
            .await
            .get(session_id)
            .map(|s| s.meta.clone())
    }

    pub fn stream_url(&self, session_id: &str, itag: u32) -> String {
        format!(
            "{}/stream/{session_id}/{itag}?token={}",
            self.base_url(),
            self.token
        )
    }

    pub fn caption_url(&self, session_id: &str, index: usize) -> String {
        format!(
            "{}/caption/{session_id}/{index}?token={}",
            self.base_url(),
            self.token
        )
    }
}

impl Drop for MediaProxyServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn authorize(state: &ProxyState, q: &TokenQuery) -> bool {
    q.token
        .as_deref()
        .is_some_and(|tok| constant_time_eq(tok.as_bytes(), state.token.as_bytes()))
}

fn cors_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Range"),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("Content-Length, Content-Range, Accept-Ranges"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers
}

fn cors_error(status: StatusCode) -> Response {
    (status, cors_headers()).into_response()
}

async fn handle_health(
    State(state): State<Arc<ProxyState>>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !authorize(&state, &q) {
        return cors_error(StatusCode::FORBIDDEN);
    }
    (StatusCode::OK, cors_headers(), "ok").into_response()
}

async fn handle_manifest(
    State(state): State<Arc<ProxyState>>,
    Path(session_id): Path<String>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !authorize(&state, &q) {
        return cors_error(StatusCode::FORBIDDEN);
    }

    let session = {
        let guard = state.sessions.read().await;
        guard.get(&session_id).map(|s| s.meta.clone())
    };

    let Some(session) = session else {
        return cors_error(StatusCode::NOT_FOUND);
    };

    // Always anchor manifest URLs strictly to our bound loopback address (ignore untrusted Host headers).
    let bind_addr = state.addr;
    let allow_sabr = session.sabr.is_some();
    let mpd = build_dash_mpd_with_options(
        session.duration_seconds,
        &session.formats,
        allow_sabr,
        |itag| {
            format!(
                "http://{bind_addr}/stream/{session_id}/{itag}?token={}",
                state.token
            )
        },
    );

    let mut headers = cors_headers();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/dash+xml"),
    );
    (StatusCode::OK, headers, mpd).into_response()
}

async fn handle_stream(
    State(state): State<Arc<ProxyState>>,
    Path((session_id, itag)): Path<(String, u32)>,
    Query(q): Query<TokenQuery>,
    req_headers: HeaderMap,
) -> Response {
    if !authorize(&state, &q) {
        return cors_error(StatusCode::FORBIDDEN);
    }

    let (session, sabr_state) = {
        let guard = state.sessions.read().await;
        match guard.get(&session_id) {
            Some(s) => (s.meta.clone(), s.sabr_state.clone()),
            None => return cors_error(StatusCode::NOT_FOUND),
        }
    };

    let Some(fmt) = session.formats.iter().find(|f| f.itag == itag) else {
        return cors_error(StatusCode::NOT_FOUND);
    };

    if fmt.url.is_empty() {
        // Route through SABR UMP streaming engine when no direct URL is present.
        let Some(sabr_arc) = sabr_state else {
            return cors_error(StatusCode::BAD_GATEWAY);
        };
        let range = req_headers
            .get(header::RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_http_range);
        let slice = match sabr_arc
            .fetch_byte_range(
                &state.http,
                fmt,
                range,
                &session.user_agent,
                session.cookie_header.as_deref(),
            )
            .await
        {
            Ok(s) => s,
            Err(err) => {
                eprintln!(
                    "[OpenTube SABR] video={} itag={} range={:?} failed: {err}",
                    session.video_id, fmt.itag, range
                );
                return cors_error(StatusCode::BAD_GATEWAY);
            }
        };

        let mut headers = cors_headers();
        let mime_only = fmt
            .mime_type
            .split(';')
            .next()
            .unwrap_or("application/octet-stream")
            .trim();
        if let Ok(v) = HeaderValue::from_str(mime_only) {
            headers.insert(header::CONTENT_TYPE, v);
        }
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(v) = HeaderValue::from_str(&slice.bytes.len().to_string()) {
            headers.insert(header::CONTENT_LENGTH, v);
        }

        let status = if slice.is_partial && !slice.bytes.is_empty() {
            let end = slice.start.saturating_add(slice.bytes.len() as u64 - 1);
            let total_str = slice
                .total_length
                .map(|t| t.to_string())
                .unwrap_or_else(|| "*".to_string());
            if let Ok(v) = HeaderValue::from_str(&format!("bytes {}-{}/{total_str}", slice.start, end)) {
                headers.insert(header::CONTENT_RANGE, v);
            }
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        };

        return (status, headers, slice.bytes).into_response();
    }

    let build_upstream = || {
        let mut req = state
            .http
            .get(&fmt.url)
            .header(header::USER_AGENT, &session.user_agent);

        if session.send_browser_headers {
            req = req
                .header(header::REFERER, "https://www.youtube.com/")
                .header(header::ORIGIN, "https://www.youtube.com");
        }

        if let Some(range) = req_headers.get(header::RANGE) {
            req = req.header(header::RANGE, range);
        }

        if let Some(cookie) = &session.cookie_header {
            req = req.header(header::COOKIE, cookie);
        }

        req
    };

    let upstream = match build_upstream().send().await {
        Ok(resp) => resp,
        Err(_) => match build_upstream().send().await {
            Ok(resp) => resp,
            Err(err) => {
                eprintln!(
                    "[OpenTube Proxy] direct stream video={} itag={} failed: {err}",
                    session.video_id, fmt.itag
                );
                return cors_error(StatusCode::BAD_GATEWAY);
            }
        },
    };

    let status = StatusCode::from_u16(upstream.status().as_u16())
        .unwrap_or(StatusCode::BAD_GATEWAY);
    let mut headers = cors_headers();
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
    ] {
        if let Some(val) = upstream.headers().get(&name) {
            headers.insert(name, val.clone());
        }
    }

    let stream = upstream.bytes_stream();
    (status, headers, Body::from_stream(stream)).into_response()
}

async fn handle_caption(
    State(state): State<Arc<ProxyState>>,
    Path((session_id, index)): Path<(String, usize)>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !authorize(&state, &q) {
        return cors_error(StatusCode::FORBIDDEN);
    }

    let session = {
        let guard = state.sessions.read().await;
        guard.get(&session_id).map(|s| s.meta.clone())
    };

    let Some(session) = session else {
        return cors_error(StatusCode::NOT_FOUND);
    };

    let Some(track) = session.captions.get(index) else {
        return cors_error(StatusCode::NOT_FOUND);
    };

    let caption_url = if track.url.contains("fmt=") {
        track.url.clone()
    } else if track.url.contains('?') {
        format!("{}&fmt=vtt", track.url)
    } else {
        format!("{}?fmt=vtt", track.url)
    };

    let upstream = match state
        .http
        .get(&caption_url)
        .header(header::USER_AGENT, &session.user_agent)
        .header(header::REFERER, "https://www.youtube.com/sw.js")
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return cors_error(StatusCode::BAD_GATEWAY),
    };

    let status = StatusCode::from_u16(upstream.status().as_u16())
        .unwrap_or(StatusCode::BAD_GATEWAY);
    let body = upstream.text().await.unwrap_or_default();
    let mut headers = cors_headers();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/vtt; charset=utf-8"),
    );
    (status, headers, body).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn proxy_enforces_token_and_serves_dash_manifest() {
        let server = MediaProxyServer::start().await.expect("start proxy");
        let client = reqwest::Client::new();

        // Unauthorized request must be rejected with 403.
        let unauth = client
            .get(format!("{}/health", server.base_url()))
            .send()
            .await
            .expect("health unauth");
        assert_eq!(unauth.status(), StatusCode::FORBIDDEN);

        // Authorized health check succeeds.
        let auth = client
            .get(format!("{}/health?token={}", server.base_url(), server.token()))
            .send()
            .await
            .expect("health auth");
        assert_eq!(auth.status(), StatusCode::OK);

        // Register a session and fetch its DASH manifest.
        let (_sid, manifest_url) = server
            .register_session(RegisteredSession {
                video_id: "dQw4w9WgXcQ".into(),
                title: "Test Video".into(),
                author: "Test Channel".into(),
                thumbnail_url: None,
                is_live: false,
                is_upcoming: false,
                duration_seconds: 212,
                formats: vec![StreamFormat {
                    itag: 248,
                    url: "https://example.com/video".into(),
                    mime_type: "video/webm; codecs=\"vp9\"".into(),
                    quality_label: Some("1080p".into()),
                    width: Some(1920),
                    height: Some(1080),
                    fps: Some(30),
                    bitrate: Some(2_500_000),
                    has_video: true,
                    has_audio: false,
                    init_range: Some((0, 740)),
                    index_range: Some((741, 1064)),
                    last_modified: None,
                    xtags: None,
                    content_length: None,
                }],
                captions: vec![],
                user_agent: "OpenTube/0.1".into(),
                send_browser_headers: false,
                cookie_header: None,
                sabr: None,
            })
            .await;

        let resp = client.get(&manifest_url).send().await.expect("manifest");
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let xml = resp.text().await.expect("manifest body");
        assert!(xml.contains("<MPD"));
        assert!(xml.contains(&format!("http://{}/stream/", server.addr())));
        assert!(xml.contains("248"));
    }
}
