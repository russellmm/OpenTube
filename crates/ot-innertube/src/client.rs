//! Async InnerTube HTTP client supporting both anonymous and signed-in YouTube sessions.

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, COOKIE, ORIGIN, REFERER, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use ot_account::AccountManager;
use ot_domain::{
    ChannelAbout, ChannelDetails, ChannelHome, ChannelVideoSort, PlaylistSummary, SearchFilters,
    SearchResults, VideoDetails, VideoSummary,
};

use crate::error::{InnerTubeError, Result};
use crate::parsers::{
    encode_search_filters, extract_about_token, parse_channel_about_response,
    parse_channel_home_response, parse_channel_response, parse_playlist_response,
    parse_search_response, parse_watch_payload,
};
use crate::rss::parse_channel_rss_xml;

const WEB_CLIENT_NAME: &str = "WEB";
const WEB_CLIENT_NAME_HEADER: &str = "1";
const WEB_CLIENT_VERSION: &str = "2.20261201.00.00";
const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const IOS_CLIENT_NAME: &str = "IOS";
const IOS_CLIENT_NAME_HEADER: &str = "5";
const IOS_CLIENT_VERSION: &str = "20.10.4";
const IOS_USER_AGENT: &str =
    "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";

const ANDROID_VR_CLIENT_NAME: &str = "ANDROID_VR";
const ANDROID_VR_CLIENT_NAME_HEADER: &str = "28";
const ANDROID_VR_CLIENT_VERSION: &str = "1.60.19";
const ANDROID_VR_USER_AGENT: &str =
    "com.google.android.apps.youtube.vr.oculus/1.60.19 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip";

const ANON_CONSENT_COOKIE: &str = "SOCS=CAI; CONSENT=YES+";

/// Optional credentials snapshot taken from `AccountManager` for outgoing YouTube requests.
#[derive(Debug, Clone, Default)]
pub struct AccountCredentials {
    pub cookie_header: Option<String>,
    pub authorization_header: Option<String>,
}

impl AccountCredentials {
    pub fn from_manager(mgr: &mut AccountManager) -> Self {
        Self {
            cookie_header: mgr.cookie_header(),
            authorization_header: mgr.authorization_header(),
        }
    }

    pub fn is_signed_in(&self) -> bool {
        self.cookie_header.is_some() && self.authorization_header.is_some()
    }
}

/// SABR streaming metadata returned by `/youtubei/v1/player` when available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SabrMetadata {
    pub server_abr_streaming_url: String,
    pub ustreamer_config: Option<String>,
}

/// WebPo / BotGuard challenge returned by `/youtubei/v1/att/get`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebPoChallenge {
    pub visitor_data: String,
    pub challenge: String,
    pub interpreter_url: String,
    pub program: String,
    pub global_name: String,
    pub client_experiments_state_blob: Option<String>,
}

/// Complete resolved watch payload returned by `InnerTubeClient::watch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchPayload {
    pub details: VideoDetails,
    pub playability_status: String,
    pub playability_reason: Option<String>,
    pub hls_manifest_url: Option<String>,
    pub sabr: Option<SabrMetadata>,
    pub stream_user_agent: String,
    pub send_browser_headers: bool,
}

/// Paginated YouTube playlist page.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistPage {
    pub summary: PlaylistSummary,
    pub videos: Vec<VideoSummary>,
    pub continuation: Option<String>,
}

/// Stateless, privacy-respecting InnerTube HTTP client (`cookie_store(false)`).
#[derive(Clone)]
pub struct InnerTubeClient {
    http: reqwest::Client,
    user_agent: String,
}

impl InnerTubeClient {
    pub fn new() -> Result<Self> {
        Self::with_user_agent(DEFAULT_USER_AGENT)
    }

