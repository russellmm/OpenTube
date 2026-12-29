//! Authenticated localhost-only HTTP media & manifest proxy (`127.0.0.1:0`).
//!
//! Proxying media segments, DASH manifests, and captions through Rust eliminates
//! WebView CORS restrictions, ensures consistent YouTube `Referer`/`Origin`/`Cookie`
//! headers, and surfaces upstream HTTP 403/429 responses cleanly for fallback detection.

use std::collections::{HashMap, VecDeque};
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

use crate::dash::{build_dash_mpd_for_session, DashMpdOptions};
use crate::dvr_store::DvrStore;
use crate::error::Result;
use crate::sabr_stream::{
    parse_http_range, DvrStatusSnapshot, SabrBackoffCallback, SabrDvrOptions, SabrSessionConfig,
    SabrSessionState,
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
    /// Content-bound WebPo PO token string (required by YouTube `/api/timedtext` when `exp=xpe`).
    pub po_token: Option<String>,
    pub sabr: Option<SabrSessionConfig>,
}

struct StoredSession {
    meta: RegisteredSession,
    sabr_state: Option<Arc<SabrSessionState>>,
    caption_cache: Arc<RwLock<HashMap<usize, String>>>,
}

struct ProxyState {
    addr: SocketAddr,
    token: String,
    http: reqwest::Client,
    sessions: RwLock<HashMap<String, StoredSession>>,
    session_order: RwLock<VecDeque<String>>,
    backoff_cb: StdRwLock<Option<ProxyBackoffCallback>>,
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
struct ManifestQuery {
    token: Option<String>,
    audio_only: Option<String>,
}

#[derive(Deserialize)]
struct StreamQuery {
    token: Option<String>,
    idx: Option<usize>,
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
        DvrStore::cleanup_stale_files();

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
            session_order: RwLock::new(VecDeque::new()),
            backoff_cb: StdRwLock::new(None),
        });

        let app = Router::new()
            .route("/health", get(handle_health))
            .route("/manifest/:session_id", get(handle_manifest))
            .route("/stream/:session_id/:itag", get(handle_stream))
            .route("/caption/:session_id/:index", get(handle_caption))
            .route("/dvr-status/:session_id", get(handle_dvr_status))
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

    /// Registers a playback session with default DVR options and returns `(session_id, manifest_url)`.
    pub async fn register_session(&self, session: RegisteredSession) -> (String, String) {
        self.register_session_with_dvr(session, SabrDvrOptions::default())
            .await
    }

    /// Registers a playback session with explicit RAM/Disk DVR buffer options and returns its
    /// unique `session_id` and manifest URL.
    pub async fn register_session_with_dvr(
        &self,
        session: RegisteredSession,
        dvr_options: SabrDvrOptions,
    ) -> (String, String) {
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
            Arc::new(SabrSessionState::with_options(
                cfg,
                dvr_options,
                Some(session_backoff_cb),
            ))
        });
        {
            let mut guard = self.state.sessions.write().await;
            let mut order = self.state.session_order.write().await;
            // Pause proactive DVR background prefetching on prior sessions so the newly opened
            // video gets 100% of network bandwidth, and retain at most 2 recent sessions so
            // large RAM buffers and ephemeral `.dvr` temp files are reclaimed promptly.
            for existing in guard.values() {
                if let Some(ref sabr) = existing.sabr_state {
                    sabr.pause_dvr_prefetch();
                }
            }
            while guard.len() >= 2 {
                if let Some(oldest) = order.pop_front() {
                    guard.remove(&oldest);
                } else if let Some(any_key) = guard.keys().next().cloned() {
                    guard.remove(&any_key);
                } else {
                    break;
                }
            }
            guard.insert(
                session_id.clone(),
                StoredSession {
                    meta: session,
                    sabr_state,
                    caption_cache: Arc::new(RwLock::new(HashMap::new())),
                },
            );
            order.push_back(session_id.clone());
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
        self.state
            .session_order
            .write()
            .await
            .retain(|id| id != session_id);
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

    pub fn stream_url_with_index(&self, session_id: &str, itag: u32, idx: usize) -> String {
        format!(
            "{}/stream/{session_id}/{itag}?token={}&idx={idx}",
            self.base_url(),
            self.token
        )
    }

    pub fn audio_manifest_url(&self, session_id: &str) -> String {
        format!(
            "{}/manifest/{session_id}?token={}&audio_only=1",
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

    pub fn dvr_status_url(&self, session_id: &str) -> String {
        format!(
            "{}/dvr-status/{session_id}?token={}",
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

fn authorize_token(state: &ProxyState, token: Option<&str>) -> bool {
    token.is_some_and(|tok| constant_time_eq(tok.as_bytes(), state.token.as_bytes()))
}

fn authorize(state: &ProxyState, q: &TokenQuery) -> bool {
    authorize_token(state, q.token.as_deref())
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

async fn handle_dvr_status(
    State(state): State<Arc<ProxyState>>,
    Path(session_id): Path<String>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !authorize(&state, &q) {
        return cors_error(StatusCode::FORBIDDEN);
    }
    let sabr_state = {
        let guard = state.sessions.read().await;
        match guard.get(&session_id) {
            Some(s) => s.sabr_state.clone(),
            None => return cors_error(StatusCode::NOT_FOUND),
        }
    };
    let snapshot = match sabr_state {
        Some(sabr) => sabr.dvr_status().await,
        None => DvrStatusSnapshot::default(),
    };
    let body = serde_json::to_string(&snapshot).unwrap_or_else(|_| "{}".to_string());
    let mut headers = cors_headers();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    (StatusCode::OK, headers, body).into_response()
}

async fn handle_manifest(
    State(state): State<Arc<ProxyState>>,
    Path(session_id): Path<String>,
    Query(q): Query<ManifestQuery>,
) -> Response {
    if !authorize_token(&state, q.token.as_deref()) {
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
    let audio_only = q
        .audio_only
        .as_deref()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let mpd = build_dash_mpd_for_session(
        session.duration_seconds,
        &session.formats,
        DashMpdOptions {
            allow_sabr_without_url: allow_sabr,
            audio_only,
        },
        |idx, fmt| {
            format!(
                "http://{bind_addr}/stream/{session_id}/{}?token={}&idx={idx}",
                fmt.itag, state.token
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
    Query(q): Query<StreamQuery>,
    req_headers: HeaderMap,
) -> Response {
    if !authorize_token(&state, q.token.as_deref()) {
        return cors_error(StatusCode::FORBIDDEN);
    }

    let (session, sabr_state) = {
        let guard = state.sessions.read().await;
        match guard.get(&session_id) {
            Some(s) => (s.meta.clone(), s.sabr_state.clone()),
            None => return cors_error(StatusCode::NOT_FOUND),
        }
    };

    let fmt = q
        .idx
        .and_then(|idx| session.formats.get(idx))
        .filter(|f| f.itag == itag)
        .or_else(|| session.formats.iter().find(|f| f.itag == itag));
    let Some(fmt) = fmt else {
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

fn build_caption_fetch_url(
    base_url: &str,
    fmt: &str,
    po_token: Option<&str>,
    client_version: Option<&str>,
    strip_variant: bool,
) -> String {
    let Ok(mut parsed) = url::Url::parse(base_url) else {
        return base_url.to_string();
    };
    let mut pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .filter(|(k, _)| {
            k != "fmt"
                && (!strip_variant || k != "variant")
                && k != "xorb"
                && k != "xobt"
                && k != "xovt"
        })
        .collect();
    if !fmt.is_empty() {
        pairs.push(("fmt".to_string(), fmt.to_string()));
    }
    if fmt == "json3" || fmt == "srv3" {
        pairs.push(("xorb".to_string(), "2".to_string()));
        pairs.push(("xobt".to_string(), "3".to_string()));
        pairs.push(("xovt".to_string(), "3".to_string()));
    }
    if let Some(pot) = po_token.filter(|p| !p.trim().is_empty()) {
        if !pairs.iter().any(|(k, _)| k == "pot") {
            pairs.push(("potc".to_string(), "1".to_string()));
            pairs.push(("pot".to_string(), pot.to_string()));
        }
        if !pairs.iter().any(|(k, _)| k == "c") {
            pairs.push(("c".to_string(), "WEB".to_string()));
        }
        if !pairs.iter().any(|(k, _)| k == "cplayer") {
            pairs.push(("cplayer".to_string(), "UNIPLAYER".to_string()));
        }
        if let Some(cver) = client_version.filter(|v| !v.trim().is_empty()) {
            if !pairs.iter().any(|(k, _)| k == "cver") {
                pairs.push(("cver".to_string(), cver.to_string()));
            }
        }
    }
    {
        let mut qp = parsed.query_pairs_mut();
        qp.clear();
        for (k, v) in pairs {
            qp.append_pair(&k, &v);
        }
    }
    parsed.to_string()
}

fn extract_query_param(raw_url: &str, key: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url).ok()?;
    parsed
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

fn pick_matching_caption_base_url(
    player_json: &serde_json::Value,
    language_code: &str,
    is_auto_generated: bool,
    tlang: Option<&str>,
) -> Option<String> {
    let tracks = player_json
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(serde_json::Value::as_array)?;

    let target_lang = language_code.trim().to_ascii_lowercase();
    let extract = |item: &serde_json::Value| -> Option<(String, String, bool)> {
        let base_url = item.get("baseUrl")?.as_str()?.trim();
        if base_url.is_empty() {
            return None;
        }
        let lang = item
            .get("languageCode")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let is_asr = item.get("kind").and_then(serde_json::Value::as_str) == Some("asr");
        Some((base_url.to_string(), lang, is_asr))
    };

    let parsed: Vec<(String, String, bool)> = tracks.iter().filter_map(extract).collect();
    let chosen = parsed
        .iter()
        .find(|(_, lang, is_asr)| *lang == target_lang && *is_asr == is_auto_generated)
        .or_else(|| parsed.iter().find(|(_, lang, _)| *lang == target_lang))
        .or_else(|| {
            let base_lang = target_lang.split('-').next().unwrap_or(&target_lang);
            parsed.iter().find(|(_, lang, _)| {
                lang.split('-').next().unwrap_or(lang.as_str()) == base_lang
            })
        })?;

    let mut base_url = chosen.0.clone();
    if let Some(tl) = tlang.filter(|t| !t.trim().is_empty()) {
        if let Ok(mut parsed_url) = url::Url::parse(&base_url) {
            if !parsed_url.query_pairs().any(|(k, _)| k == "tlang") {
                parsed_url.query_pairs_mut().append_pair("tlang", tl);
                base_url = parsed_url.to_string();
            }
        }
    }
    Some(base_url)
}

async fn fetch_mobile_innertube_caption_vtt(
    http: &reqwest::Client,
    video_id: &str,
    track: &CaptionTrack,
) -> Option<String> {
    let tlang = extract_query_param(&track.url, "tlang");

    let clients = [
        (
            "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_1 like Mac OS X)",
            serde_json::json!({
                "videoId": video_id,
                "context": {
                    "client": {
                        "clientName": "IOS",
                        "clientVersion": "20.10.4",
                        "deviceModel": "iPhone16,2",
                        "osName": "iPhone",
                        "osVersion": "18.3.1.22D72",
                        "hl": "en",
                        "gl": "US"
                    }
                }
            }),
        ),
        (
            "com.google.android.youtube/20.10.38 (Linux; U; Android 14) gzip",
            serde_json::json!({
                "videoId": video_id,
                "context": {
                    "client": {
                        "clientName": "ANDROID",
                        "clientVersion": "20.10.38",
                        "androidSdkVersion": 34,
                        "osName": "Android",
                        "osVersion": "14",
                        "hl": "en",
                        "gl": "US"
                    }
                }
            }),
        ),
    ];

    for (ua, payload) in clients {
        let resp = match http
            .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
            .header(header::USER_AGENT, ua)
            .header(header::CONTENT_TYPE, "application/json")
            .json(&payload)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            _ => continue,
        };
        let Ok(json) = resp.json::<serde_json::Value>().await else {
            continue;
        };
        let Some(base_url) = pick_matching_caption_base_url(
            &json,
            &track.language_code,
            track.is_auto_generated,
            tlang.as_deref(),
        ) else {
            continue;
        };

        for fmt in ["json3", "vtt", ""] {
            let fetch_url = build_caption_fetch_url(&base_url, fmt, None, None, false);
            let Ok(cap_resp) = http
                .get(&fetch_url)
                .header(header::USER_AGENT, ua)
                .send()
                .await
            else {
                continue;
            };
            if !cap_resp.status().is_success() {
                continue;
            }
            let body = cap_resp.text().await.unwrap_or_default();
            if let Some(vtt) = normalize_caption_to_vtt(&body) {
                return Some(vtt);
            }
        }
    }

    None
}

fn format_vtt_timestamp(ms: i64) -> String {
    let clamped = ms.max(0) as u64;
    let hours = clamped / 3_600_000;
    let mins = (clamped % 3_600_000) / 60_000;
    let secs = (clamped % 60_000) / 1_000;
    let millis = clamped % 1_000;
    format!("{hours:02}:{mins:02}:{secs:02}.{millis:03}")
}

fn json3_to_webvtt(raw: &str) -> Option<String> {
    let root: serde_json::Value = serde_json::from_str(raw).ok()?;
    let events = root.get("events")?.as_array()?;
    let mut vtt = String::from("WEBVTT\n\n");
    let mut cues = 0usize;

    for (idx, ev) in events.iter().enumerate() {
        let Some(start_ms) = ev.get("tStartMs").and_then(serde_json::Value::as_i64) else {
            continue;
        };
        let Some(segs) = ev.get("segs").and_then(serde_json::Value::as_array) else {
            continue;
        };
        let text: String = segs
            .iter()
            .filter_map(|s| s.get("utf8").and_then(serde_json::Value::as_str))
            .collect();
        let cleaned = text.replace('\r', "").trim().to_string();
        if cleaned.is_empty() {
            continue;
        }
        let mut dur_ms = ev
            .get("dDurationMs")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(2_500)
            .max(200);
        // Cap overlapping auto-generated rolling cues at the next non-empty event start
        // so cues stay crisp and readable instead of stacking multiple lines.
        if let Some(next_start) = events[idx + 1..].iter().find_map(|nev| {
            let has_text = nev
                .get("segs")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|s| {
                    s.iter()
                        .filter_map(|x| x.get("utf8").and_then(serde_json::Value::as_str))
                        .any(|t| !t.trim().is_empty())
                });
            if has_text {
                nev.get("tStartMs").and_then(serde_json::Value::as_i64)
            } else {
                None
            }
        }) {
            if next_start > start_ms && start_ms + dur_ms > next_start {
                dur_ms = (next_start - start_ms).max(200);
            }
        }
        let end_ms = start_ms + dur_ms;
        vtt.push_str(&format!(
            "{} --> {}\n{}\n\n",
            format_vtt_timestamp(start_ms),
            format_vtt_timestamp(end_ms),
            cleaned
        ));
        cues += 1;
    }

    if cues > 0 {
        Some(vtt)
    } else {
        None
    }
}

fn decode_xml_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&#10;", "\n")
}

fn extract_xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')?;
    Some(&tag[start..start + end])
}

fn xml_to_webvtt(raw: &str) -> Option<String> {
    let mut vtt = String::from("WEBVTT\n\n");
    let mut cues = 0usize;
    let mut rest = raw;

    // Support both legacy `<text start="1.2" dur="3.4">...</text>` and srv3 `<p t="1200" d="3400">...</p>`.
    for (open_pat, close_pat, millis_mode) in [("<text ", "</text>", false), ("<p ", "</p>", true)]
    {
        let mut cursor = rest;
        while let Some(open_idx) = cursor.find(open_pat) {
            let after_open = &cursor[open_idx..];
            let Some(gt_idx) = after_open.find('>') else {
                break;
            };
            let tag = &after_open[..gt_idx];
            let body_start = &after_open[gt_idx + 1..];
            let Some(close_idx) = body_start.find(close_pat) else {
                break;
            };
            let inner = &body_start[..close_idx];
            cursor = &body_start[close_idx + close_pat.len()..];

            let (start_ms, dur_ms) = if millis_mode {
                let s = extract_xml_attr(tag, "t").and_then(|v| v.parse::<i64>().ok());
                let d = extract_xml_attr(tag, "d")
                    .and_then(|v| v.parse::<i64>().ok())
                    .unwrap_or(2_500);
                (s, d)
            } else {
                let s = extract_xml_attr(tag, "start")
                    .and_then(|v| v.parse::<f64>().ok())
                    .map(|sec| (sec * 1000.0).round() as i64);
                let d = extract_xml_attr(tag, "dur")
                    .and_then(|v| v.parse::<f64>().ok())
                    .map(|sec| (sec * 1000.0).round() as i64)
                    .unwrap_or(2_500);
                (s, d)
            };

            let Some(start_ms) = start_ms else {
                continue;
            };
            // Strip nested tags like `<s>word</s>` inside srv3 `<p>` elements.
            let mut stripped = String::with_capacity(inner.len());
            let mut in_tag = false;
            for ch in inner.chars() {
                match ch {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    _ if !in_tag => stripped.push(ch),
                    _ => {}
                }
            }
            let text = decode_xml_entities(&stripped).trim().to_string();
            if text.is_empty() {
                continue;
            }
            vtt.push_str(&format!(
                "{} --> {}\n{}\n\n",
                format_vtt_timestamp(start_ms),
                format_vtt_timestamp(start_ms + dur_ms.max(200)),
                text
            ));
            cues += 1;
        }
        if cues > 0 {
            return Some(vtt);
        }
        rest = raw;
    }

    None
}

fn normalize_caption_to_vtt(body: &str) -> Option<String> {
    let trimmed = body.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("WEBVTT") {
        return Some(format!("{trimmed}\n"));
    }
    if trimmed.starts_with('{') {
        return json3_to_webvtt(trimmed);
    }
    if trimmed.starts_with('<') {
        return xml_to_webvtt(trimmed);
    }
    None
}

async fn handle_caption(
    State(state): State<Arc<ProxyState>>,
    Path((session_id, index)): Path<(String, usize)>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !authorize(&state, &q) {
        return cors_error(StatusCode::FORBIDDEN);
    }

    let (session, caption_cache) = {
        let guard = state.sessions.read().await;
        match guard.get(&session_id) {
            Some(s) => (s.meta.clone(), Arc::clone(&s.caption_cache)),
            None => return cors_error(StatusCode::NOT_FOUND),
        }
    };

    let Some(track) = session.captions.get(index) else {
        return cors_error(StatusCode::NOT_FOUND);
    };

    if let Some(cached) = caption_cache.read().await.get(&index).cloned() {
        let mut headers = cors_headers();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/vtt; charset=utf-8"),
        );
        return (StatusCode::OK, headers, cached).into_response();
    }

    let referer = format!("https://www.youtube.com/watch?v={}", session.video_id);
    let cookie = session
        .cookie_header
        .as_deref()
        .unwrap_or("SOCS=CAI; CONSENT=YES+");
    let po_token = session.po_token.as_deref();
    let client_version = session.sabr.as_ref().map(|s| s.client_version.as_str());

    // 1) Try YouTube's WEB timedtext URL first (with `c=WEB`, `xorb/xobt/xovt`, and `potc=1&pot=...`),
    //    preferring `json3` for clean non-overlapping cues before falling back to `vtt`.
    let attempts = [
        ("json3", false),
        ("vtt", false),
        ("json3", true),
        ("vtt", true),
    ];

    let mut last_status = StatusCode::BAD_GATEWAY;
    for (fmt, strip_variant) in attempts {
        let caption_url = build_caption_fetch_url(
            &track.url,
            fmt,
            po_token,
            client_version,
            strip_variant,
        );
        let upstream = match state
            .http
            .get(&caption_url)
            .header(header::USER_AGENT, &session.user_agent)
            .header(header::REFERER, &referer)
            .header(header::ORIGIN, "https://www.youtube.com")
            .header(header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .header(header::COOKIE, cookie)
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => continue,
        };

        last_status = StatusCode::from_u16(upstream.status().as_u16())
            .unwrap_or(StatusCode::BAD_GATEWAY);
        if !upstream.status().is_success() {
            continue;
        }
        let body = upstream.text().await.unwrap_or_default();
        if let Some(vtt) = normalize_caption_to_vtt(&body) {
            caption_cache.write().await.insert(index, vtt.clone());
            let mut headers = cors_headers();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/vtt; charset=utf-8"),
            );
            return (StatusCode::OK, headers, vtt).into_response();
        }
    }

    // 2) Fallback: fetch clean non-`exp=xpe` captionTracks via InnerTube IOS/ANDROID player API.
    if let Some(vtt) = fetch_mobile_innertube_caption_vtt(&state.http, &session.video_id, track).await
    {
        caption_cache.write().await.insert(index, vtt.clone());
        let mut headers = cors_headers();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/vtt; charset=utf-8"),
        );
        return (StatusCode::OK, headers, vtt).into_response();
    }

    eprintln!(
        "[OpenTube Caption] video={} lang={} returned empty/unparseable timedtext (status={}, has_pot={})",
        session.video_id,
        track.language_code,
        last_status,
        po_token.is_some()
    );
    let mut headers = cors_headers();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/vtt; charset=utf-8"),
    );
    (StatusCode::OK, headers, "WEBVTT\n\n").into_response()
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
                    ..Default::default()
                }],
                captions: vec![],
                user_agent: "OpenTube/0.1".into(),
                send_browser_headers: false,
                cookie_header: None,
                po_token: None,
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

    #[test]
    fn builds_timedtext_url_with_po_token_and_converts_json3_and_xml_to_vtt() {
        let url = build_caption_fetch_url(
            "https://www.youtube.com/api/timedtext?v=XdKl2HGeP0o&exp=xpe&lang=en&variant=timing-optimized",
            "json3",
            Some("MnABC+123/=="),
            Some("2.20261220.00.00"),
            false,
        );
        assert!(url.contains("fmt=json3"));
        assert!(url.contains("xorb=2"));
        assert!(url.contains("xobt=3"));
        assert!(url.contains("xovt=3"));
        assert!(url.contains("potc=1"));
        assert!(url.contains("pot=MnABC%2B123%2F%3D%3D"));
        assert!(url.contains("c=WEB"));
        assert!(url.contains("cver=2.20261220.00.00"));
        assert!(url.contains("variant=timing-optimized"));

        let stripped = build_caption_fetch_url(
            "https://www.youtube.com/api/timedtext?v=XdKl2HGeP0o&lang=en&variant=timing-optimized",
            "vtt",
            Some("tok"),
            None,
            true,
        );
        assert!(!stripped.contains("variant="));
        assert!(stripped.contains("fmt=vtt"));
        assert!(!stripped.contains("xorb="));

        let json3 = r#"{"events":[{"tStartMs":1000,"dDurationMs":3000,"segs":[{"utf8":"Hello "},{"utf8":"world"}]},{"tStartMs":2500,"dDurationMs":2000,"segs":[{"utf8":"Second line"}]}]}"#;
        let vtt = normalize_caption_to_vtt(json3).expect("json3 -> vtt");
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:01.000 --> 00:00:02.500\nHello world"));
        assert!(vtt.contains("00:00:02.500 --> 00:00:04.500\nSecond line"));

        let xml = r#"<transcript><text start="1.5" dur="2.0">Hi &amp; welcome</text></transcript>"#;
        let xml_vtt = normalize_caption_to_vtt(xml).expect("xml -> vtt");
        assert!(xml_vtt.contains("00:00:01.500 --> 00:00:03.500\nHi & welcome"));

        let player_json = serde_json::json!({
            "captions": {
                "playerCaptionsTracklistRenderer": {
                    "captionTracks": [
                        {"baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=en&kind=asr", "languageCode": "en", "kind": "asr"},
                        {"baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=ja&kind=asr", "languageCode": "ja", "kind": "asr"}
                    ]
                }
            }
        });
        let matched = pick_matching_caption_base_url(&player_json, "en", true, None).unwrap();
        assert!(matched.contains("lang=en"));
        let matched_ja = pick_matching_caption_base_url(&player_json, "ja", true, Some("fr")).unwrap();
        assert!(matched_ja.contains("lang=ja"));
        assert!(matched_ja.contains("tlang=fr"));
    }
}
