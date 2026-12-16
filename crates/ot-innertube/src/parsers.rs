//! Defensive JSON parsers for InnerTube responses (Search, Channel, Playlist, Watch/Player).
//!
//! Designed to work identically whether the user is signed out or signed in (e.g. resolving
//! channel IDs from `channelMetadataRenderer.externalId` rather than signed-out modal prompts).

use serde_json::Value;

use ot_domain::{
    CaptionTrack, ChannelDetails, ChannelSortTokens, ChannelSummary, ChannelVideoSort,
    PlaylistSummary, SearchItem, StreamFormat, VideoDetails, VideoSummary,
};

use crate::client::{PlaylistPage, SabrMetadata, WatchPayload};
use crate::error::{InnerTubeError, Result};

/// Extracts text from either `simpleText` or `runs[].text`.
pub fn text_of(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    if let Some(s) = v.get("simpleText").and_then(Value::as_str) {
        return Some(s.to_string());
    }
    if let Some(runs) = v.get("runs").and_then(Value::as_array) {
        let combined: String = runs
            .iter()
            .filter_map(|r| r.get("text").and_then(Value::as_str))
            .collect();
        if !combined.is_empty() {
            return Some(combined);
        }
    }
    if let Some(content) = v.get("content").and_then(Value::as_str) {
        return Some(content.to_string());
    }
    None
}

/// Picks the highest-resolution thumbnail URL from a `{ thumbnails: [{ url }] }` object.
pub fn best_thumbnail(v: &Value) -> Option<String> {
    let arr = v
        .get("thumbnails")
        .or_else(|| v.get("sources"))
        .and_then(Value::as_array)?;
    let url = arr.last()?.get("url")?.as_str()?;
    if url.starts_with("//") {
        Some(format!("https:{url}"))
    } else {
        Some(url.to_string())
    }
}

/// Parses a duration string like `12:34` or `1:02:03` into seconds.
pub fn parse_duration_text(text: &str) -> i64 {
    let mut total = 0i64;
    let mut matched = false;
    for part in text.trim().split(':') {
        let Ok(n) = part.trim().parse::<i64>() else {
            return 0;
        };
        total = total * 60 + n;
        matched = true;
    }
    if matched { total } else { 0 }
}

/// Extracts digits from strings like `"1,234,567 views"` into a `u64`.
pub fn parse_digits_u64(text: &str) -> Option<u64> {
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

/// Parses exact (`"1,234,567 views"`) or abbreviated (`"46M views"`, `"1.2K views"`, `"No views"`)
/// YouTube view count strings into an integer view count.
pub fn parse_view_count(text: &str) -> Option<u64> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.starts_with("no view") {
        return Some(0);
    }

    let token = lower.split_whitespace().next()?;
    let (num_part, multiplier) = if let Some(s) = token.strip_suffix('b') {
        (s, 1_000_000_000.0)
    } else if let Some(s) = token.strip_suffix('m') {
        (s, 1_000_000.0)
    } else if let Some(s) = token.strip_suffix('k') {
        (s, 1_000.0)
    } else {
        return parse_digits_u64(text);
    };

    let cleaned = num_part.replace(',', "");
    let val = cleaned.parse::<f64>().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    Some((val * multiplier).round() as u64)
}

/// Parses a `/youtubei/v1/search` JSON response into items and an optional continuation token.
pub fn parse_search_response(root: &Value) -> (Vec<SearchItem>, Option<String>) {
    let mut items = Vec::new();
    let mut continuation = None;
    collect_search_nodes(root, &mut items, &mut continuation);
    (items, continuation)
}