    pub fn with_user_agent(user_agent: impl Into<String>) -> Result<Self> {
        let http = reqwest::Client::builder().build()?;
        Ok(Self {
            http,
            user_agent: user_agent.into(),
        })
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    fn base_context(&self) -> Value {
        json!({
            "client": {
                "clientName": WEB_CLIENT_NAME,
                "clientVersion": WEB_CLIENT_VERSION,
                "hl": "en",
                "gl": "US",
                "userAgent": self.user_agent,
            }
        })
    }

    fn build_headers(&self, creds: &AccountCredentials) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Ok(ua) = HeaderValue::from_str(&self.user_agent) {
            headers.insert(USER_AGENT, ua);
        }
        headers.insert(REFERER, HeaderValue::from_static("https://www.youtube.com/"));
        headers.insert(ORIGIN, HeaderValue::from_static("https://www.youtube.com"));
        headers.insert(
            "X-Youtube-Client-Name",
            HeaderValue::from_static(WEB_CLIENT_NAME_HEADER),
        );
        headers.insert(
            "X-Youtube-Client-Version",
            HeaderValue::from_static(WEB_CLIENT_VERSION),
        );
        headers.insert("Sec-Fetch-Site", HeaderValue::from_static("same-origin"));
        headers.insert("Sec-Fetch-Mode", HeaderValue::from_static("same-origin"));

        if let (Some(cookie), Some(auth)) = (&creds.cookie_header, &creds.authorization_header) {
            if let Ok(v) = HeaderValue::from_str(cookie) {
                headers.insert(COOKIE, v);
            }
            if let Ok(v) = HeaderValue::from_str(auth) {
                headers.insert(AUTHORIZATION, v);
            }
            headers.insert(
                "X-Youtube-Bootstrap-Logged-In",
                HeaderValue::from_static("true"),
            );
        } else {
            headers.insert(COOKIE, HeaderValue::from_static(ANON_CONSENT_COOKIE));
            headers.insert(
                "X-Youtube-Bootstrap-Logged-In",
                HeaderValue::from_static("false"),
            );
        }

        headers
    }

