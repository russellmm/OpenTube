//! Defensive JSON parsers for InnerTube responses (Search, Channel, Playlist, Watch/Player).
//!
//! Designed to work identically whether the user is signed out or signed in (e.g. resolving
//! channel IDs from `channelMetadataRenderer.externalId` rather than signed-out modal prompts).

use serde_json::Value;

use ot_domain::{
    CaptionTrack, ChannelAbout, ChannelDetails, ChannelHome, ChannelHomeShelf, ChannelLink,
    ChannelSortTokens, ChannelSummary, ChannelVideoSort, PlaylistSummary, SearchDuration,
    SearchFilters, SearchItem, SearchResultType, SearchSortBy, SearchUploadDate, StoryboardSpec,
    StreamFormat, VideoDetails, VideoSummary,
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

    let overlay_upcoming = vr
        .get("thumbnailOverlays")
        .and_then(Value::as_array)
        .is_some_and(|ovs| {
            ovs.iter().any(|ov| {
                let ts = ov.get("thumbnailOverlayTimeStatusRenderer");
                let style = ts.and_then(|t| t.get("style")).and_then(Value::as_str);
                let label = ts
                    .and_then(|t| t.get("text"))
                    .and_then(text_of)
                    .map(|s| s.to_ascii_lowercase());
                style == Some("UPCOMING")
                    || matches!(label.as_deref(), Some("upcoming") | Some("premiere"))
            })
        });
    let badge_upcoming = vr
        .get("badges")
        .and_then(Value::as_array)
        .is_some_and(|badges| {
            badges.iter().any(|b| {
                let lbl = b
                    .pointer("/metadataBadgeRenderer/label")
                    .and_then(Value::as_str)
                    .map(|s| s.to_ascii_lowercase());
                matches!(lbl.as_deref(), Some("upcoming") | Some("premiere"))
            })
        });
    let text_upcoming = published_text
        .as_deref()
        .map(|t| t.to_ascii_lowercase())
        .is_some_and(|l| l.starts_with("premieres") || l.starts_with("scheduled for"));

    let is_upcoming =
        vr.get("upcomingEventData").is_some() || overlay_upcoming || badge_upcoming || text_upcoming;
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
    let mut is_live = false;
    let mut is_upcoming = false;
    if let Some(overlays) = lv
        .pointer("/contentImage/thumbnailViewModel/overlays")
        .and_then(Value::as_array)
    {
        for ov in overlays {
            inspect_lockup_overlay(ov, &mut length_seconds, &mut is_live, &mut is_upcoming);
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
                    if lower.starts_with("premieres")
                        || lower.starts_with("scheduled for")
                        || lower == "upcoming"
                    {
                        is_upcoming = true;
                        if published_text.is_none() {
                            published_text = Some(txt);
                        }
                    } else if lower.contains("waiting") {
                        is_upcoming = true;
                    } else if lower.contains("watching") {
                        is_live = true;
                    } else if lower.contains("view") && view_count.is_none() {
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
        is_live,
        is_upcoming,
    })
}

fn inspect_lockup_overlay(
    node: &Value,
    length_seconds: &mut i64,
    is_live: &mut bool,
    is_upcoming: &mut bool,
) {
    match node {
        Value::Object(map) => {
            if let Some(badge) = map.get("thumbnailBadgeViewModel") {
                if let Some(style) = badge.get("badgeStyle").and_then(Value::as_str) {
                    if style == "THUMBNAIL_OVERLAY_BADGE_STYLE_LIVE" {
                        *is_live = true;
                    }
                }
                if let Some(txt) = badge.get("text").and_then(Value::as_str) {
                    let trimmed = txt.trim();
                    let lower = trimmed.to_ascii_lowercase();
                    if matches!(lower.as_str(), "upcoming" | "premiere") {
                        *is_upcoming = true;
                    } else if lower == "live" {
                        *is_live = true;
                    } else if trimmed.contains(':') && *length_seconds == 0 {
                        let secs = parse_duration_text(trimmed);
                        if secs > 0 {
                            *length_seconds = secs;
                        }
                    }
                }
            }
            for val in map.values() {
                inspect_lockup_overlay(val, length_seconds, is_live, is_upcoming);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                inspect_lockup_overlay(val, length_seconds, is_live, is_upcoming);
            }
        }
        _ => {}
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
    let about_token = extract_about_token(root);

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
        about_token,
        videos,
        continuation,
    }
}

/// Extracts the About engagement-panel continuation token from a channel header if present.
pub fn extract_about_token(root: &Value) -> Option<String> {
    let header = root.get("header")?;
    find_about_engagement_token(header)
}

fn find_about_engagement_token(node: &Value) -> Option<String> {
    match node {
        Value::Object(map) => {
            if let Some(ep) = map.get("showEngagementPanelEndpoint") {
                if let Some(tok) = find_first_continuation_token(ep) {
                    return Some(tok);
                }
            }
            for val in map.values() {
                if let Some(tok) = find_about_engagement_token(val) {
                    return Some(tok);
                }
            }
            None
        }
        Value::Array(arr) => {
            for val in arr {
                if let Some(tok) = find_about_engagement_token(val) {
                    return Some(tok);
                }
            }
            None
        }
        _ => None,
    }
}

fn find_first_continuation_token(node: &Value) -> Option<String> {
    match node {
        Value::Object(map) => {
            if let Some(tok) = node
                .pointer("/continuationCommand/token")
                .and_then(Value::as_str)
            {
                return Some(tok.to_string());
            }
            for val in map.values() {
                if let Some(tok) = find_first_continuation_token(val) {
                    return Some(tok);
                }
            }
            None
        }
        Value::Array(arr) => {
            for val in arr {
                if let Some(tok) = find_first_continuation_token(val) {
                    return Some(tok);
                }
            }
            None
        }
        _ => None,
    }
}

/// Parses a channel's Home tab response into an optional featured video and video shelves.
pub fn parse_channel_home_response(
    root: &Value,
    requested_id: &str,
    fallback_name: Option<&str>,
) -> ChannelHome {
    let meta = root.pointer("/metadata/channelMetadataRenderer");
    let channel_id = meta
        .and_then(|m| m.get("externalId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(requested_id)
        .to_string();
    let channel_name = meta
        .and_then(|m| m.get("title"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or(fallback_name.filter(|s| !s.is_empty()))
        .unwrap_or(&channel_id)
        .to_string();

    let mut featured_video: Option<VideoSummary> = None;
    let mut shelves: Vec<ChannelHomeShelf> = Vec::new();

    // Locate the Home tab's section list (selected tab or first tab with sectionListRenderer).
    let tabs = root
        .pointer("/contents/twoColumnBrowseResultsRenderer/tabs")
        .and_then(Value::as_array);
    let sections = tabs.and_then(|arr| {
        arr.iter()
            .filter_map(|t| t.get("tabRenderer"))
            .find(|tr| tr.get("selected").and_then(Value::as_bool) == Some(true))
            .or_else(|| arr.first().and_then(|t| t.get("tabRenderer")))
            .and_then(|tr| tr.pointer("/content/sectionListRenderer/contents"))
            .and_then(Value::as_array)
    });

    if let Some(section_list) = sections {
        for section in section_list {
            let Some(items) = section
                .pointer("/itemSectionRenderer/contents")
                .and_then(Value::as_array)
            else {
                continue;
            };
            for item in items {
                if let Some(player) = item.get("channelVideoPlayerRenderer") {
                    if featured_video.is_none() {
                        featured_video =
                            parse_channel_video_player(player, &channel_name, &channel_id);
                    }
                    continue;
                }
                if let Some(featured) = item.get("channelFeaturedContentRenderer") {
                    let mut vids = Vec::new();
                    let mut dummy = None;
                    collect_channel_videos(featured, &channel_name, &channel_id, &mut vids, &mut dummy);
                    if !vids.is_empty() {
                        if featured_video.is_none() {
                            featured_video = Some(vids.remove(0));
                        }
                        if !vids.is_empty() {
                            let title = featured
                                .get("title")
                                .and_then(text_of)
                                .unwrap_or_else(|| "Featured".to_string());
                            shelves.push(ChannelHomeShelf {
                                title,
                                subtitle: None,
                                videos: vids,
                            });
                        }
                    }
                    continue;
                }
                if let Some(shelf) = item.get("shelfRenderer") {
                    let title = shelf
                        .get("title")
                        .and_then(text_of)
                        .unwrap_or_else(|| "Videos".to_string());
                    let title_lower = title.to_ascii_lowercase();
                    if title_lower == "posts" || title_lower == "shorts" {
                        continue;
                    }
                    let subtitle = shelf.get("subtitle").and_then(text_of);
                    let mut vids = Vec::new();
                    let mut dummy = None;
                    if let Some(content) = shelf.get("content") {
                        collect_channel_videos(
                            content,
                            &channel_name,
                            &channel_id,
                            &mut vids,
                            &mut dummy,
                        );
                    }
                    // Deduplicate within shelf
                    let mut seen = std::collections::HashSet::new();
                    vids.retain(|v| seen.insert(v.video_id.clone()));
                    if !vids.is_empty() {
                        shelves.push(ChannelHomeShelf {
                            title,
                            subtitle,
                            videos: vids,
                        });
                    }
                }
            }
        }
    }

    ChannelHome {
        channel_id,
        featured_video,
        shelves,
    }
}

fn parse_channel_video_player(
    node: &Value,
    channel_name: &str,
    channel_id: &str,
) -> Option<VideoSummary> {
    let video_id = node.get("videoId")?.as_str()?.to_string();
    let title = node.get("title").and_then(text_of).unwrap_or_default();
    let view_count = node
        .get("viewCountText")
        .and_then(text_of)
        .and_then(|s| parse_view_count(&s));
    let published_text = node.get("publishedTimeText").and_then(text_of);
    Some(VideoSummary {
        video_id: video_id.clone(),
        title,
        author: channel_name.to_string(),
        author_id: channel_id.to_string(),
        length_seconds: 0,
        view_count,
        published: None,
        published_text,
        thumbnail_url: Some(format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")),
        is_live: false,
        is_upcoming: false,
    })
}

/// Parses a channel About continuation/browse response (`aboutChannelViewModel` or legacy metadata).
pub fn parse_channel_about_response(root: &Value, requested_id: &str) -> ChannelAbout {
    if let Some(vm) = find_named_object(root, "aboutChannelViewModel") {
        let channel_id = vm
            .get("channelId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(requested_id)
            .to_string();
        let description = vm
            .get("description")
            .and_then(text_of)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let country = vm
            .get("country")
            .and_then(text_of)
            .filter(|s| !s.is_empty());
        let joined_date_text = vm
            .get("joinedDateText")
            .and_then(text_of)
            .filter(|s| !s.is_empty());
        let subscriber_count_text = vm
            .get("subscriberCountText")
            .and_then(text_of)
            .filter(|s| !s.is_empty());
        let view_count_text = vm
            .get("viewCountText")
            .and_then(text_of)
            .filter(|s| !s.is_empty());
        let video_count_text = vm
            .get("videoCountText")
            .and_then(text_of)
            .filter(|s| !s.is_empty());
        let canonical_url = vm
            .get("canonicalChannelUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let mut links = Vec::new();
        if let Some(arr) = vm.get("links").and_then(Value::as_array) {
            for item in arr {
                let Some(lvm) = item.get("channelExternalLinkViewModel") else {
                    continue;
                };
                let title = lvm
                    .get("title")
                    .and_then(text_of)
                    .unwrap_or_else(|| "Link".to_string());
                let display_url = lvm
                    .get("link")
                    .and_then(text_of)
                    .filter(|s| !s.is_empty());
                let raw_url = lvm
                    .pointer("/link/commandRuns/0/onTap/innertubeCommand/commandMetadata/webCommandMetadata/url")
                    .or_else(|| {
                        lvm.pointer("/link/commandRuns/0/onTap/innertubeCommand/urlEndpoint/url")
                    })
                    .and_then(Value::as_str)
                    .map(unwrap_youtube_redirect)
                    .or_else(|| {
                        display_url.as_ref().map(|d| {
                            if d.starts_with("http://") || d.starts_with("https://") {
                                d.clone()
                            } else {
                                format!("https://{d}")
                            }
                        })
                    });
                if let Some(url) = raw_url {
                    if url.starts_with("http://") || url.starts_with("https://") {
                        links.push(ChannelLink {
                            title,
                            url,
                            display_url,
                        });
                    }
                }
            }
        }

        return ChannelAbout {
            channel_id,
            description,
            country,
            joined_date_text,
            subscriber_count_text,
            view_count_text,
            video_count_text,
            canonical_url,
            links,
        };
    }

    // Fallback: basic info from channelMetadataRenderer if engagement panel wasn't returned.
    let meta = root.pointer("/metadata/channelMetadataRenderer");
    ChannelAbout {
        channel_id: meta
            .and_then(|m| m.get("externalId"))
            .and_then(Value::as_str)
            .unwrap_or(requested_id)
            .to_string(),
        description: meta
            .and_then(|m| m.get("description"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        country: None,
        joined_date_text: None,
        subscriber_count_text: find_subscriber_text_in_header(root),
        view_count_text: None,
        video_count_text: None,
        canonical_url: meta
            .and_then(|m| m.get("channelUrl"))
            .and_then(Value::as_str)
            .map(ToString::to_string),
        links: Vec::new(),
    }
}

fn find_named_object<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    match node {
        Value::Object(map) => {
            if let Some(found) = map.get(key) {
                return Some(found);
            }
            for val in map.values() {
                if let Some(found) = find_named_object(val, key) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => {
            for val in arr {
                if let Some(found) = find_named_object(val, key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Unwraps `https://www.youtube.com/redirect?...&q=<target>` links directly to `<target>`.
pub fn unwrap_youtube_redirect(raw: &str) -> String {
    if let Ok(parsed) = url::Url::parse(raw) {
        if parsed.host_str().is_some_and(|h| h.ends_with("youtube.com"))
            && parsed.path() == "/redirect"
        {
            if let Some((_, target)) = parsed.query_pairs().find(|(k, _)| k == "q") {
                return target.into_owned();
            }
        }
    }
    raw.to_string()
}

/// Encodes `SearchFilters` into YouTube's InnerTube `/youtubei/v1/search` protobuf `params` string.
///
/// Automatically picks the tightest matching YouTube server-side duration bucket when exact
/// `min_duration_secs` / `max_duration_secs` bounds are specified, omits the coarse upload-date
/// preset when a custom `after:`/`before:` date range is active, and encodes server-side feature
/// flags (`HD`, `4K`, `Live`, `Subtitles/CC`, `Creative Commons`).
///
/// Returns `None` when no server-side protobuf facets are needed.
pub fn encode_search_filters(filters: &SearchFilters) -> Option<String> {
    if filters.is_default() {
        return None;
    }

    let mut outer = Vec::with_capacity(24);

    // Field 1 (varint): Sort order (0=relevance, 1=rating, 2=upload_date, 3=view_count).
    let sort_code: Option<u8> = match filters.sort_by {
        SearchSortBy::Relevance => None,
        SearchSortBy::Rating => Some(1),
        SearchSortBy::UploadDate => Some(2),
        SearchSortBy::ViewCount => Some(3),
    };
    if let Some(code) = sort_code {
        outer.push(0x08);
        outer.push(code);
    }

    // Field 2 (length-delimited submessage): filter facets.
    let mut sub = Vec::with_capacity(20);

    // Omit coarse upload_date preset when a custom `after:`/`before:` date range is active.
    let date_code: Option<u8> = if filters.has_custom_date_range() {
        None
    } else {
        match filters.upload_date {
            SearchUploadDate::Any => None,
            SearchUploadDate::LastHour => Some(1),
            SearchUploadDate::Today => Some(2),
            SearchUploadDate::ThisWeek => Some(3),
            SearchUploadDate::ThisMonth => Some(4),
            SearchUploadDate::ThisYear => Some(5),
        }
    };
    if let Some(code) = date_code {
        sub.push(0x08);
        sub.push(code);
    }

    // YouTube requires type=Video when video-only feature flags are set.
    let effective_type = if filters.result_type == SearchResultType::All
        && (filters.has_video_feature_flags()
            || filters.min_duration_secs.is_some()
            || filters.max_duration_secs.is_some()
            || filters.min_views.is_some()
            || filters.max_views.is_some())
    {
        SearchResultType::Video
    } else {
        filters.result_type
    };
    let type_code: Option<u8> = match effective_type {
        SearchResultType::All => None,
        SearchResultType::Video => Some(1),
        SearchResultType::Channel => Some(2),
        SearchResultType::Playlist => Some(3),
    };
    if let Some(code) = type_code {
        sub.push(0x10);
        sub.push(code);
    }

    // Determine effective server-side duration bucket (explicit preset, or auto-tightened from exact bounds).
    let effective_dur = if filters.duration != SearchDuration::Any {
        filters.duration
    } else {
        match (filters.min_duration_secs, filters.max_duration_secs) {
            (_, Some(max_s)) if max_s <= 240 => SearchDuration::Short,
            (Some(min_s), Some(max_s)) if min_s >= 240 && max_s <= 1200 => SearchDuration::Medium,
            (Some(min_s), _) if min_s >= 1200 => SearchDuration::Long,
            _ => SearchDuration::Any,
        }
    };
    let dur_code: Option<u8> = match effective_dur {
        SearchDuration::Any => None,
        SearchDuration::Short => Some(1),
        SearchDuration::Long => Some(2),
        SearchDuration::Medium => Some(3),
    };
    if let Some(code) = dur_code {
        sub.push(0x18);
        sub.push(code);
    }

    // Server-side feature flags inside the filter submessage (varint bool = 1).
    if filters.hd_only {
        sub.push(0x20); // field 4
        sub.push(0x01);
    }
    if filters.subtitles_only {
        sub.push(0x28); // field 5
        sub.push(0x01);
    }
    if filters.creative_commons_only {
        sub.push(0x30); // field 6
        sub.push(0x01);
    }
    if filters.live_only {
        sub.push(0x40); // field 8
        sub.push(0x01);
    }
    if filters.four_k_only {
        sub.push(0x70); // field 14
        sub.push(0x01);
    }

    if !sub.is_empty() {
        outer.push(0x12);
        outer.push(sub.len() as u8);
        outer.extend_from_slice(&sub);
    }

    if outer.is_empty() {
        None
    } else {
        Some(base64_encode_standard(&outer))
    }
}

fn base64_encode_standard(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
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

    let offline_subtitle = player
        .pointer("/playabilityStatus/liveStreamability/liveStreamabilityRenderer/offlineSlate/liveStreamOfflineSlateRenderer/subtitleText")
        .and_then(text_of);
    let raw_reason = player
        .pointer("/playabilityStatus/reason")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let playability_reason = match (raw_reason, offline_subtitle) {
        (Some(r), Some(sub)) if !sub.is_empty() && !r.contains(&sub) => {
            Some(format!("{r} — {sub}"))
        }
        (Some(r), _) => Some(r),
        (None, Some(sub)) if !sub.is_empty() => Some(sub),
        (None, _) => None,
    };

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
        .unwrap_or(false)
        || playability_status == "LIVE_STREAM_OFFLINE";
    let is_unlisted = player
        .pointer("/microformat/playerMicroformatRenderer/isUnlisted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let thumbnail_url = vd.get("thumbnail").and_then(best_thumbnail);

    let streaming = player.get("streamingData");
    let mut formats = Vec::new();
    let mut seen_non_audio_itags = std::collections::HashSet::new();
    // Deduplicate adaptive audio streams by `(itag, audio_track_id)` so multi-language videos
    // retain all languages (original + dubs) while preferring clean standard variants over
    // DRC (`isDrc`/`drc=1`) or voice-boost (`vb=1`) duplicates.
    let mut audio_by_key: std::collections::HashMap<(u32, String), (u8, usize, StreamFormat)> =
        std::collections::HashMap::new();
    let mut next_order = 0usize;
    if let Some(sd) = streaming {
        for key in ["formats", "adaptiveFormats"] {
            if let Some(arr) = sd.get(key).and_then(Value::as_array) {
                for raw in arr {
                    let Some((fmt, variant_penalty)) = parse_stream_format(raw) else {
                        continue;
                    };
                    if fmt.has_audio && !fmt.has_video {
                        let track_key = fmt
                            .audio_track_id
                            .clone()
                            .unwrap_or_else(|| "default".to_string());
                        let map_key = (fmt.itag, track_key);
                        let order = next_order;
                        next_order += 1;
                        match audio_by_key.get(&map_key) {
                            Some((prev_pen, _, _)) if *prev_pen <= variant_penalty => {}
                            _ => {
                                audio_by_key.insert(map_key, (variant_penalty, order, fmt));
                            }
                        }
                    } else if seen_non_audio_itags.insert(fmt.itag) {
                        formats.push(fmt);
                    }
                }
            }
        }
    }
    let mut audio_entries: Vec<(u8, usize, StreamFormat)> = audio_by_key.into_values().collect();
    audio_entries.sort_by_key(|(_, order, fmt)| (fmt.audio_track_priority(), *order));
    formats.extend(audio_entries.into_iter().map(|(_, _, fmt)| fmt));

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

    let storyboard = player
        .pointer("/storyboards/playerStoryboardSpecRenderer/spec")
        .and_then(Value::as_str)
        .and_then(|spec| {
            let rec = player
                .pointer("/storyboards/playerStoryboardSpecRenderer/recommendedLevel")
                .and_then(Value::as_u64)
                .map(|v| v as usize);
            parse_storyboard_spec(spec, rec)
        });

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
            storyboard,
        },
        playability_status,
        playability_reason,
        hls_manifest_url,
        sabr,
        stream_user_agent: String::new(),
        send_browser_headers: true,
    })
}

/// Parses YouTube's pipe/hash-delimited `playerStoryboardSpecRenderer.spec` into a ready-to-use
/// high-resolution `StoryboardSpec` (preferring 160–360px wide frames).
pub fn parse_storyboard_spec(spec: &str, recommended_level: Option<usize>) -> Option<StoryboardSpec> {
    let mut parts = spec.split('|');
    let base_url = parts.next()?.trim();
    if base_url.is_empty() {
        return None;
    }

    struct LevelCandidate {
        idx: usize,
        spec: StoryboardSpec,
    }

    let mut candidates = Vec::new();
    for (idx, raw_level) in parts.enumerate() {
        let fields: Vec<&str> = raw_level.split('#').collect();
        if fields.len() < 8 {
            continue;
        }
        let Ok(frame_width) = fields[0].parse::<u32>() else {
            continue;
        };
        let Ok(frame_height) = fields[1].parse::<u32>() else {
            continue;
        };
        let Ok(frame_count) = fields[2].parse::<u32>() else {
            continue;
        };
        let Ok(cols) = fields[3].parse::<u32>() else {
            continue;
        };
        let Ok(rows) = fields[4].parse::<u32>() else {
            continue;
        };
        let interval_ms = fields[5].parse::<u64>().unwrap_or(0);
        let name_tmpl = fields[6].trim();
        let sigh = fields[7].trim();
        if frame_width == 0
            || frame_height == 0
            || frame_count == 0
            || cols == 0
            || rows == 0
            || name_tmpl.is_empty()
        {
            continue;
        }

        let mut url = base_url
            .replace("$L", &idx.to_string())
            .replace("$N", name_tmpl);
        if !sigh.is_empty() {
            let sep = if url.contains('?') { '&' } else { '?' };
            url.push(sep);
            url.push_str("sigh=");
            url.push_str(sigh);
        }

        candidates.push(LevelCandidate {
            idx,
            spec: StoryboardSpec {
                sheet_url_template: url,
                frame_width,
                frame_height,
                frame_count,
                cols,
                rows,
                interval_ms,
            },
        });
    }

    if candidates.is_empty() {
        return None;
    }

    // Prefer `recommended_level` when it provides crisp frames (>=160px wide), otherwise pick the
    // sharpest level up to 400px wide, falling back to the highest available resolution.
    if let Some(rec) = recommended_level {
        if let Some(found) = candidates
            .iter()
            .find(|c| c.idx == rec && c.spec.frame_width >= 160 && c.spec.frame_width <= 400)
        {
            return Some(found.spec.clone());
        }
    }

    candidates
        .iter()
        .filter(|c| c.spec.frame_width >= 160 && c.spec.frame_width <= 400)
        .max_by_key(|c| c.spec.frame_width)
        .or_else(|| candidates.iter().max_by_key(|c| c.spec.frame_width))
        .map(|c| c.spec.clone())
}

/// Decodes YouTube `xtags` (either colon-delimited `k=v:k2=v2` or base64-encoded protobuf
/// repeated `{ 1: key, 2: value }` messages) into key-value pairs.
fn parse_xtags_kv(raw: &str) -> Vec<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains('=') && !trimmed.ends_with('=') {
        return trimmed
            .split(':')
            .filter_map(|part| {
                let (k, v) = part.split_once('=')?;
                Some((k.trim().to_string(), v.trim().to_string()))
            })
            .collect();
    }
    let Some(bytes) = decode_base64_flex_bytes(trimmed) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let Some((tag, next)) = read_proto_varint(&bytes, pos) else {
            break;
        };
        pos = next;
        let wire = tag & 0x07;
        if wire == 2 {
            let Some((len, after_len)) = read_proto_varint(&bytes, pos) else {
                break;
            };
            let len = len as usize;
            if after_len + len > bytes.len() {
                break;
            }
            let sub = &bytes[after_len..after_len + len];
            pos = after_len + len;
            // Parse inner `{ 1: key (string), 2: value (string) }`
            let mut sp = 0usize;
            let mut k: Option<String> = None;
            let mut v: Option<String> = None;
            while sp < sub.len() {
                let Some((stag, snext)) = read_proto_varint(sub, sp) else {
                    break;
                };
                sp = snext;
                let sfield = stag >> 3;
                let swire = stag & 0x07;
                if swire == 2 {
                    let Some((slen, safter)) = read_proto_varint(sub, sp) else {
                        break;
                    };
                    let slen = slen as usize;
                    if safter + slen > sub.len() {
                        break;
                    }
                    let slice = &sub[safter..safter + slen];
                    sp = safter + slen;
                    if let Ok(text) = std::str::from_utf8(slice) {
                        if sfield == 1 {
                            k = Some(text.to_string());
                        } else if sfield == 2 {
                            v = Some(text.to_string());
                        }
                    }
                } else {
                    break;
                }
            }
            if let (Some(key), Some(val)) = (k, v) {
                out.push((key, val));
            }
        } else {
            break;
        }
    }
    out
}

fn read_proto_varint(data: &[u8], mut pos: usize) -> Option<(u64, usize)> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while pos < data.len() && shift < 64 {
        let b = data[pos];
        pos += 1;
        val |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Some((val, pos));
        }
        shift += 7;
    }
    None
}

fn decode_base64_flex_bytes(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b' ' | b'\n' | b'\r' => continue,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn parse_stream_format(raw: &Value) -> Option<(StreamFormat, u8)> {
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
    let last_modified = raw
        .get("lastModified")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| v.as_u64())
        });
    let xtags = raw
        .get("xtags")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let content_length = raw
        .get("contentLength")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| v.as_u64())
        });

    let parsed_xtags = xtags.as_deref().map(parse_xtags_kv).unwrap_or_default();
    let xtag_val = |key: &str| -> Option<&str> {
        parsed_xtags
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };

    let audio_track = raw.get("audioTrack");
    let audio_track_id = audio_track
        .and_then(|at| at.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| xtag_val("lang").map(ToString::to_string));
    let audio_track_name = audio_track
        .and_then(|at| at.get("displayName"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let audio_is_default = audio_track
        .and_then(|at| at.get("audioIsDefault"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let acont = xtag_val("acont").unwrap_or_default();
    let audio_is_auto_dubbed = audio_track
        .and_then(|at| at.get("isAutoDubbed"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || acont == "dubbed-auto";
    let audio_is_original = acont == "original"
        || audio_track_id
            .as_deref()
            .is_some_and(|id| id.ends_with(".4"))
        || audio_track_name
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains("original"));

    let is_drc = raw.get("isDrc").and_then(Value::as_bool).unwrap_or(false)
        || xtag_val("drc") == Some("1");
    let is_vb = xtag_val("vb") == Some("1");
    let variant_penalty = u8::from(is_drc) * 2 + u8::from(is_vb);

    Some((
        StreamFormat {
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
            last_modified,
            xtags,
            content_length,
            audio_track_id,
            audio_track_name,
            audio_is_default,
            audio_is_original,
            audio_is_auto_dubbed,
        },
        variant_penalty,
    ))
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

    #[test]
    fn encodes_search_filter_params_correctly() {
        assert_eq!(encode_search_filters(&SearchFilters::default()), None);

        // Popularity / ViewCount => 0x08 0x03 => "CAM="
        let f_views = SearchFilters {
            sort_by: SearchSortBy::ViewCount,
            ..Default::default()
        };
        assert_eq!(encode_search_filters(&f_views).as_deref(), Some("CAM="));

        // Videos type => 0x12 0x02 0x10 0x01 => "EgIQAQ=="
        let f_vid = SearchFilters {
            result_type: SearchResultType::Video,
            ..Default::default()
        };
        assert_eq!(encode_search_filters(&f_vid).as_deref(), Some("EgIQAQ=="));

        // Channels type => 0x12 0x02 0x10 0x02 => "EgIQAg=="
        let f_ch = SearchFilters {
            result_type: SearchResultType::Channel,
            ..Default::default()
        };
        assert_eq!(encode_search_filters(&f_ch).as_deref(), Some("EgIQAg=="));

        // Today + Long + UploadDate => 0x08 0x02 0x12 0x04 0x08 0x02 0x18 0x02
        let f_combo = SearchFilters {
            sort_by: SearchSortBy::UploadDate,
            upload_date: SearchUploadDate::Today,
            result_type: SearchResultType::All,
            duration: SearchDuration::Long,
            ..Default::default()
        };
        assert!(encode_search_filters(&f_combo).is_some());

        // Auto-tightened duration bucket: 8m..15m (480..900s) -> type=Video + Medium (0x18 0x03)
        let f_exact_med = SearchFilters {
            min_duration_secs: Some(480),
            max_duration_secs: Some(900),
            ..Default::default()
        };
        // 0x12 0x04 0x10 0x01 0x18 0x03 => "EgQQARgD"
        assert_eq!(encode_search_filters(&f_exact_med).as_deref(), Some("EgQQARgD"));

        // Server-side 4K flag automatically implies type=Video (0x10 0x01 0x70 0x01)
        let f_4k = SearchFilters {
            four_k_only: true,
            ..Default::default()
        };
        // 0x12 0x04 0x10 0x01 0x70 0x01 => "EgQQAXAB"
        assert_eq!(encode_search_filters(&f_4k).as_deref(), Some("EgQQAXAB"));

        // Custom date range suppresses coarse upload_date preset in protobuf params.
        let f_custom_date = SearchFilters {
            upload_date: SearchUploadDate::Today,
            date_after: Some("2026-12-01".into()),
            ..Default::default()
        };
        assert_eq!(encode_search_filters(&f_custom_date), None);
    }

    #[test]
    fn parses_channel_home_and_about_and_unwraps_redirects() {
        assert_eq!(
            unwrap_youtube_redirect(
                "https://www.youtube.com/redirect?event=channel_description&q=https%3A%2F%2Fexample.com%2Fdocs"
            ),
            "https://example.com/docs"
        );

        let home_json = json!({
            "metadata": {
                "channelMetadataRenderer": {
                    "externalId": "UC_HOME",
                    "title": "Home Channel"
                }
            },
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "selected": true,
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [
                                        {
                                            "itemSectionRenderer": {
                                                "contents": [{
                                                    "channelVideoPlayerRenderer": {
                                                        "videoId": "feat1234567",
                                                        "title": { "runs": [{ "text": "Channel Trailer" }] },
                                                        "viewCountText": { "simpleText": "12K views" }
                                                    }
                                                }]
                                            }
                                        },
                                        {
                                            "itemSectionRenderer": {
                                                "contents": [{
                                                    "shelfRenderer": {
                                                        "title": { "runs": [{ "text": "Popular Uploads" }] },
                                                        "content": {
                                                            "horizontalListRenderer": {
                                                                "items": [{
                                                                    "gridVideoRenderer": {
                                                                        "videoId": "shlf1234567",
                                                                        "title": { "simpleText": "Shelf Video" },
                                                                        "viewCountText": { "simpleText": "50K views" }
                                                                    }
                                                                }]
                                                            }
                                                        }
                                                    }
                                                }]
                                            }
                                        }
                                    ]
                                }
                            }
                        }
                    }]
                }
            }
        });

        let home = parse_channel_home_response(&home_json, "UC_HOME", None);
        assert_eq!(home.featured_video.as_ref().unwrap().video_id, "feat1234567");
        assert_eq!(home.shelves.len(), 1);
        assert_eq!(home.shelves[0].title, "Popular Uploads");
        assert_eq!(home.shelves[0].videos[0].video_id, "shlf1234567");

        let about_json = json!({
            "onResponseReceivedEndpoints": [{
                "appendContinuationItemsAction": {
                    "continuationItems": [{
                        "aboutChannelRenderer": {
                            "metadata": {
                                "aboutChannelViewModel": {
                                    "channelId": "UC_HOME",
                                    "description": "About description here.",
                                    "country": "United States",
                                    "subscriberCountText": "1.2M subscribers",
                                    "viewCountText": "50,000,000 views",
                                    "videoCountText": "420 videos",
                                    "joinedDateText": { "content": "Joined Jan 1, 2020" },
                                    "canonicalChannelUrl": "https://www.youtube.com/@home",
                                    "links": [{
                                        "channelExternalLinkViewModel": {
                                            "title": { "content": "Website" },
                                            "link": {
                                                "content": "example.com",
                                                "commandRuns": [{
                                                    "onTap": {
                                                        "innertubeCommand": {
                                                            "commandMetadata": {
                                                                "webCommandMetadata": {
                                                                    "url": "https://www.youtube.com/redirect?q=https%3A%2F%2Fexample.com"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }]
                                            }
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }]
        });

        let about = parse_channel_about_response(&about_json, "UC_HOME");
        assert_eq!(about.description.as_deref(), Some("About description here."));
        assert_eq!(about.country.as_deref(), Some("United States"));
        assert_eq!(about.joined_date_text.as_deref(), Some("Joined Jan 1, 2020"));
        assert_eq!(about.links.len(), 1);
        assert_eq!(about.links[0].url, "https://example.com");
    }

    #[test]
    fn parses_upcoming_premiere_lockup_and_offline_watch_payload() {
        let lockup = json!({
            "contentId": "L6WPGoNKSAY",
            "contentImage": {
                "thumbnailViewModel": {
                    "image": { "sources": [{ "url": "https://i.ytimg.com/vi/L6WPGoNKSAY/hq720.jpg" }] },
                    "overlays": [{
                        "thumbnailBottomOverlayViewModel": {
                            "badges": [{
                                "thumbnailBadgeViewModel": {
                                    "text": "Upcoming",
                                    "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT"
                                }
                            }]
                        }
                    }]
                }
            },
            "metadata": {
                "lockupMetadataViewModel": {
                    "title": { "content": "DAY 7 FINALE WORKOUT" },
                    "metadata": {
                        "contentMetadataViewModel": {
                            "metadataRows": [{
                                "metadataParts": [{
                                    "text": { "content": "Premieres 12/24/26, 8:00 AM" }
                                }]
                            }]
                        }
                    }
                }
            }
        });

        let v = parse_video_lockup(&lockup, Some("Creator"), Some("UC123")).expect("lockup");
        assert!(v.is_upcoming);
        assert!(!v.is_live);
        assert_eq!(v.author, "Creator");
        assert_eq!(v.published_text.as_deref(), Some("Premieres 12/24/26, 8:00 AM"));

        let watch_json = json!({
            "playabilityStatus": {
                "status": "LIVE_STREAM_OFFLINE",
                "reason": "Premieres in 7 days",
                "liveStreamability": {
                    "liveStreamabilityRenderer": {
                        "offlineSlate": {
                            "liveStreamOfflineSlateRenderer": {
                                "subtitleText": { "simpleText": "December 24 at 8:00 AM PST" }
                            }
                        }
                    }
                }
            },
            "videoDetails": {
                "videoId": "L6WPGoNKSAY",
                "title": "DAY 7 FINALE WORKOUT",
                "author": "Creator",
                "channelId": "UC123",
                "lengthSeconds": "0",
                "isUpcoming": true
            }
        });
        let wp = parse_watch_payload(&watch_json, None).expect("watch payload");
        assert_eq!(wp.playability_status, "LIVE_STREAM_OFFLINE");
        assert!(wp.details.is_upcoming);
        assert_eq!(
            wp.playability_reason.as_deref(),
            Some("Premieres in 7 days — December 24 at 8:00 AM PST")
        );
    }

    #[test]
    fn parses_youtube_storyboard_spec_into_hd_sheet_template() {
        let raw = "https://i.ytimg.com/sb/hvOp8MFwaik/storyboard3_L$L/$N.jpg?sqp=abc|48#27#100#10#10#0#default#rs$0|80#45#111#10#10#5000#M$M#rs$1|160#90#111#5#5#5000#M$M#rs$2|320#180#111#3#3#5000#M$M#rs$3";
        let sb = parse_storyboard_spec(raw, Some(3)).expect("storyboard");
        assert_eq!(sb.frame_width, 320);
        assert_eq!(sb.frame_height, 180);
        assert_eq!(sb.frame_count, 111);
        assert_eq!(sb.cols, 3);
        assert_eq!(sb.rows, 3);
        assert_eq!(sb.interval_ms, 5000);
        assert_eq!(
            sb.sheet_url_template,
            "https://i.ytimg.com/sb/hvOp8MFwaik/storyboard3_L3/M$M.jpg?sqp=abc&sigh=rs$3"
        );
    }

    #[test]
    fn retains_all_audio_languages_prefers_original_over_auto_dub_and_dedups_drc() {
        let player = json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": {
                "videoId": "XdKl2HGeP0o",
                "title": "YouTubeおすすめのstretch",
                "author": "Channel",
                "channelId": "UC123",
                "lengthSeconds": "300"
            },
            "streamingData": {
                "adaptiveFormats": [
                    {
                        "itag": 251,
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 126584,
                        "xtags": "ChQKBWFjb250EgtkdWJiZWQtYXV0bwoNCgRsYW5nEgVlbi1VUw",
                        "audioTrack": {
                            "id": "en-US.10",
                            "displayName": "English (US)",
                            "audioIsDefault": true,
                            "isAutoDubbed": true
                        }
                    },
                    {
                        "itag": 251,
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 150860,
                        "xtags": "ChEKBWFjb250EghvcmlnaW5hbAoICgNkcmMSATEKCgoEbGFuZxICamE",
                        "audioTrack": {
                            "id": "ja.4",
                            "displayName": "Japanese original",
                            "audioIsDefault": false
                        }
                    },
                    {
                        "itag": 251,
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 149865,
                        "xtags": "ChEKBWFjb250EghvcmlnaW5hbAoKCgRsYW5nEgJqYQ",
                        "audioTrack": {
                            "id": "ja.4",
                            "displayName": "Japanese original",
                            "audioIsDefault": false
                        }
                    },
                    {
                        "itag": 251,
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 145823,
                        "xtags": "ChEKBWFjb250EghvcmlnaW5hbAoKCgRsYW5nEgJqYQoHCgJ2YhIBMQ",
                        "audioTrack": {
                            "id": "ja.4",
                            "displayName": "Japanese original",
                            "audioIsDefault": false
                        }
                    }
                ]
            }
        });

        let wp = parse_watch_payload(&player, None).expect("watch payload");
        let audios: Vec<&StreamFormat> = wp
            .details
            .formats
            .iter()
            .filter(|f| f.has_audio && !f.has_video)
            .collect();
        assert_eq!(audios.len(), 2, "must retain both ja.4 and en-US.10");

        // Japanese original must come FIRST ahead of English AI auto-dub, and select the clean non-DRC/non-VB variant.
        assert_eq!(audios[0].audio_track_id.as_deref(), Some("ja.4"));
        assert!(audios[0].audio_is_original);
        assert!(!audios[0].audio_is_auto_dubbed);
        assert_eq!(
            audios[0].xtags.as_deref(),
            Some("ChEKBWFjb250EghvcmlnaW5hbAoKCgRsYW5nEgJqYQ")
        );
        assert_eq!(audios[0].audio_display_label(), "Japanese (Original)");

        // Auto-dubbed English track is retained second so user can still switch to it.
        assert_eq!(audios[1].audio_track_id.as_deref(), Some("en-US.10"));
        assert!(!audios[1].audio_is_original);
        assert!(audios[1].audio_is_auto_dubbed);
        assert_eq!(audios[1].audio_display_label(), "English (US) (Auto-dubbed)");
    }
}