fn collect_search_nodes(node: &Value, items: &mut Vec<SearchItem>, continuation: &mut Option<String>) {
    match node {
        Value::Object(map) => {
            if let Some(vr) = map.get("videoRenderer") {
                if let Some(v) = parse_video_renderer(vr, None, None) {
                    items.push(SearchItem::Video(v));
                }
                return;
            }
            if let Some(cr) = map.get("channelRenderer") {
                if let Some(c) = parse_channel_renderer(cr) {
                    items.push(SearchItem::Channel(c));
                }
                return;
            }
            if let Some(pr) = map.get("playlistRenderer") {
                if let Some(p) = parse_playlist_renderer(pr) {
                    items.push(SearchItem::Playlist(p));
                }
                return;
            }
            if let Some(lv) = map.get("lockupViewModel") {
                if let Some(v) = parse_video_lockup(lv, None, None) {
                    items.push(SearchItem::Video(v));
                } else if let Some(p) = parse_playlist_lockup(lv) {
                    items.push(SearchItem::Playlist(p));
                }
                return;
            }
            if continuation.is_none() {
                if let Some(tok) = extract_continuation_token(node) {
                    *continuation = Some(tok);
                    return;
                }
            }
            for val in map.values() {
                collect_search_nodes(val, items, continuation);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                collect_search_nodes(val, items, continuation);
            }
        }
        _ => {}
    }
}