    async fn post_innertube(
        &self,
        endpoint: &str,
        body: &Value,
        creds: &AccountCredentials,
    ) -> Result<Value> {
        let url = format!("https://www.youtube.com/youtubei/v1/{endpoint}?prettyPrint=false");
        let resp = self
            .http
            .post(&url)
            .headers(self.build_headers(creds))
            .json(body)
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(InnerTubeError::HttpStatus {
                status: status.as_u16(),
                body: text,
            });
        }
        Ok(serde_json::from_str(&text)?)
    }

    /// Searches YouTube for videos, channels, and playlists with optional filters.
    pub async fn search(
        &self,
        query: &str,
        filters: Option<&SearchFilters>,
        continuation: Option<&str>,
        creds: &AccountCredentials,
    ) -> Result<SearchResults> {
        let body = match continuation {
            Some(tok) => json!({
                "context": self.base_context(),
                "continuation": tok,
            }),
            None => {
                let mut obj = json!({
                    "context": self.base_context(),
                    "query": query,
                });
                if let Some(params) = filters.and_then(encode_search_filters) {
                    obj["params"] = json!(params);
                }
                obj
            }
        };

        let json = self.post_innertube("search", &body, creds).await?;
        let (items, next_continuation) = parse_search_response(&json);
        Ok(SearchResults {
            query: query.to_string(),
            items,
            continuation: next_continuation,
        })
    }

    /// Fetches YouTube search autocomplete suggestions (truncated to 100 chars).
    pub async fn search_suggestions(&self, query: &str) -> Result<Vec<String>> {
        if query.is_empty() || query.len() > 100 {
            return Ok(Vec::new());
        }
        let resp = self
            .http
            .get("https://suggestqueries-clients6.youtube.com/complete/search")
            .query(&[
                ("client", "youtube"),
                ("ds", "yt"),
                ("q", query),
                ("xhr", "t"),
            ])
            .header(USER_AGENT, &self.user_agent)
            .send()
            .await?;

        if !resp.status().is_success() {
            return Ok(Vec::new());
        }

        let json: Value = resp.json().await?;
        let suggestions = json
            .get(1)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|entry| entry.get(0).and_then(Value::as_str).map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        Ok(suggestions)
    }

    /// Resolves a channel handle (e.g. `@rustlang`) to a `UC...` browse ID.
    pub async fn resolve_channel_id(
        &self,
        id_or_handle: &str,
        creds: &AccountCredentials,
    ) -> Result<String> {
        let trimmed = id_or_handle.trim();
        if trimmed.starts_with("UC") && !trimmed.contains('/') {
            return Ok(trimmed.to_string());
        }

        let handle = if trimmed.starts_with('@') {
            trimmed.to_string()
        } else {
            format!("@{trimmed}")
        };
        let body = json!({
            "context": self.base_context(),
            "url": format!("https://www.youtube.com/{handle}"),
        });
        let resp = self
            .post_innertube("navigation/resolve_url", &body, creds)
            .await?;

        resp.pointer("/endpoint/browseEndpoint/browseId")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| {
                InnerTubeError::Parse(format!("Could not resolve channel handle {handle}"))
            })
    }

    /// Fetches a channel's metadata and Videos tab (supports `UC...` IDs or `@handles`)
    /// with optional sort order (`Newest`, `MostPopular`, `Oldest`) and pagination continuation.
    pub async fn channel(
        &self,
        id_or_handle: &str,
        sort: ChannelVideoSort,
        continuation: Option<&str>,
        fallback_name: Option<&str>,
        creds: &AccountCredentials,
    ) -> Result<ChannelDetails> {
        if let Some(tok) = continuation {
            let body = json!({
                "context": self.base_context(),
                "continuation": tok,
            });
            let json = self.post_innertube("browse", &body, creds).await?;
            return Ok(parse_channel_response(&json, id_or_handle, fallback_name, sort));
        }

        let browse_id = self.resolve_channel_id(id_or_handle, creds).await?;
        let body = json!({
            "context": self.base_context(),
            "browseId": browse_id,
            // Params for the "Videos" tab on YouTube channel pages.
            "params": "EgZ2aWRlb3PyBgQKAjoA",
        });

        let json = self.post_innertube("browse", &body, creds).await?;
        let mut details =
            parse_channel_response(&json, &browse_id, fallback_name, ChannelVideoSort::Newest);

        if sort != ChannelVideoSort::Newest {
            if let Some(sort_token) = details.sort_tokens.token_for(sort).map(ToString::to_string) {
                let sort_body = json!({
                    "context": self.base_context(),
                    "continuation": sort_token,
                });
                let sorted_json = self.post_innertube("browse", &sort_body, creds).await?;
                let sorted = parse_channel_response(
                    &sorted_json,
                    &details.channel_id,
                    Some(&details.name),
                    sort,
                );
                details.videos = sorted.videos;
                details.continuation = sorted.continuation;
                details.sort = sort;
                details.sort_tokens.merge_from(sorted.sort_tokens);
            }
        }

        Ok(details)
    }

    /// Fetches a channel's Home tab (featured video + curated shelves).
    pub async fn channel_home(
        &self,
        id_or_handle: &str,
        fallback_name: Option<&str>,
        creds: &AccountCredentials,
    ) -> Result<ChannelHome> {
        let browse_id = self.resolve_channel_id(id_or_handle, creds).await?;
        let body = json!({
            "context": self.base_context(),
            "browseId": browse_id,
            // Params for the "Home" / featured tab on YouTube channel pages.
            "params": "EghmZWF0dXJlZPIGBAoCMgA%3D",
        });
        let json = self.post_innertube("browse", &body, creds).await?;
        Ok(parse_channel_home_response(&json, &browse_id, fallback_name))
    }

    /// Fetches a channel's About details (description, stats, country, joined date, links).
    ///
    /// If `about_token` was already extracted from `ChannelDetails`, skips the initial browse
    /// round-trip and fetches the About continuation directly.
    pub async fn channel_about(
        &self,
        id_or_handle: &str,
        about_token: Option<&str>,
        creds: &AccountCredentials,
    ) -> Result<ChannelAbout> {
        let browse_id = self.resolve_channel_id(id_or_handle, creds).await?;

        if let Some(tok) = about_token.filter(|t| !t.is_empty()) {
            let body = json!({
                "context": self.base_context(),
                "continuation": tok,
            });
            let json = self.post_innertube("browse", &body, creds).await?;
            return Ok(parse_channel_about_response(&json, &browse_id));
        }

        // First load the channel header to obtain its About engagement-panel continuation token.
        let header_body = json!({
            "context": self.base_context(),
            "browseId": browse_id,
        });
        let header_json = self.post_innertube("browse", &header_body, creds).await?;
        if let Some(tok) = extract_about_token(&header_json) {
            let cont_body = json!({
                "context": self.base_context(),
                "continuation": tok,
            });
            let about_json = self.post_innertube("browse", &cont_body, creds).await?;
            return Ok(parse_channel_about_response(&about_json, &browse_id));
        }

        Ok(parse_channel_about_response(&header_json, &browse_id))
    }

    /// Fetches only a channel's avatar URL (used for backfilling CSV/OPML imported subscriptions).
    pub async fn fetch_channel_avatar(
        &self,
        channel_id: &str,
        creds: &AccountCredentials,
    ) -> Result<Option<String>> {
        let browse_id = self.resolve_channel_id(channel_id, creds).await?;
        let body = json!({
            "context": self.base_context(),
            "browseId": browse_id,
        });
        let json = self.post_innertube("browse", &body, creds).await?;
        let details = parse_channel_response(&json, &browse_id, None, ChannelVideoSort::Newest);
        Ok(details.avatar_url)
    }

    /// Fetches a YouTube playlist by ID (`PL...`, `UU...`, etc.).
    pub async fn playlist(
        &self,
        playlist_id: &str,
        continuation: Option<&str>,
        creds: &AccountCredentials,
    ) -> Result<PlaylistPage> {
        let browse_id = if playlist_id.starts_with("VL") {
            playlist_id.to_string()
        } else {
            format!("VL{playlist_id}")
        };

        let body = match continuation {
            Some(tok) => json!({
                "context": self.base_context(),
                "continuation": tok,
            }),
            None => json!({
                "context": self.base_context(),
                "browseId": browse_id,
            }),
        };

        let json = self.post_innertube("browse", &body, creds).await?;
        Ok(parse_playlist_response(&json, playlist_id))
    }

    async fn post_native_innertube(
        &self,
        endpoint: &str,
        body: &Value,
        user_agent: &str,
        client_name_header: &str,
        client_version: &str,
        creds: Option<&AccountCredentials>,
    ) -> Result<Value> {
        let mut headers = HeaderMap::new();
        if let Ok(ua) = HeaderValue::from_str(user_agent) {
            headers.insert(USER_AGENT, ua);
        }
        if let Ok(cn) = HeaderValue::from_str(client_name_header) {
            headers.insert("X-Youtube-Client-Name", cn);
        }
        if let Ok(cv) = HeaderValue::from_str(client_version) {
            headers.insert("X-Youtube-Client-Version", cv);
        }
        if let Some(c) = creds {
            if let (Some(cookie), Some(auth)) = (&c.cookie_header, &c.authorization_header) {
                if let Ok(v) = HeaderValue::from_str(cookie) {
                    headers.insert(COOKIE, v);
                }
                if let Ok(v) = HeaderValue::from_str(auth) {
                    headers.insert(AUTHORIZATION, v);
                }
            }
        }

        let url = format!("https://www.youtube.com/youtubei/v1/{endpoint}?prettyPrint=false");
        let resp = self
            .http
            .post(&url)
            .headers(headers)
            .json(body)
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(InnerTubeError::HttpStatus {
                status: status.as_u16(),
                body: text,
            });
        }
        Ok(serde_json::from_str(&text)?)
    }

    async fn fetch_ios_visitor_data(&self) -> Option<String> {
        let body = json!({
            "context": {
                "client": {
                    "clientName": IOS_CLIENT_NAME,
                    "clientVersion": IOS_CLIENT_VERSION,
                    "deviceMake": "Apple",
                    "deviceModel": "iPhone16,2",
                    "osName": "iPhone",
                    "osVersion": "18.3.2.22D82",
                    "hl": "en",
                    "gl": "US"
                }
            }
        });
        let resp = self
            .post_native_innertube(
                "visitor_id",
                &body,
                IOS_USER_AGENT,
                IOS_CLIENT_NAME_HEADER,
                IOS_CLIENT_VERSION,
                None,
            )
            .await
            .ok()?;
        resp.pointer("/responseContext/visitorData")
            .and_then(Value::as_str)
            .map(ToString::to_string)
    }

    /// Fetches a WebPo / BotGuard attestation challenge from `/youtubei/v1/att/get`.
    pub async fn fetch_webpo_challenge(&self, creds: &AccountCredentials) -> Result<WebPoChallenge> {
        let body = json!({
            "context": self.base_context(),
            "engagementType": "ENGAGEMENT_TYPE_UNBOUND",
        });
        let resp = self.post_innertube("att/get", &body, creds).await?;
        let visitor_data = resp
            .pointer("/responseContext/visitorData")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let challenge = resp
            .get("challenge")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let bg = resp
            .get("bgChallenge")
            .ok_or_else(|| InnerTubeError::Parse("Missing bgChallenge in att/get response".into()))?;
        let raw_url = bg
            .pointer("/interpreterUrl/privateDoNotAccessOrElseTrustedResourceUrlWrappedValue")
            .or_else(|| bg.get("interpreterUrl"))
            .and_then(Value::as_str)
            .ok_or_else(|| InnerTubeError::Parse("Missing interpreterUrl in bgChallenge".into()))?;
        let interpreter_url = if raw_url.starts_with("//") {
            format!("https:{raw_url}")
        } else {
            raw_url.to_string()
        };
        let program = bg
            .get("program")
            .and_then(Value::as_str)
            .ok_or_else(|| InnerTubeError::Parse("Missing program in bgChallenge".into()))?
            .to_string();
        let global_name = bg
            .get("globalName")
            .and_then(Value::as_str)
            .ok_or_else(|| InnerTubeError::Parse("Missing globalName in bgChallenge".into()))?
            .to_string();
        let client_experiments_state_blob = bg
            .get("clientExperimentsStateBlob")
            .and_then(Value::as_str)
            .map(ToString::to_string);

        Ok(WebPoChallenge {
            visitor_data,
            challenge,
            interpreter_url,
            program,
            global_name,
            client_experiments_state_blob,
        })
    }

    /// Resolves a video specifically via the `WEB` client using a BotGuard `po_token` and
    /// matching `visitor_data` (returns direct formats or SABR UMP streaming metadata).
    pub async fn watch_web_with_po_token(
        &self,
        video_id: &str,
        po_token: &str,
        visitor_data: Option<&str>,
        creds: &AccountCredentials,
    ) -> Result<WatchPayload> {
        let mut ctx = self.base_context();
        if let Some(vd) = visitor_data.filter(|v| !v.is_empty()) {
            ctx["client"]["visitorData"] = json!(vd);
        }
        let player_body = json!({
            "context": ctx,
            "videoId": video_id,
            "serviceIntegrityDimensions": { "poToken": po_token },
            "contentCheckOk": true,
            "racyCheckOk": true,
        });
        let player_json = self.post_innertube("player", &player_body, creds).await?;
        let mut payload = parse_watch_payload(&player_json, None)?;
        payload.stream_user_agent = self.user_agent.clone();
        payload.send_browser_headers = true;

        // Enrich with channel avatar & subscriber count from `/youtubei/v1/next`.
        let next_body = json!({
            "context": self.base_context(),
            "videoId": video_id,
        });
        if let Ok(next_json) = self.post_innertube("next", &next_body, creds).await {
            if let Ok(enriched) = parse_watch_payload(
                &json!({
                    "playabilityStatus": { "status": payload.playability_status },
                    "videoDetails": {
                        "videoId": payload.details.video_id,
                        "title": payload.details.title,
                        "author": payload.details.author,
                        "channelId": payload.details.author_id,
                        "lengthSeconds": payload.details.length_seconds.to_string(),
                    }
                }),
                Some(&next_json),
            ) {
                payload.details.author_thumbnail_url = enriched.details.author_thumbnail_url;
                payload.details.subscriber_count_text = enriched.details.subscriber_count_text;
            }
        }
        Ok(payload)
    }

    /// Fetches video details and streaming formats directly through `/youtubei/v1/player`
    /// plus channel owner metadata from `/youtubei/v1/next`.
    ///
    /// Works both signed-out (anonymous) and signed-in:
    /// 1. When a `po_token` is supplied (or signed-in `WEB` returns direct streams), uses `WEB`.
    /// 2. Otherwise requests `IOS` with a fresh `visitorData` and matching iOS client headers,
    ///    returning adaptive video+audio streams (up to 4K) without requiring login.
    /// 3. Falls back to `ANDROID_VR` with matching VR headers if `IOS` does not return playable streams.
    pub async fn watch(
        &self,
        video_id: &str,
        po_token: Option<&str>,
        creds: &AccountCredentials,
    ) -> Result<WatchPayload> {
        let mut resolved: Option<WatchPayload> = None;

        // 1. Try WEB when a BotGuard PO token is explicitly supplied.
        if let Some(pot) = po_token {
            let player_body = json!({
                "context": self.base_context(),
                "videoId": video_id,
                "serviceIntegrityDimensions": { "poToken": pot },
                "contentCheckOk": true,
                "racyCheckOk": true,
            });
            if let Ok(player_json) = self.post_innertube("player", &player_body, creds).await {
                if let Ok(mut parsed) = parse_watch_payload(&player_json, None) {
                    if parsed.playability_status == "OK"
                        && parsed.details.formats.iter().any(|f| !f.url.is_empty())
                    {
                        parsed.stream_user_agent = self.user_agent.clone();
                        parsed.send_browser_headers = true;
                        resolved = Some(parsed);
                    }
                }
            }
        }

        // 2. Primary anonymous + signed-in path: IOS client with fresh visitorData & matching headers.
        if resolved.is_none() {
            let visitor_data = self.fetch_ios_visitor_data().await;
            let mut client_obj = json!({
                "clientName": IOS_CLIENT_NAME,
                "clientVersion": IOS_CLIENT_VERSION,
                "deviceMake": "Apple",
                "deviceModel": "iPhone16,2",
                "osName": "iPhone",
                "osVersion": "18.3.2.22D82",
                "hl": "en",
                "gl": "US"
            });
            if let Some(vd) = &visitor_data {
                client_obj["visitorData"] = json!(vd);
            }
            let ios_body = json!({
                "context": { "client": client_obj },
                "videoId": video_id,
                "contentCheckOk": true,
                "racyCheckOk": true,
            });
            let ios_creds = if creds.is_signed_in() {
                Some(creds)
            } else {
                None
            };
            if let Ok(ios_json) = self
                .post_native_innertube(
                    "player",
                    &ios_body,
                    IOS_USER_AGENT,
                    IOS_CLIENT_NAME_HEADER,
                    IOS_CLIENT_VERSION,
                    ios_creds,
                )
                .await
            {
                if let Ok(mut parsed) = parse_watch_payload(&ios_json, None) {
                    if parsed.playability_status == "OK"
                        && parsed.details.formats.iter().any(|f| !f.url.is_empty())
                    {
                        parsed.stream_user_agent = IOS_USER_AGENT.to_string();
                        parsed.send_browser_headers = false;
                        resolved = Some(parsed);
                    }
                }
            }
        }

        // 3. Fallback: ANDROID_VR client with matching VR headers.
        let mut payload = match resolved {
            Some(p) => p,
            None => {
                let vr_body = json!({
                    "context": {
                        "client": {
                            "clientName": ANDROID_VR_CLIENT_NAME,
                            "clientVersion": ANDROID_VR_CLIENT_VERSION,
                            "deviceMake": "Oculus",
                            "deviceModel": "Quest 3",
                            "osName": "Android",
                            "osVersion": "12L",
                            "hl": "en",
                            "gl": "US"
                        }
                    },
                    "videoId": video_id,
                    "contentCheckOk": true,
                    "racyCheckOk": true,
                });
                let vr_creds = if creds.is_signed_in() {
                    Some(creds)
                } else {
                    None
                };
                let vr_json = self
                    .post_native_innertube(
                        "player",
                        &vr_body,
                        ANDROID_VR_USER_AGENT,
                        ANDROID_VR_CLIENT_NAME_HEADER,
                        ANDROID_VR_CLIENT_VERSION,
                        vr_creds,
                    )
                    .await?;
                let mut parsed = parse_watch_payload(&vr_json, None)?;
                parsed.stream_user_agent = ANDROID_VR_USER_AGENT.to_string();
                parsed.send_browser_headers = false;
                parsed
            }
        };

        // Enrich with channel avatar & subscriber count from `/youtubei/v1/next`.
        let next_body = json!({
            "context": self.base_context(),
            "videoId": video_id,
        });
        if let Ok(next_json) = self.post_innertube("next", &next_body, creds).await {
            if let Ok(enriched) = parse_watch_payload(
                &json!({
                    "playabilityStatus": { "status": payload.playability_status },
                    "videoDetails": {
                        "videoId": payload.details.video_id,
                        "title": payload.details.title,
                        "author": payload.details.author,
                        "channelId": payload.details.author_id,
                        "lengthSeconds": payload.details.length_seconds.to_string(),
                    }
                }),
                Some(&next_json),
            ) {
                payload.details.author_thumbnail_url = enriched.details.author_thumbnail_url;
                payload.details.subscriber_count_text = enriched.details.subscriber_count_text;
            }
        }

        Ok(payload)
    }

    /// Fetches the lightweight YouTube Atom RSS feed of long-form uploads for a channel ID (`UC...`).
    ///
    /// Uses YouTube's `UULF` (Uploads Long-Form) playlist RSS endpoint so Shorts do not crowd out
    /// regular videos, falling back to `channel_id=` with `/shorts/` filtering if needed.
    pub async fn rss_channel_feed(&self, channel_id: &str) -> Result<Vec<VideoSummary>> {
        if let Some(suffix) = channel_id.strip_prefix("UC") {
            let uulf_url = format!(
                "https://www.youtube.com/feeds/videos.xml?playlist_id=UULF{suffix}"
            );
            if let Ok(resp) = self
                .http
                .get(&uulf_url)
                .header(USER_AGENT, &self.user_agent)
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(text) = resp.text().await {
                        return Ok(parse_channel_rss_xml(&text));
                    }
                } else if resp.status() == reqwest::StatusCode::NOT_FOUND {
                    // Channel has no long-form uploads playlist; fall back to channel feed
                    // (which still filters out `/shorts/` entries in `parse_channel_rss_xml`).
                }
            }
        }

        let url = format!("https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}");
        let resp = self
            .http
            .get(&url)
            .header(USER_AGENT, &self.user_agent)
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(InnerTubeError::HttpStatus {
                status: status.as_u16(),
                body: text,
            });
        }
        Ok(parse_channel_rss_xml(&text))
    }

    /// Permanently clears watch history on the signed-in YouTube account without touching
    /// OpenTube's local SQLite watch history.
    pub async fn clear_account_watch_history(&self, creds: &AccountCredentials) -> Result<()> {
        if !creds.is_signed_in() {
            return Err(InnerTubeError::AccountRequired);
        }

        let browse_body = json!({
            "context": self.base_context(),
            "browseId": "FEhistory",
        });
        let history_page = self.post_innertube("browse", &browse_body, creds).await?;

        let feedback_token = find_clear_history_feedback_token(&history_page).ok_or_else(|| {
            InnerTubeError::Parse(
                "Could not locate clear-watch-history feedback token on FEhistory".into(),
            )
        })?;

        let feedback_body = json!({
            "context": self.base_context(),
            "feedbackTokens": [feedback_token],
        });
        let _ = self
            .post_innertube("feedback", &feedback_body, creds)
            .await?;
        Ok(())
    }
}

