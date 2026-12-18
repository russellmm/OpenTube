//! Async InnerTube HTTP client supporting both anonymous and signed-in YouTube sessions.

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, COOKIE, ORIGIN, REFERER, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use ot_account::AccountManager;
use ot_domain::{
    ChannelAbout, ChannelDetails, ChannelHome, ChannelVideoSort, PlaylistSummary, SearchFilters,
    SearchItem, SearchResults, StoryboardSpec, VideoDetails, VideoSummary,
};

use crate::error::{InnerTubeError, Result};
use crate::parsers::{
    encode_search_filters, extract_about_token, parse_channel_about_response,
    parse_channel_home_response, parse_channel_response, parse_playlist_response,
    parse_search_response, parse_storyboard_spec, parse_watch_payload,
};
use crate::rss::parse_channel_rss_xml;

const WEB_CLIENT_NAME: &str = "WEB";
const WEB_CLIENT_NAME_HEADER: &str = "1";
const WEB_CLIENT_VERSION: &str = "2.20261201.00.00";
const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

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

/// Bootstrapped watch-page metadata needed for YouTube WebPo BotGuard attestation and WEB SABR.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchPageBootstrap {
    pub visitor_data: String,
    pub client_version: String,
    pub player_id: String,
    pub ytcfg: Value,
    pub innertube_context: Value,
    pub initial_attestation_raw: String,
    #[serde(default)]
    pub storyboard: Option<StoryboardSpec>,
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

    /// Searches YouTube for videos, channels, and playlists with server-side filters,
    /// `after:`/`before:` custom date range operators, granular client-side duration/view
    /// filtering, and automatic multi-page continuation scanning when requested.
    pub async fn search(
        &self,
        query: &str,
        filters: Option<&SearchFilters>,
        continuation: Option<&str>,
        creds: &AccountCredentials,
    ) -> Result<SearchResults> {
        let effective_query = build_effective_search_query(query, filters);
        let target_results = filters.and_then(|f| f.effective_target_results());
        let max_pages: u32 = match target_results {
            None => 1,
            Some(target) => ((target / 12) + 3).clamp(4, 12) as u32,
        };

        let mut collected: Vec<SearchItem> = Vec::new();
        let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut next_cont: Option<String> = continuation.map(ToString::to_string);
        let mut pages_scanned: u32 = 0;
        let mut raw_scanned: u32 = 0;

        for page_idx in 0..max_pages {
            let body = if let Some(ref tok) = next_cont {
                json!({
                    "context": self.base_context(),
                    "continuation": tok,
                })
            } else if page_idx == 0 {
                let mut obj = json!({
                    "context": self.base_context(),
                    "query": effective_query,
                });
                if let Some(params) = filters.and_then(encode_search_filters) {
                    obj["params"] = json!(params);
                }
                obj
            } else {
                break;
            };

            let json = self.post_innertube("search", &body, creds).await?;
            let (page_items, page_cont) = parse_search_response(&json);
            pages_scanned += 1;
            raw_scanned = raw_scanned.saturating_add(page_items.len() as u32);
            next_cont = page_cont;

            for item in page_items {
                let dedup_key = search_item_key(&item);
                if !seen_ids.insert(dedup_key) {
                    continue;
                }
                if filters.is_none_or(|f| item_matches_client_filters(&item, f)) {
                    collected.push(item);
                    if let Some(limit) = target_results {
                        if collected.len() >= limit {
                            break;
                        }
                    }
                }
            }

            if let Some(limit) = target_results {
                if collected.len() >= limit {
                    break;
                }
            }
            if next_cont.is_none() {
                break;
            }
        }

        Ok(SearchResults {
            query: query.to_string(),
            items: collected,
            continuation: next_cont,
            pages_scanned,
            raw_scanned,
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

    /// Fetches the YouTube watch page HTML and extracts `ytcfg`, `window.ytAtN(...)` initial
    /// attestation data, `visitorData`, `clientVersion`, and `player_id` for WebPo + WEB SABR.
    pub async fn fetch_watch_page_bootstrap(
        &self,
        video_id: &str,
        creds: &AccountCredentials,
    ) -> Result<WatchPageBootstrap> {
        let url = format!(
            "https://www.youtube.com/watch?v={video_id}&bpctr=9999999999&has_verified=1"
        );
        let mut req = self
            .http
            .get(&url)
            .header(USER_AGENT, &self.user_agent)
            .header("Accept-Language", "en-US");
        if let Some(cookie) = &creds.cookie_header {
            req = req.header(COOKIE, cookie);
        } else {
            req = req.header(COOKIE, ANON_CONSENT_COOKIE);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let html = resp.text().await?;
        if !status.is_success() {
            return Err(InnerTubeError::HttpStatus {
                status: status.as_u16(),
                body: html.chars().take(200).collect(),
            });
        }

        let ytcfg = extract_ytcfg_json(&html)
            .ok_or_else(|| InnerTubeError::Parse("Missing ytcfg.set(...) in watch page".into()))?;
        let initial_attestation_raw = extract_yt_atn_raw(&html).ok_or_else(|| {
            InnerTubeError::Parse("Missing window.ytAtN(...) attestation data in watch page".into())
        })?;
        let visitor_data = ytcfg
            .get("VISITOR_DATA")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let client_version = ytcfg
            .get("INNERTUBE_CLIENT_VERSION")
            .and_then(Value::as_str)
            .unwrap_or(WEB_CLIENT_VERSION)
            .to_string();
        let player_id = ytcfg
            .get("PLAYER_JS_URL")
            .and_then(Value::as_str)
            .and_then(extract_player_id_from_str)
            .or_else(|| extract_player_id_from_str(&html))
            .ok_or_else(|| InnerTubeError::Parse("Missing player revision ID in watch page".into()))?;

        let mut innertube_context = ytcfg
            .get("INNERTUBE_CONTEXT")
            .cloned()
            .unwrap_or_else(|| self.base_context());
        if let Some(obj) = innertube_context.as_object_mut() {
            obj.remove("clickTracking");
        }

        let storyboard = extract_storyboard_from_html(&html);

        Ok(WatchPageBootstrap {
            visitor_data,
            client_version,
            player_id,
            ytcfg,
            innertube_context,
            initial_attestation_raw,
            storyboard,
        })
    }

    /// Downloads YouTube's `player_es6` `base.js` for `player_id`.
    pub async fn fetch_player_es6_js(&self, player_id: &str) -> Result<String> {
        let url = format!(
            "https://www.youtube.com/s/player/{player_id}/player_es6.vflset/en_US/base.js"
        );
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
                body: text.chars().take(200).collect(),
            });
        }
        Ok(text)
    }

    /// Resolves a video via `WEB` `/youtubei/v1/player` using the exact watch-page `bootstrap`
    /// context, `signature_timestamp`, and content-bound `po_token` (returns SABR UMP metadata
    /// and full adaptive formats with `initRange`, `indexRange`, `lastModified`, `contentLength`).
    pub async fn watch_web_with_bootstrap(
        &self,
        video_id: &str,
        bootstrap: &WatchPageBootstrap,
        signature_timestamp: u64,
        po_token: &str,
        creds: &AccountCredentials,
    ) -> Result<WatchPayload> {
        let player_body = json!({
            "context": bootstrap.innertube_context,
            "videoId": video_id,
            "playbackContext": {
                "contentPlaybackContext": {
                    "signatureTimestamp": signature_timestamp,
                }
            },
            "serviceIntegrityDimensions": { "poToken": po_token },
            "contentCheckOk": true,
            "racyCheckOk": true,
        });

        let mut headers = self.build_headers(creds);
        if let Ok(v) = HeaderValue::from_str(&bootstrap.client_version) {
            headers.insert("X-Youtube-Client-Version", v);
        }
        if !bootstrap.visitor_data.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&bootstrap.visitor_data) {
                headers.insert("X-Goog-Visitor-Id", v);
            }
        }

        let resp = self
            .http
            .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
            .headers(headers)
            .json(&player_body)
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
        let player_json: Value = serde_json::from_str(&text)?;
        let mut payload = parse_watch_payload(&player_json, None)?;
        if payload.details.storyboard.is_none() {
            payload.details.storyboard = bootstrap.storyboard.clone();
        }
        payload.stream_user_agent = self.user_agent.clone();
        payload.send_browser_headers = true;

        // Enrich with channel avatar & subscriber count from `/youtubei/v1/next`.
        let next_body = json!({
            "context": bootstrap.innertube_context,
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

    /// Fetches video details and playability status via the `WEB` `/youtubei/v1/player` and
    /// `/youtubei/v1/next` endpoints (optionally with a BotGuard `po_token`).
    pub async fn watch(
        &self,
        video_id: &str,
        po_token: Option<&str>,
        creds: &AccountCredentials,
    ) -> Result<WatchPayload> {
        let mut player_body = json!({
            "context": self.base_context(),
            "videoId": video_id,
            "contentCheckOk": true,
            "racyCheckOk": true,
        });
        if let Some(pot) = po_token.filter(|p| !p.is_empty()) {
            player_body["serviceIntegrityDimensions"] = json!({ "poToken": pot });
        }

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

/// Extracts balanced `{...}` object starting at `open_idx` (skipping string literals).
fn extract_balanced_braces(src: &str, open_idx: usize) -> Option<&str> {
    let bytes = src.as_bytes();
    if bytes.get(open_idx) != Some(&b'{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_str: Option<u8> = None;
    let mut escaped = false;
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(quote) = in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == quote {
                in_str = None;
            }
        } else {
            match b {
                b'"' | b'\'' => in_str = Some(b),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&src[open_idx..=i]);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn extract_ytcfg_json(html: &str) -> Option<Value> {
    let mut merged = serde_json::Map::new();
    let mut cursor = 0;
    while let Some(pos) = html[cursor..].find("ytcfg.set(") {
        let start = cursor + pos + "ytcfg.set(".len();
        let trimmed = html[start..].trim_start();
        let ws = html[start..].len() - trimmed.len();
        let brace_pos = start + ws;
        if let Some(obj_str) = extract_balanced_braces(html, brace_pos) {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(obj_str) {
                for (k, v) in map {
                    merged.insert(k, v);
                }
            }
            cursor = brace_pos + obj_str.len();
        } else {
            cursor = start;
        }
    }
    if merged.is_empty() {
        None
    } else {
        Some(Value::Object(merged))
    }
}

fn extract_yt_atn_raw(html: &str) -> Option<String> {
    let mut cursor = 0;
    while let Some(pos) = html[cursor..].find("window.ytAtN(") {
        let start = cursor + pos + "window.ytAtN(".len();
        let trimmed = html[start..].trim_start();
        let ws = html[start..].len() - trimmed.len();
        let brace_pos = start + ws;
        if let Some(obj) = extract_balanced_braces(html, brace_pos) {
            return Some(obj.to_string());
        }
        cursor = start;
    }
    None
}

fn extract_player_id_from_str(s: &str) -> Option<String> {
    let marker = "/s/player/";
    let pos = s.find(marker)? + marker.len();
    let id = s[pos..].split('/').next()?;
    if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        Some(id.to_string())
    } else {
        None
    }
}

fn extract_storyboard_from_html(html: &str) -> Option<StoryboardSpec> {
    let marker = "\"playerStoryboardSpecRenderer\":";
    let pos = html.find(marker)? + marker.len();
    let trimmed = html[pos..].trim_start();
    let ws = html[pos..].len() - trimmed.len();
    let obj_str = extract_balanced_braces(html, pos + ws)?;
    let v: Value = serde_json::from_str(obj_str).ok()?;
    let spec = v.get("spec").and_then(Value::as_str)?;
    let rec = v
        .get("recommendedLevel")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    parse_storyboard_spec(spec, rec)
}

/// Extracts `signatureTimestamp` and injects `window.__ot_nsig = <fn>;` into `player_es6` `base.js`.
pub fn prepare_player_es6_nsig(pjs: &str) -> Option<(u64, String)> {
    // 1. Extract signatureTimestamp (digits after `signatureTimestamp:` or `signatureTimestamp=`).
    let sts_idx = pjs.find("signatureTimestamp")?;
    let after_sts = &pjs[sts_idx + "signatureTimestamp".len()..];
    let digits_start = after_sts.find(|c: char| c.is_ascii_digit())?;
    let digits: String = after_sts[digits_start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let sts = digits.parse::<u64>().ok()?;

    // 2. Locate the `("alr","yes")` URL-transform function with 3 params `fn=function(a,b="",c=""){...("alr","yes")`.
    let mut search_pos = 0;
    let mut fn_name: Option<String> = None;
    while let Some(rel) = pjs[search_pos..].find("(\"alr\",\"yes\")") {
        let alr_pos = search_pos + rel;
        let win_start = alr_pos.saturating_sub(400);
        let window = &pjs[win_start..alr_pos];
        if let Some(eq_rel) = window.rfind("=function(") {
            let eq_abs = win_start + eq_rel;
            let header = &pjs[eq_abs..alr_pos];
            // Must have default-empty-string parameters: `=function(a,b="",c=""){`
            if header.contains("=\"\",") && header.contains("=\"\")") {
                let before = &pjs[eq_abs.saturating_sub(40)..eq_abs];
                let name_rev: String = before
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
                    .collect();
                let name: String = name_rev.chars().rev().collect();
                if !name.is_empty() {
                    fn_name = Some(name);
                    break;
                }
            }
        }
        search_pos = alr_pos + 12;
    }

    let name = fn_name?;
    let tail_marker = "})(_yt_player);";
    let tail_pos = pjs.rfind(tail_marker)?;
    let mut patched = String::with_capacity(pjs.len() + name.len() + 32);
    patched.push_str(&pjs[..tail_pos]);
    patched.push_str(";window.__ot_nsig=");
    patched.push_str(&name);
    patched.push(';');
    patched.push_str(&pjs[tail_pos..]);
    Some((sts, patched))
}

fn sanitize_iso_date(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() != 10 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let y: u32 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    if !(1990..=2100).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(s.to_string())
}

/// Appends YouTube's native `after:YYYY-MM-DD` / `before:YYYY-MM-DD` search operators when
/// a custom date range is configured in `filters`.
pub fn build_effective_search_query(raw_query: &str, filters: Option<&SearchFilters>) -> String {
    let mut out = raw_query.trim().to_string();
    let Some(f) = filters else {
        return out;
    };
    let lower = out.to_ascii_lowercase();
    if let Some(after) = f.date_after.as_deref().and_then(sanitize_iso_date) {
        if !lower.contains("after:") {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str("after:");
            out.push_str(&after);
        }
    }
    if let Some(before) = f.date_before.as_deref().and_then(sanitize_iso_date) {
        if !lower.contains("before:") {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str("before:");
            out.push_str(&before);
        }
    }
    out
}

fn search_item_key(item: &SearchItem) -> String {
    match item {
        SearchItem::Video(v) => format!("v:{}", v.video_id),
        SearchItem::Channel(c) => format!("c:{}", c.channel_id),
        SearchItem::Playlist(p) => format!("p:{}", p.playlist_id),
    }
}

/// Evaluates granular client-side filters (exact duration range, view count bounds, exclude Shorts).
pub fn item_matches_client_filters(item: &SearchItem, filters: &SearchFilters) -> bool {
    if !filters.has_client_side_filters() {
        return true;
    }

    match item {
        SearchItem::Video(v) => {
            if filters.exclude_shorts
                && !v.is_live
                && !v.is_upcoming
                && v.length_seconds > 0
                && v.length_seconds <= 60
            {
                return false;
            }
            if let Some(min_dur) = filters.min_duration_secs {
                if v.is_live || v.length_seconds < min_dur as i64 {
                    return false;
                }
            }
            if let Some(max_dur) = filters.max_duration_secs {
                if v.is_live || v.length_seconds <= 0 || v.length_seconds > max_dur as i64 {
                    return false;
                }
            }
            if let Some(min_v) = filters.min_views {
                if v.view_count.is_none_or(|c| c < min_v) {
                    return false;
                }
            }
            if let Some(max_v) = filters.max_views {
                if v.view_count.is_none_or(|c| c > max_v) {
                    return false;
                }
            }
            true
        }
        SearchItem::Channel(_) | SearchItem::Playlist(_) => {
            // Hide non-video cards when video-specific numeric bounds (duration/views) are active.
            filters.min_duration_secs.is_none()
                && filters.max_duration_secs.is_none()
                && filters.min_views.is_none()
                && filters.max_views.is_none()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_date_range_query_and_filters_video_bounds() {
        let f = SearchFilters {
            date_after: Some("2026-12-01".into()),
            date_before: Some("2026-12-18".into()),
            min_duration_secs: Some(300),
            max_duration_secs: Some(1200),
            min_views: Some(10_000),
            max_views: Some(500_000),
            exclude_shorts: true,
            ..Default::default()
        };
        assert_eq!(
            build_effective_search_query("deepseek flash", Some(&f)),
            "deepseek flash after:2026-12-01 before:2026-12-18"
        );

        let make_vid = |secs: i64, views: Option<u64>| {
            SearchItem::Video(VideoSummary {
                video_id: "vid12345678".into(),
                title: "Demo".into(),
                author: "Author".into(),
                author_id: "UC123".into(),
                length_seconds: secs,
                view_count: views,
                published: None,
                published_text: None,
                is_live: false,
                is_upcoming: false,
                thumbnail_url: None,
            })
        };

        assert!(item_matches_client_filters(&make_vid(600, Some(50_000)), &f));
        assert!(!item_matches_client_filters(&make_vid(45, Some(50_000)), &f)); // short & < min_dur
        assert!(!item_matches_client_filters(&make_vid(1500, Some(50_000)), &f)); // > max_dur
        assert!(!item_matches_client_filters(&make_vid(600, Some(5_000)), &f)); // < min_views
        assert!(!item_matches_client_filters(&make_vid(600, Some(900_000)), &f)); // > max_views
    }

    #[test]
    fn extracts_ytcfg_ytatn_and_player_id_from_watch_html() {
        let html = r#"<html><script>
            ytcfg.set({"VISITOR_DATA":"Cgt123","INNERTUBE_CLIENT_VERSION":"2.20261216.00.00"});
            ytcfg.set({"PLAYER_JS_URL":"/s/player/abc12345/player_es6_tcl.vflset/en_US/base.js"});
            window.ytAtN(); delete window.ytAtN;
            window.ytAtN({T:"eacr_token_xyz",R:{bgChallenge:{globalName:"bg"}}});
        </script></html>"#;

        let cfg = extract_ytcfg_json(html).expect("ytcfg");
        assert_eq!(cfg["VISITOR_DATA"], "Cgt123");
        assert_eq!(cfg["INNERTUBE_CLIENT_VERSION"], "2.20261216.00.00");

        let atn = extract_yt_atn_raw(html).expect("ytAtN");
        assert!(atn.contains("eacr_token_xyz"));

        let pid = extract_player_id_from_str(cfg["PLAYER_JS_URL"].as_str().unwrap()).expect("pid");
        assert_eq!(pid, "abc12345");
    }

    #[test]
    fn patches_player_es6_nsig_and_extracts_sts() {
        let fake_pjs = r#"var _yt_player={};(function(g){var x={signatureTimestamp:20801};var Faa=function(a,b="",c=""){var d=new G(a);d.set("alr","yes");return d};})(_yt_player);"#;
        let (sts, patched) = prepare_player_es6_nsig(fake_pjs).expect("patched");
        assert_eq!(sts, 20801);
        assert!(patched.contains(";window.__ot_nsig=Faa;})(_yt_player);"));
    }
}