pub fn parse_video_renderer(
    vr: &Value,
    fallback_author: Option<&str>,
    fallback_author_id: Option<&str>,
) -> Option<VideoSummary> {
    let video_id = vr.get("videoId")?.as_str()?.to_string();
    let title = vr.get("title").and_then(text_of).unwrap_or_default();

    let owner_run = vr
        .get("ownerText")
        .or_else(|| vr.get("longBylineText"))
        .or_else(|| vr.get("shortBylineText"))
        .and_then(|v| v.get("runs"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first());

    let author = owner_run
        .and_then(|r| r.get("text").and_then(Value::as_str))
        .or(fallback_author)
        .unwrap_or_default()
        .to_string();

    let author_id = owner_run
        .and_then(|r| r.pointer("/navigationEndpoint/browseEndpoint/browseId"))
        .and_then(Value::as_str)
        .or(fallback_author_id)
        .unwrap_or_default()
        .to_string();

    let length_seconds = vr
        .get("lengthText")
        .and_then(text_of)
        .map(|s| parse_duration_text(&s))
        .or_else(|| {
            vr.get("lengthSeconds")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i64>().ok())
        })
        .unwrap_or(0);

    let view_count = vr
        .get("viewCountText")
        .and_then(text_of)
        .and_then(|s| parse_view_count(&s));

    let published_text = vr.get("publishedTimeText").and_then(text_of);
    let thumbnail_url = vr
        .get("thumbnail")
        .and_then(best_thumbnail)
        .or_else(|| Some(format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")));

    let is_upcoming = vr.get("upcomingEventData").is_some();
    let is_live = vr
        .get("badges")
        .and_then(Value::as_array)
        .map(|badges| {
            badges.iter().any(|b| {
                b.pointer("/metadataBadgeRenderer/style")
                    .and_then(Value::as_str)
                    == Some("BADGE_STYLE_TYPE_LIVE_NOW")
            })
        })
        .unwrap_or(false);

    Some(VideoSummary {
        video_id,
        title,
        author,
        author_id,
        length_seconds,
        view_count,
        published: None,
        published_text,
        thumbnail_url,
        is_live,
        is_upcoming,
    })
}

fn parse_channel_renderer(cr: &Value) -> Option<ChannelSummary> {
    let channel_id = cr.get("channelId")?.as_str()?.to_string();
    let name = cr.get("title").and_then(text_of).unwrap_or_default();
    let handle = cr
        .pointer("/navigationEndpoint/browseEndpoint/canonicalBaseUrl")
        .and_then(Value::as_str)
        .map(|s| s.trim_start_matches('/').to_string());
    let thumbnail_url = cr.get("thumbnail").and_then(best_thumbnail);
    let subscriber_count_text = cr.get("subscriberCountText").and_then(text_of);
    let description_snippet = cr.get("descriptionSnippet").and_then(text_of);

    Some(ChannelSummary {
        channel_id,
        name,
        handle,
        thumbnail_url,
        subscriber_count_text,
        description_snippet,
    })
}

fn parse_playlist_renderer(pr: &Value) -> Option<PlaylistSummary> {
    let playlist_id = pr.get("playlistId")?.as_str()?.to_string();
    let title = pr.get("title").and_then(text_of).unwrap_or_default();
    let owner_run = pr
        .get("shortBylineText")
        .or_else(|| pr.get("longBylineText"))
        .and_then(|v| v.get("runs"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first());

    let author = owner_run
        .and_then(|r| r.get("text").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let author_id = owner_run
        .and_then(|r| r.pointer("/navigationEndpoint/browseEndpoint/browseId"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let video_count = pr
        .get("videoCount")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<u32>().ok());
    let thumbnail_url = pr
        .get("thumbnails")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(best_thumbnail);

    Some(PlaylistSummary {
        playlist_id,
        title,
        author,
        author_id,
        video_count,
        thumbnail_url,
    })
}

fn parse_video_lockup(
    lv: &Value,
    fallback_author: Option<&str>,
    fallback_author_id: Option<&str>,
) -> Option<VideoSummary> {
    if lv.get("contentType").and_then(Value::as_str) == Some("LOCKUP_CONTENT_TYPE_PLAYLIST") {
        return None;
    }

    let video_id = lv
        .pointer("/rendererContext/commandContext/onTap/innertubeCommand/watchEndpoint/videoId")
        .or_else(|| lv.get("contentId"))
        .and_then(Value::as_str)?
        .to_string();

    let title = lv
        .pointer("/metadata/lockupMetadataViewModel/title")
        .and_then(text_of)
        .unwrap_or_default();

    let thumbnail_url = lv
        .pointer("/contentImage/thumbnailViewModel/image")
        .and_then(best_thumbnail)
        .or_else(|| Some(format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")));

    let mut length_seconds = 0i64;
    if let Some(overlays) = lv
        .pointer("/contentImage/thumbnailViewModel/overlays")
        .and_then(Value::as_array)
    {
        for ov in overlays {
            if let Some(txt) = find_badge_duration_text(ov) {
                let secs = parse_duration_text(&txt);
                if secs > 0 {
                    length_seconds = secs;
                    break;
                }
            }
        }
    }

    let mut view_count = None;
    let mut published_text = None;
    let mut author = fallback_author.unwrap_or_default().to_string();
    let author_id = fallback_author_id.unwrap_or_default().to_string();

    if let Some(rows) = lv
        .pointer("/metadata/lockupMetadataViewModel/metadata/contentMetadataViewModel/metadataRows")
        .and_then(Value::as_array)
    {
        for row in rows {
            if let Some(parts) = row.get("metadataParts").and_then(Value::as_array) {
                for part in parts {
                    let Some(txt) = part.get("text").and_then(text_of) else {
                        continue;
                    };
                    let lower = txt.to_ascii_lowercase();
                    if lower.contains("view") && view_count.is_none() {
                        view_count = parse_view_count(&txt);
                    } else if lower.contains("ago") && published_text.is_none() {
                        published_text = Some(txt);
                    } else if author.is_empty() {
                        author = txt;
                    }
                }
            }
        }
    }

    Some(VideoSummary {
        video_id,
        title,
        author,
        author_id,
        length_seconds,
        view_count,
        published: None,
        published_text,
        thumbnail_url,
        is_live: false,
        is_upcoming: false,
    })
}

fn find_badge_duration_text(node: &Value) -> Option<String> {
    match node {
        Value::Object(map) => {
            if let Some(badge) = map.get("thumbnailBadgeViewModel") {
                if let Some(txt) = badge.get("text").and_then(Value::as_str) {
                    if txt.contains(':') {
                        return Some(txt.to_string());
                    }
                }
            }
            for val in map.values() {
                if let Some(found) = find_badge_duration_text(val) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => {
            for val in arr {
                if let Some(found) = find_badge_duration_text(val) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_playlist_lockup(lv: &Value) -> Option<PlaylistSummary> {
    if lv.get("contentType").and_then(Value::as_str) != Some("LOCKUP_CONTENT_TYPE_PLAYLIST") {
        return None;
    }
    let playlist_id = lv.get("contentId")?.as_str()?.to_string();
    let title = lv
        .pointer("/metadata/lockupMetadataViewModel/title")
        .and_then(text_of)
        .unwrap_or_default();
    let author = lv
        .pointer("/metadata/lockupMetadataViewModel/metadata/contentMetadataViewModel/metadataRows/0/metadataParts/0/text")
        .and_then(text_of)
        .unwrap_or_default();
    let thumbnail_url = lv
        .pointer("/contentImage/collectionThumbnailViewModel/primaryThumbnail/thumbnailViewModel/image")
        .and_then(best_thumbnail);

    Some(PlaylistSummary {
        playlist_id,
        title,
        author,
        author_id: None,
        video_count: None,
        thumbnail_url,
    })
}

/// Parses a `/youtubei/v1/browse` channel response (either initial Videos tab or continuation).
/// Uses `metadata.channelMetadataRenderer.externalId` so signed-in responses work cleanly.
pub fn parse_channel_response(
    root: &Value,
    requested_id: &str,
    fallback_name: Option<&str>,
    sort: ChannelVideoSort,
) -> ChannelDetails {
    let meta = root.pointer("/metadata/channelMetadataRenderer");
    let channel_id = meta
        .and_then(|m| m.get("externalId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(requested_id)
        .to_string();

    let name = meta
        .and_then(|m| m.get("title"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or(fallback_name.filter(|s| !s.is_empty()))
        .unwrap_or(&channel_id)
        .to_string();

    let description = meta
        .and_then(|m| m.get("description"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let avatar_url = meta
        .and_then(|m| m.get("avatar"))
        .and_then(best_thumbnail);

    let banner_url = root
        .pointer("/header/pageHeaderRenderer/content/pageHeaderViewModel/banner/imageBannerViewModel/image")
        .and_then(best_thumbnail)
        .or_else(|| {
            root.pointer("/header/c4TabbedHeaderRenderer/banner")
                .and_then(best_thumbnail)
        });

    let handle = meta
        .and_then(|m| m.get("vanityChannelUrl"))
        .and_then(Value::as_str)
        .and_then(|u| u.rsplit('/').next())
        .filter(|s| s.starts_with('@'))
        .map(ToString::to_string);

    let subscriber_count_text = root
        .pointer("/header/c4TabbedHeaderRenderer/subscriberCountText")
        .and_then(text_of)
        .or_else(|| find_subscriber_text_in_header(root));

    let mut sort_tokens = ChannelSortTokens::default();
    collect_channel_sort_tokens(root, &mut sort_tokens);

    let mut videos = Vec::new();
    let mut continuation = None;
    collect_channel_videos(root, &name, &channel_id, &mut videos, &mut continuation);

    ChannelDetails {
        channel_id,
        name,
        handle,
        description,
        avatar_url,
        banner_url,
        subscriber_count_text,
        sort,
        sort_tokens,
        videos,
        continuation,
    }
}

fn assign_sort_chip_token(label: &str, token: String, out: &mut ChannelSortTokens) {
    match label.trim().to_ascii_lowercase().as_str() {
        "latest" | "newest" => {
            out.newest.get_or_insert(token);
        }
        "popular" | "most popular" => {
            out.most_popular.get_or_insert(token);
        }
        "oldest" => {
            out.oldest.get_or_insert(token);
        }
        _ => {}
    }
}

fn collect_channel_sort_tokens(node: &Value, out: &mut ChannelSortTokens) {
    match node {
        Value::Object(map) => {
            // Modern YouTube chip bar (`chipBarViewModel.chips[].chipViewModel`).
            if let Some(chip) = map.get("chipViewModel") {
                let label = chip
                    .get("text")
                    .and_then(text_of)
                    .or_else(|| {
                        chip.get("accessibilityLabel")
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                    });
                let token = chip
                    .pointer("/tapCommand/innertubeCommand/continuationCommand/token")
                    .and_then(Value::as_str);
                if let (Some(lbl), Some(tok)) = (label, token) {
                    assign_sort_chip_token(&lbl, tok.to_string(), out);
                }
                return;
            }
            // Legacy YouTube chip bar (`feedFilterChipBarRenderer.contents[].chipCloudChipRenderer`).
            if let Some(chip) = map.get("chipCloudChipRenderer") {
                let label = chip.get("text").and_then(text_of);
                let token = chip
                    .pointer("/navigationEndpoint/continuationCommand/token")
                    .and_then(Value::as_str);
                if let (Some(lbl), Some(tok)) = (label, token) {
                    assign_sort_chip_token(&lbl, tok.to_string(), out);
                }
                return;
            }
            for val in map.values() {
                collect_channel_sort_tokens(val, out);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                collect_channel_sort_tokens(val, out);
            }
        }
        _ => {}
    }
}

fn find_subscriber_text_in_header(root: &Value) -> Option<String> {
    let rows = root
        .pointer("/header/pageHeaderRenderer/content/pageHeaderViewModel/metadata/contentMetadataViewModel/metadataRows")
        .and_then(Value::as_array)?;
    for row in rows {
        if let Some(parts) = row.get("metadataParts").and_then(Value::as_array) {
            for part in parts {
                if let Some(text) = part.get("text").and_then(text_of) {
                    if text.to_ascii_lowercase().contains("subscriber") {
                        return Some(text);
                    }
                }
            }
        }
    }
    None
}

fn collect_channel_videos(
    node: &Value,
    channel_name: &str,
    channel_id: &str,
    out: &mut Vec<VideoSummary>,
    continuation: &mut Option<String>,
) {
    match node {
        Value::Object(map) => {
            if let Some(vr) = map.get("videoRenderer").or_else(|| map.get("gridVideoRenderer")) {
                if let Some(v) = parse_video_renderer(vr, Some(channel_name), Some(channel_id)) {
                    out.push(v);
                }
                return;
            }
            if let Some(lv) = map.get("lockupViewModel") {
                if let Some(v) = parse_video_lockup(lv, Some(channel_name), Some(channel_id)) {
                    out.push(v);
                }
                return;
            }
            if continuation.is_none() {
                if let Some(tok) = extract_continuation_token(node) {
                    *continuation = Some(tok);
                    return;
                }
            }
            for val in map.values() {
                collect_channel_videos(val, channel_name, channel_id, out, continuation);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                collect_channel_videos(val, channel_name, channel_id, out, continuation);
            }
        }
        _ => {}
    }
}

/// Parses a `/youtubei/v1/browse` playlist response (`VL<playlist_id>`).
pub fn parse_playlist_response(root: &Value, playlist_id: &str) -> PlaylistPage {
    let header = root
        .pointer("/header/playlistHeaderRenderer")
        .or_else(|| root.pointer("/metadata/playlistMetadataRenderer"));

    let title = header
        .and_then(|h| h.get("title"))
        .and_then(text_of)
        .unwrap_or_else(|| playlist_id.to_string());

    let author = header
        .and_then(|h| h.get("ownerText"))
        .and_then(text_of)
        .unwrap_or_default();

    let author_id = header
        .and_then(|h| h.pointer("/ownerEndpoint/browseEndpoint/browseId"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let mut videos = Vec::new();
    let mut continuation = None;
    collect_playlist_videos(root, &mut videos, &mut continuation);

    let thumbnail_url = videos.first().and_then(|v| v.thumbnail_url.clone());

    PlaylistPage {
        summary: PlaylistSummary {
            playlist_id: playlist_id.to_string(),
            title,
            author,
            author_id,
            video_count: Some(videos.len() as u32),
            thumbnail_url,
        },
        videos,
        continuation,
    }
}

fn collect_playlist_videos(
    node: &Value,
    out: &mut Vec<VideoSummary>,
    continuation: &mut Option<String>,
) {
    match node {
        Value::Object(map) => {
            if let Some(pvr) = map.get("playlistVideoRenderer") {
                if let Some(v) = parse_video_renderer(pvr, None, None) {
                    out.push(v);
                }
                return;
            }
            if continuation.is_none() {
                if let Some(tok) = extract_continuation_token(node) {
                    *continuation = Some(tok);
                    return;
                }
            }
            for val in map.values() {
                collect_playlist_videos(val, out, continuation);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                collect_playlist_videos(val, out, continuation);
            }
        }
        _ => {}
    }
}

fn extract_continuation_token(node: &Value) -> Option<String> {
    node.pointer("/continuationItemRenderer/continuationEndpoint/continuationCommand/token")
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

/// Parses `/youtubei/v1/player` (and optional `/youtubei/v1/next`) responses into a `WatchPayload`.
pub fn parse_watch_payload(player: &Value, next: Option<&Value>) -> Result<WatchPayload> {
    let playability_status = player
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("UNKNOWN")
        .to_string();

    let playability_reason = player
        .pointer("/playabilityStatus/reason")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let vd = player.get("videoDetails").ok_or_else(|| {
        InnerTubeError::Unplayable {
            status: playability_status.clone(),
            reason: playability_reason
                .clone()
                .unwrap_or_else(|| "Missing videoDetails".into()),
        }
    })?;

    let video_id = vd
        .get("videoId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let title = vd
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let description_text = vd
        .get("shortDescription")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let author = vd
        .get("author")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let author_id = vd
        .get("channelId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let length_seconds = vd
        .get("lengthSeconds")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let view_count = vd
        .get("viewCount")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<u64>().ok());
    let is_live = vd.get("isLive").and_then(Value::as_bool).unwrap_or(false);
    let is_upcoming = vd
        .get("isUpcoming")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_unlisted = player
        .pointer("/microformat/playerMicroformatRenderer/isUnlisted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let thumbnail_url = vd.get("thumbnail").and_then(best_thumbnail);

    let streaming = player.get("streamingData");
    let mut formats = Vec::new();
    let mut seen_itags = std::collections::HashSet::new();
    if let Some(sd) = streaming {
        for key in ["formats", "adaptiveFormats"] {
            if let Some(arr) = sd.get(key).and_then(Value::as_array) {
                // First pass: non-dubbed / default audio tracks and all video tracks.
                for raw in arr {
                    let is_non_default_dub = raw
                        .pointer("/audioTrack/audioIsDefault")
                        .and_then(Value::as_bool)
                        == Some(false);
                    if is_non_default_dub {
                        continue;
                    }
                    if let Some(fmt) = parse_stream_format(raw) {
                        if seen_itags.insert(fmt.itag) {
                            formats.push(fmt);
                        }
                    }
                }
                // Second pass: include any remaining itags if no default audio track existed.
                for raw in arr {
                    if let Some(fmt) = parse_stream_format(raw) {
                        if seen_itags.insert(fmt.itag) {
                            formats.push(fmt);
                        }
                    }
                }
            }
        }
    }

    let hls_manifest_url = streaming
        .and_then(|s| s.get("hlsManifestUrl"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let sabr = streaming
        .and_then(|s| s.get("serverAbrStreamingUrl"))
        .and_then(Value::as_str)
        .map(|url| SabrMetadata {
            server_abr_streaming_url: url.to_string(),
            ustreamer_config: player
                .pointer("/playerConfig/mediaCommonConfig/mediaUstreamerRequestConfig/videoPlaybackUstreamerConfig")
                .and_then(Value::as_str)
                .map(ToString::to_string),
        });

    let captions = player
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let url = c.get("baseUrl")?.as_str()?.to_string();
                    let language_code = c.get("languageCode")?.as_str()?.to_string();
                    let name = c.get("name").and_then(text_of).unwrap_or_else(|| language_code.clone());
                    let is_auto_generated = c.get("kind").and_then(Value::as_str) == Some("asr");
                    Some(CaptionTrack {
                        language_code,
                        name,
                        url,
                        is_auto_generated,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let (author_thumbnail_url, subscriber_count_text) = next
        .map(extract_next_channel_meta)
        .unwrap_or((None, None));

    Ok(WatchPayload {
        details: VideoDetails {
            video_id,
            title,
            description_text,
            author,
            author_id,
            author_thumbnail_url,
            subscriber_count_text,
            length_seconds,
            view_count,
            like_count: None,
            published: None,
            is_live,
            is_upcoming,
            is_unlisted,
            thumbnail_url,
            captions,
            formats,
        },
        playability_status,
        playability_reason,
        hls_manifest_url,
        sabr,
        stream_user_agent: String::new(),
        send_browser_headers: true,
    })
}

fn parse_stream_format(raw: &Value) -> Option<StreamFormat> {
    let itag = raw.get("itag")?.as_u64()? as u32;
    let url = raw.get("url").and_then(Value::as_str).unwrap_or_default().to_string();
    let mime_type = raw
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let width = raw.get("width").and_then(Value::as_u64).map(|v| v as u32);
    let height = raw.get("height").and_then(Value::as_u64).map(|v| v as u32);
    let fps = raw.get("fps").and_then(Value::as_u64).map(|v| v as u32);
    let bitrate = raw.get("bitrate").and_then(Value::as_u64);
    let quality_label = raw
        .get("qualityLabel")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let has_video = mime_type.starts_with("video/") || width.is_some();
    let has_audio = mime_type.starts_with("audio/") || raw.get("audioChannels").is_some();
    let init_range = parse_byte_range(raw.get("initRange"));
    let index_range = parse_byte_range(raw.get("indexRange"));

    Some(StreamFormat {
        itag,
        url,
        mime_type,
        quality_label,
        width,
        height,
        fps,
        bitrate,
        has_video,
        has_audio,
        init_range,
        index_range,
    })
}

fn parse_byte_range(v: Option<&Value>) -> Option<(u64, u64)> {
    let obj = v?.as_object()?;
    let start = obj.get("start")?.as_str()?.parse::<u64>().ok()?;
    let end = obj.get("end")?.as_str()?.parse::<u64>().ok()?;
    Some((start, end))
}

fn extract_next_channel_meta(next: &Value) -> (Option<String>, Option<String>) {
    let mut thumb = None;
    let mut subs = None;
    find_video_owner(next, &mut thumb, &mut subs);
    (thumb, subs)
}

fn find_video_owner(node: &Value, thumb: &mut Option<String>, subs: &mut Option<String>) {
    if thumb.is_some() && subs.is_some() {
        return;
    }
    match node {
        Value::Object(map) => {
            if let Some(owner) = map.get("videoOwnerRenderer") {
                if thumb.is_none() {
                    *thumb = owner.get("thumbnail").and_then(best_thumbnail);
                }
                if subs.is_none() {
                    *subs = owner.get("subscriberCountText").and_then(text_of);
                }
                return;
            }
            for val in map.values() {
                find_video_owner(val, thumb, subs);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                find_video_owner(val, thumb, subs);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_signed_in_channel_via_external_id() {
        let sample = json!({
            "metadata": {
                "channelMetadataRenderer": {
                    "externalId": "UC_SIGNED_IN_ID",
                    "title": "Demo Channel",
                    "description": "Hello world",
                    "vanityChannelUrl": "http://www.youtube.com/@demo"
                }
            },
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "richGridRenderer": {
                                    "contents": [{
                                        "richItemRenderer": {
                                            "content": {
                                                "videoRenderer": {
                                                    "videoId": "vid12345678",
                                                    "title": { "runs": [{ "text": "Signed-in Video" }] },
                                                    "lengthText": { "simpleText": "10:05" },
                                                    "viewCountText": { "simpleText": "1,234 views" }
                                                }
                                            }
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });

        let ch = parse_channel_response(&sample, "@demo", None, ChannelVideoSort::Newest);
        assert_eq!(ch.channel_id, "UC_SIGNED_IN_ID");
        assert_eq!(ch.handle.as_deref(), Some("@demo"));
        assert_eq!(ch.videos.len(), 1);
        assert_eq!(ch.videos[0].video_id, "vid12345678");
        assert_eq!(ch.videos[0].length_seconds, 605);
        assert_eq!(ch.videos[0].view_count, Some(1234));
    }

    #[test]
    fn parses_abbreviated_view_counts() {
        assert_eq!(parse_view_count("46M views"), Some(46_000_000));
        assert_eq!(parse_view_count("1.2M views"), Some(1_200_000));
        assert_eq!(parse_view_count("450K views"), Some(450_000));
        assert_eq!(parse_view_count("2.5B views"), Some(2_500_000_000));
        assert_eq!(parse_view_count("1,234,567 views"), Some(1_234_567));
        assert_eq!(parse_view_count("No views"), Some(0));
    }

    #[test]
    fn parses_channel_sort_chips_and_continuation_fallback_name() {
        let initial = json!({
            "metadata": {
                "channelMetadataRenderer": {
                    "externalId": "UC_TEST_SORT",
                    "title": "Yoga Studio"
                }
            },
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "richGridRenderer": {
                                    "header": {
                                        "chipBarViewModel": {
                                            "chips": [
                                                {
                                                    "chipViewModel": {
                                                        "text": "Latest",
                                                        "tapCommand": {
                                                            "innertubeCommand": {
                                                                "continuationCommand": { "token": "TOK_LATEST" }
                                                            }
                                                        }
                                                    }
                                                },
                                                {
                                                    "chipViewModel": {
                                                        "text": "Popular",
                                                        "tapCommand": {
                                                            "innertubeCommand": {
                                                                "continuationCommand": { "token": "TOK_POPULAR" }
                                                            }
                                                        }
                                                    }
                                                },
                                                {
                                                    "chipViewModel": {
                                                        "text": "Oldest",
                                                        "tapCommand": {
                                                            "innertubeCommand": {
                                                                "continuationCommand": { "token": "TOK_OLDEST" }
                                                            }
                                                        }
                                                    }
                                                }
                                            ]
                                        }
                                    }
                                }
                            }
                        }
                    }]
                }
            }
        });

        let ch = parse_channel_response(&initial, "UC_TEST_SORT", None, ChannelVideoSort::Newest);
        assert_eq!(ch.sort_tokens.newest.as_deref(), Some("TOK_LATEST"));
        assert_eq!(ch.sort_tokens.most_popular.as_deref(), Some("TOK_POPULAR"));
        assert_eq!(ch.sort_tokens.oldest.as_deref(), Some("TOK_OLDEST"));

        // Continuation payload lacks channelMetadataRenderer, so fallback_name populates video author.
        let cont = json!({
            "onResponseReceivedActions": [{
                "reloadContinuationItemsCommand": {
                    "continuationItems": [{
                        "richItemRenderer": {
                            "content": {
                                "videoRenderer": {
                                    "videoId": "pop12345678",
                                    "title": { "simpleText": "Top Hit" },
                                    "viewCountText": { "simpleText": "3.5M views" }
                                }
                            }
                        }
                    }]
                }
            }]
        });
        let page = parse_channel_response(
            &cont,
            "UC_TEST_SORT",
            Some("Yoga Studio"),
            ChannelVideoSort::MostPopular,
        );
        assert_eq!(page.sort, ChannelVideoSort::MostPopular);
        assert_eq!(page.name, "Yoga Studio");
        assert_eq!(page.videos.len(), 1);
        assert_eq!(page.videos[0].author, "Yoga Studio");
        assert_eq!(page.videos[0].view_count, Some(3_500_000));
    }

    #[test]
    fn parses_watch_player_payload_and_sabr_metadata() {
        let player = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": {
                "videoId": "dQw4w9WgXcQ",
                "title": "Sample Track",
                "author": "Artist",
                "channelId": "UC_ARTIST",
                "lengthSeconds": "212",
                "viewCount": "500000"
            },
            "streamingData": {
                "serverAbrStreamingUrl": "https://rr1.googlevideo.com/videoplayback?sabr=1",
                "adaptiveFormats": [
                    {
                        "itag": 248,
                        "url": "https://rr1.googlevideo.com/videoplayback?itag=248",
                        "mimeType": "video/webm; codecs=\"vp9\"",
                        "qualityLabel": "1080p",
                        "width": 1920,
                        "height": 1080,
                        "fps": 30,
                        "bitrate": 2500000
                    },
                    {
                        "itag": 251,
                        "url": "https://rr1.googlevideo.com/videoplayback?itag=251",
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "audioChannels": 2,
                        "bitrate": 160000
                    }
                ]
            },
            "playerConfig": {
                "mediaCommonConfig": {
                    "mediaUstreamerRequestConfig": {
                        "videoPlaybackUstreamerConfig": "BASE64_CONFIG"
                    }
                }
            }
        });

        let payload = parse_watch_payload(&player, None).expect("watch payload");
        assert_eq!(payload.playability_status, "OK");
        assert_eq!(payload.details.formats.len(), 2);
        assert!(payload.details.formats[0].has_video);
        assert!(payload.details.formats[1].has_audio);
        assert_eq!(
            payload.sabr.as_ref().unwrap().ustreamer_config.as_deref(),
            Some("BASE64_CONFIG")
        );
    }
}