fn find_clear_history_feedback_token(node: &Value) -> Option<String> {
    match node {
        Value::Object(map) => {
            if let Some(btn) = map.get("buttonRenderer") {
                let label = btn
                    .pointer("/text/runs/0/text")
                    .or_else(|| btn.pointer("/text/simpleText"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if label.contains("clear") && label.contains("watch history") {
                    if let Some(tok) = find_first_feedback_token(btn) {
                        return Some(tok);
                    }
                }
            }
            for val in map.values() {
                if let Some(tok) = find_clear_history_feedback_token(val) {
                    return Some(tok);
                }
            }
            None
        }
        Value::Array(arr) => {
            for val in arr {
                if let Some(tok) = find_clear_history_feedback_token(val) {
                    return Some(tok);
                }
            }
            None
        }
        _ => None,
    }
}

fn find_first_feedback_token(node: &Value) -> Option<String> {
    match node {
        Value::Object(map) => {
            if let Some(tok) = map.get("feedbackToken").and_then(Value::as_str) {
                return Some(tok.to_string());
            }
            for val in map.values() {
                if let Some(tok) = find_first_feedback_token(val) {
                    return Some(tok);
                }
            }
            None
        }
        Value::Array(arr) => {
            for val in arr {
                if let Some(tok) = find_first_feedback_token(val) {
                    return Some(tok);
                }
            }
            None
        }
        _ => None,
    }
}
