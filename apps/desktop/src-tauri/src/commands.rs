//! Tauri v2 IPC command handlers connecting the desktop UI to OpenTube's core crates.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use ot_domain::{
    AccountActionResult, AccountStatus, AppSettings, CachedChannelFeed, CachedVideoItem,
    ChannelAbout, ChannelDetails, ChannelHome, ChannelVideoSort, ClipRange, DownloadJob,
    DownloadMode, DownloadOptionsResponse, DownloadTarget, DvrCacheMode, FfmpegStatus,
    HistoryEntry, PlaylistVideo, SearchFilters, SearchHistoryEntry, SearchResults, SponsorAction,
    SponsorCategory, SponsorSegment, StartDownloadRequest, StreamFormat, Subscription,
    UserPlaylist, VideoDetails, VideoSummary,
};
use ot_download::{
    build_download_options, default_downloads_dir, resolve_unique_path, suggested_filename,
};
use ot_innertube::{AccountCredentials, PlaylistPage};
use ot_ipc::ImportReport;
use ot_sabr::{decode_base64_flex, RegisteredSession, SabrDvrOptions, SabrSessionConfig};
use ot_sponsorblock::SponsorBlockClient;
use ot_storage::csv_json_import::export_subscriptions_csv;
use ot_storage::opml::{export_opml, parse_opml};

use crate::botguard::WebSabrOutcome;
use crate::power;
use crate::state::AppState;
use crate::youtube_fallback;

/// Playable format option exposed to the video player UI with its localhost proxy URL.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxiedFormat {
    pub itag: u32,
    pub label: String,
    pub mime_type: String,
    pub proxy_url: String,
    pub has_video: bool,
    pub has_audio: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub audio_track_id: Option<String>,
    pub audio_track_label: Option<String>,
}

/// Selectable audio language/track exposed to the video player UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxiedAudioTrack {
    pub id: String,
    pub language_code: String,
    pub label: String,
    pub role: String,
    pub is_original: bool,
    pub is_auto_dubbed: bool,
    pub is_default: bool,
}

/// Proxied caption track exposed to the video player UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxiedCaption {
    pub language_code: String,
    pub name: String,
    pub proxy_url: String,
    pub is_auto_generated: bool,
}

/// Complete response returned when opening a video on the Watch page.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchSessionResponse {
    pub session_id: String,
    pub details: VideoDetails,
    pub playability_status: String,
    pub playability_reason: Option<String>,
    pub manifest_url: String,
    pub audio_manifest_url: String,
    pub dvr_status_url: String,
    pub muxed_stream_url: Option<String>,
    pub formats: Vec<ProxiedFormat>,
    pub audio_tracks: Vec<ProxiedAudioTrack>,
    pub captions: Vec<ProxiedCaption>,
    pub sponsor_segments: Vec<SponsorSegment>,
    pub should_fallback: bool,
    pub is_age_restricted: bool,
    pub uses_account: bool,
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn snapshot_creds(state: &AppState) -> AccountCredentials {
    let mut mgr = state.account.lock().expect("account lock");
    AccountCredentials::from_manager(&mut mgr)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemMemoryInfo {
    pub total_mb: u64,
    pub available_mb: u64,
    pub auto_ram_dvr_mb: u64,
}

fn compute_auto_ram_dvr_bytes(available_bytes: u64) -> u64 {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    // Use up to 50% of currently available RAM while leaving at least 2 GiB free for the OS.
    let half = available_bytes / 2;
    let safe_margin = available_bytes.saturating_sub(2 * GIB);
    half.min(safe_margin).clamp(512 * MIB, 64 * GIB)
}

#[cfg(windows)]
fn query_system_memory_bytes() -> Option<(u64, u64)> {
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }
    extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != 0 && status.ull_total_phys > 0 {
        Some((status.ull_total_phys, status.ull_avail_phys))
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn query_system_memory_bytes() -> Option<(u64, u64)> {
    let raw = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut total_kb: Option<u64> = None;
    let mut avail_kb: Option<u64> = None;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        }
    }
    let total = total_kb?.saturating_mul(1024);
    let avail = avail_kb.unwrap_or(total_kb? / 2).saturating_mul(1024);
    Some((total, avail))
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn query_system_memory_bytes() -> Option<(u64, u64)> {
    None
}

#[tauri::command]
pub fn get_system_memory_info() -> Option<SystemMemoryInfo> {
    const MIB: u64 = 1024 * 1024;
    let (total_bytes, avail_bytes) = query_system_memory_bytes()?;
    let auto_bytes = compute_auto_ram_dvr_bytes(avail_bytes);
    Some(SystemMemoryInfo {
        total_mb: total_bytes / MIB,
        available_mb: avail_bytes / MIB,
        auto_ram_dvr_mb: auto_bytes / MIB,
    })
}

// =============================================================================
// Settings
// =============================================================================

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Result<AppSettings, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store.load_settings().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn save_settings(state: State<'_, AppState>, settings: AppSettings) -> Result<AppSettings, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store.save_settings(&settings).map_err(|e| e.to_string())?;
    store.load_settings().map_err(|e| e.to_string())
}

// =============================================================================
// Subscriptions & RSS Refresh
// =============================================================================

#[tauri::command]
pub fn list_subscriptions(state: State<'_, AppState>) -> Result<Vec<Subscription>, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store.list_subscriptions().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn subscribe_channel(
    state: State<'_, AppState>,
    channel_id: String,
    name: String,
    thumbnail_url: Option<String>,
) -> Result<Vec<Subscription>, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store
        .upsert_subscription(&Subscription {
            channel_id,
            name,
            thumbnail_url,
            tags: Vec::new(),
            subscribed_at: now_millis(),
        })
        .map_err(|e| e.to_string())?;
    store.list_subscriptions().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn unsubscribe_channel(
    state: State<'_, AppState>,
    channel_id: String,
) -> Result<Vec<Subscription>, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store
        .remove_subscription(&channel_id)
        .map_err(|e| e.to_string())?;
    store.list_subscriptions().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn update_subscription_tags(
    state: State<'_, AppState>,
    channel_id: String,
    tags: Vec<String>,
) -> Result<Vec<Subscription>, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store
        .update_subscription_tags(&channel_id, &tags)
        .map_err(|e| e.to_string())?;
    store.list_subscriptions().map_err(|e| e.to_string())
}

/// Fetches and persists missing channel avatars (`thumbnail_url`) for subscribed channels
/// (e.g. after importing CSV or OPML files that do not contain avatar URLs).
#[tauri::command]
pub async fn backfill_channel_avatars(
    state: State<'_, AppState>,
    force: Option<bool>,
) -> Result<Vec<Subscription>, String> {
    let force_all = force.unwrap_or(false);
    let subs = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store.list_subscriptions().map_err(|e| e.to_string())?
    };

    let targets: Vec<Subscription> = subs
        .into_iter()
        .filter(|s| {
            force_all
                || s.thumbnail_url
                    .as_deref()
                    .is_none_or(|u| u.trim().is_empty())
        })
        .collect();

    if !targets.is_empty() {
        let creds = snapshot_creds(&state);
        let semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
        let mut handles = Vec::with_capacity(targets.len());

        for sub in targets {
            let client = state.innertube.clone();
            let c = creds.clone();
            let permit_sem = std::sync::Arc::clone(&semaphore);
            handles.push(tokio::spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok()?;
                let avatar = client
                    .fetch_channel_avatar(&sub.channel_id, &c)
                    .await
                    .ok()
                    .flatten()?;
                Some((sub.channel_id, avatar))
            }));
        }

        for handle in handles {
            if let Ok(Some((channel_id, avatar_url))) = handle.await {
                if let Ok(store) = state.store.lock() {
                    let _ = store.update_subscription_thumbnail(&channel_id, &avatar_url);
                }
            }
        }
    }

    let store = state.store.lock().map_err(|e| e.to_string())?;
    store.list_subscriptions().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn refresh_subscriptions(
    state: State<'_, AppState>,
    force: bool,
) -> Result<Vec<VideoSummary>, String> {
    let (subs, settings, cached_map) = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        let subs = store.list_subscriptions().map_err(|e| e.to_string())?;
        let settings = store.load_settings().unwrap_or_default();
        let cached: std::collections::HashMap<String, CachedChannelFeed> = store
            .list_cached_feeds()
            .unwrap_or_default()
            .into_iter()
            .map(|f| (f.channel_id.clone(), f))
            .collect();
        (subs, settings, cached)
    };

    if subs.is_empty() {
        return Ok(Vec::new());
    }

    let subscribed_ids: std::collections::HashSet<String> =
        subs.iter().map(|s| s.channel_id.clone()).collect();

    // Determine which channels need a network RSS fetch:
    // - On explicit force refresh: fetch all subscribed channels.
    // - On normal load: if `fetch_subscriptions_automatically` is enabled, fetch any
    //   subscribed channels missing from the local cache; otherwise serve cache only.
    let to_fetch: Vec<Subscription> = if force {
        subs.clone()
    } else if settings.fetch_subscriptions_automatically {
        subs.iter()
            .filter(|s| !cached_map.contains_key(&s.channel_id))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let mut feeds_by_channel = cached_map;

    if !to_fetch.is_empty() {
        // Bounded concurrency so 150+ subscribed channels refresh rapidly without flooding YouTube.
        let semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(12));
        let mut handles = Vec::with_capacity(to_fetch.len());

        for sub in to_fetch {
            let client = state.innertube.clone();
            let permit_sem = std::sync::Arc::clone(&semaphore);
            handles.push(tokio::spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok()?;
                let videos = client.rss_channel_feed(&sub.channel_id).await.ok()?;
                Some((sub.channel_id, videos))
            }));
        }

        let now = now_millis();
        for handle in handles {
            if let Ok(Some((channel_id, videos))) = handle.await {
                let cached_items: Vec<CachedVideoItem> = videos
                    .into_iter()
                    .map(|v| CachedVideoItem {
                        video_id: v.video_id,
                        title: v.title,
                        author: v.author,
                        author_id: v.author_id,
                        length_seconds: v.length_seconds,
                        view_count: v.view_count,
                        published: v.published,
                        published_text: None,
                        is_live: v.is_live,
                        is_upcoming: v.is_upcoming,
                        thumbnail_url: v.thumbnail_url,
                    })
                    .collect();

                let feed = CachedChannelFeed {
                    channel_id: channel_id.clone(),
                    videos: cached_items,
                    videos_timestamp: now,
                };
                if let Ok(store) = state.store.lock() {
                    let _ = store.upsert_cached_feed(&feed);
                }
                feeds_by_channel.insert(channel_id, feed);
            }
        }
    }

    // YouTube's Atom RSS XML omits upcoming-premiere and live flags, so any recent (<30d)
    // low-view (<=50) RSS entry without duration is enriched once via InnerTube channel browse
    // to detect upcoming premieres (and scheduled start times) accurately.
    let now = now_millis();
    let recent_cutoff = now - 30 * 86_400 * 1000;
    let sub_names: std::collections::HashMap<String, String> = subs
        .iter()
        .map(|s| (s.channel_id.clone(), s.name.clone()))
        .collect();

    let candidate_channels: Vec<String> = feeds_by_channel
        .iter()
        .filter(|(id, feed)| {
            subscribed_ids.contains(*id)
                && feed.videos.iter().any(|v| {
                    v.length_seconds == 0
                        && !v.is_upcoming
                        && v.view_count.unwrap_or(0) <= 50
                        && v.published.unwrap_or(0) >= recent_cutoff
                })
        })
        .map(|(id, _)| id.clone())
        .take(25)
        .collect();

    if !candidate_channels.is_empty() {
        let creds = snapshot_creds(&state);
        let semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
        let mut handles = Vec::with_capacity(candidate_channels.len());
        for cid in candidate_channels {
            let client = state.innertube.clone();
            let c = creds.clone();
            let name = sub_names.get(&cid).cloned();
            let permit_sem = std::sync::Arc::clone(&semaphore);
            handles.push(tokio::spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok()?;
                let ch = client
                    .channel(&cid, ChannelVideoSort::Newest, None, name.as_deref(), &c)
                    .await
                    .ok()?;
                Some((cid, ch.videos))
            }));
        }

        for handle in handles {
            if let Ok(Some((cid, it_videos))) = handle.await {
                if let Some(feed) = feeds_by_channel.get_mut(&cid) {
                    let by_id: std::collections::HashMap<&str, &VideoSummary> = it_videos
                        .iter()
                        .map(|v| (v.video_id.as_str(), v))
                        .collect();
                    let mut changed = false;
                    for item in &mut feed.videos {
                        if let Some(meta) = by_id.get(item.video_id.as_str()) {
                            if item.is_upcoming != meta.is_upcoming {
                                item.is_upcoming = meta.is_upcoming;
                                changed = true;
                            }
                            if item.is_live != meta.is_live {
                                item.is_live = meta.is_live;
                                changed = true;
                            }
                            if meta.length_seconds > 0 && item.length_seconds != meta.length_seconds {
                                item.length_seconds = meta.length_seconds;
                                changed = true;
                            }
                            if meta.is_upcoming && meta.published_text.is_some() {
                                if item.published_text != meta.published_text {
                                    item.published_text = meta.published_text.clone();
                                    changed = true;
                                }
                            } else if !meta.is_upcoming && item.published_text.is_some() {
                                item.published_text = None;
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        if let Ok(store) = state.store.lock() {
                            let _ = store.upsert_cached_feed(feed);
                        }
                    }
                }
            }
        }
    }

    let active_feeds: Vec<CachedChannelFeed> = feeds_by_channel
        .into_iter()
        .filter(|(id, _)| subscribed_ids.contains(id))
        .map(|(_, feed)| feed)
        .collect();

    Ok(flatten_cached_feeds(active_feeds, &settings))
}

fn flatten_cached_feeds(
    feeds: Vec<CachedChannelFeed>,
    settings: &AppSettings,
) -> Vec<VideoSummary> {
    let hidden_channels: Vec<String> = settings
        .channels_hidden
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let forbidden_titles: Vec<String> = settings
        .forbidden_titles
        .iter()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let mut seen_video_ids = std::collections::HashSet::new();
    let mut videos = Vec::new();

    for mut feed in feeds {
        // Ensure per-channel items are newest-first before applying `only_show_latest_from_channel`.
        feed.videos
            .sort_by_key(|v| std::cmp::Reverse(v.published.unwrap_or(i64::MIN)));

        let max_per_channel = if settings.only_show_latest_from_channel {
            settings.only_show_latest_from_channel_number.max(1) as usize
        } else {
            usize::MAX
        };

        let mut kept_for_channel = 0usize;
        for v in feed.videos {
            if kept_for_channel >= max_per_channel {
                break;
            }
            if !seen_video_ids.insert(v.video_id.clone()) {
                continue;
            }
            if settings.hide_live_streams && v.is_live {
                continue;
            }
            if settings.hide_upcoming_premieres && v.is_upcoming {
                continue;
            }
            if hidden_channels.iter().any(|h| {
                h == &v.author_id.to_ascii_lowercase() || h == &v.author.to_ascii_lowercase()
            }) {
                continue;
            }
            let title_lower = v.title.to_ascii_lowercase();
            if forbidden_titles.iter().any(|f| title_lower.contains(f)) {
                continue;
            }

            kept_for_channel += 1;
            videos.push(VideoSummary {
                video_id: v.video_id,
                title: v.title,
                author: v.author,
                author_id: v.author_id,
                length_seconds: v.length_seconds,
                view_count: v.view_count,
                published: v.published,
                published_text: v.published_text,
                thumbnail_url: v.thumbnail_url,
                is_live: v.is_live,
                is_upcoming: v.is_upcoming,
            });
        }
    }

    // Strict newest-first ordering across all subscribed channels.
    videos.sort_by(|a, b| {
        b.published
            .unwrap_or(i64::MIN)
            .cmp(&a.published.unwrap_or(i64::MIN))
            .then_with(|| a.video_id.cmp(&b.video_id))
    });
    videos
}

// =============================================================================
// Browse & Search
// =============================================================================

#[tauri::command]
pub async fn search_videos(
    state: State<'_, AppState>,
    query: String,
    filters: Option<SearchFilters>,
    continuation: Option<String>,
) -> Result<SearchResults, String> {
    if continuation.is_none() {
        let should_save = {
            let store = state.store.lock().map_err(|e| e.to_string())?;
            store
                .load_settings()
                .map(|s| s.remember_search_history)
                .unwrap_or(true)
        };
        if should_save {
            if let Ok(store) = state.store.lock() {
                let _ = store.upsert_search_history(&query, now_millis());
            }
        }
    }

    let creds = snapshot_creds(&state);
    state
        .innertube
        .search(&query, filters.as_ref(), continuation.as_deref(), &creds)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn search_suggestions(
    state: State<'_, AppState>,
    query: String,
) -> Result<Vec<String>, String> {
    state
        .innertube
        .search_suggestions(&query)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_channel(
    state: State<'_, AppState>,
    id_or_handle: String,
    sort: Option<ChannelVideoSort>,
    continuation: Option<String>,
    channel_name: Option<String>,
) -> Result<ChannelDetails, String> {
    let creds = snapshot_creds(&state);
    let details = state
        .innertube
        .channel(
            &id_or_handle,
            sort.unwrap_or_default(),
            continuation.as_deref(),
            channel_name.as_deref(),
            &creds,
        )
        .await
        .map_err(|e| e.to_string())?;

    // Automatically backfill/refresh stored subscription avatar when opening a channel page.
    if let Some(ref avatar) = details.avatar_url {
        if !avatar.is_empty() {
            if let Ok(store) = state.store.lock() {
                let _ = store.update_subscription_thumbnail(&details.channel_id, avatar);
            }
        }
    }

    Ok(details)
}

#[tauri::command]
pub async fn get_channel_home(
    state: State<'_, AppState>,
    id_or_handle: String,
    channel_name: Option<String>,
) -> Result<ChannelHome, String> {
    let creds = snapshot_creds(&state);
    state
        .innertube
        .channel_home(&id_or_handle, channel_name.as_deref(), &creds)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_channel_about(
    state: State<'_, AppState>,
    id_or_handle: String,
    about_token: Option<String>,
) -> Result<ChannelAbout, String> {
    let creds = snapshot_creds(&state);
    state
        .innertube
        .channel_about(&id_or_handle, about_token.as_deref(), &creds)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
    continuation: Option<String>,
) -> Result<PlaylistPage, String> {
    let creds = snapshot_creds(&state);
    state
        .innertube
        .playlist(&playlist_id, continuation.as_deref(), &creds)
        .await
        .map_err(|e| e.to_string())
}

// =============================================================================
// Watch & Playback Preparation
// =============================================================================

#[tauri::command]
pub async fn prepare_watch(
    app: AppHandle,
    state: State<'_, AppState>,
    video_id: String,
) -> Result<WatchSessionResponse, String> {
    let creds = snapshot_creds(&state);
    let uses_account = creds.is_signed_in();
    let settings = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store.load_settings().unwrap_or_default()
    };

    // Engine 1 (Primary): WEB SABR UMP with watch-page `ytAtN` BotGuard content-bound PO token
    // and `player_es6` `n`-sig deciphering — full-length, ad-free up to 4K.
    let mut sabr_config: Option<SabrSessionConfig> = None;
    let mut po_token_str: Option<String> = None;
    let payload = match state
        .botguard
        .prepare_web_sabr_session(
            &app,
            state.data_dir.clone(),
            &state.innertube,
            &video_id,
            &creds,
        )
        .await
    {
        Ok(WebSabrOutcome::Playable(resolved)) => {
            let ust_bytes = resolved
                .payload
                .sabr
                .as_ref()
                .and_then(|s| s.ustreamer_config.as_deref())
                .and_then(decode_base64_flex);
            po_token_str = Some(resolved.po_token.clone());
            sabr_config = Some(SabrSessionConfig {
                server_abr_streaming_url: resolved.deciphered_sabr_url,
                ustreamer_config: ust_bytes,
                po_token: decode_base64_flex(&resolved.po_token),
                client_version: resolved.client_version,
                duration_seconds: resolved.payload.details.length_seconds,
                formats: resolved.payload.details.formats.clone(),
            });
            resolved.payload
        }
        Ok(WebSabrOutcome::NonPlayable(payload)) => payload,
        Err(err) => {
            eprintln!("[OpenTube] WEB SABR setup failed for {video_id}: {err}");
            // Retrieve clean WEB metadata/playability status so the Watch page can still render
            // details or switch to the isolated YouTube Player fallback.
            state
                .innertube
                .watch(&video_id, None, &creds)
                .await
                .map_err(|e| e.to_string())?
        }
    };

    let stream_ua = if payload.stream_user_agent.is_empty() {
        state.innertube.user_agent().to_string()
    } else {
        payload.stream_user_agent.clone()
    };

    let allow_sabr = sabr_config.is_some();

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    let use_ram = settings.dvr_cache_mode == DvrCacheMode::Ram;
    let max_bytes = if settings.dvr_cache_limit_mb == 0 {
        if use_ram {
            query_system_memory_bytes()
                .map(|(_, avail)| compute_auto_ram_dvr_bytes(avail))
                .unwrap_or(8 * GIB)
        } else {
            16 * GIB
        }
    } else {
        u64::from(settings.dvr_cache_limit_mb.clamp(512, 65_536)) * MIB
    };
    let dvr_options = SabrDvrOptions {
        use_ram,
        max_bytes,
        readahead_ms: i64::from(settings.dvr_readahead_seconds.min(86_400)) * 1000,
    };

    let (session_id, manifest_url) = state
        .proxy
        .register_session_with_dvr(
            RegisteredSession {
                video_id: payload.details.video_id.clone(),
                title: payload.details.title.clone(),
                author: payload.details.author.clone(),
                thumbnail_url: payload.details.thumbnail_url.clone(),
                is_live: payload.details.is_live,
                is_upcoming: payload.details.is_upcoming
                    || payload.playability_status == "LIVE_STREAM_OFFLINE",
                duration_seconds: payload.details.length_seconds,
                formats: payload.details.formats.clone(),
                captions: payload.details.captions.clone(),
                user_agent: stream_ua,
                send_browser_headers: payload.send_browser_headers,
                cookie_header: creds.cookie_header,
                po_token: po_token_str,
                sabr: sabr_config,
            },
            dvr_options,
        )
        .await;
    let audio_manifest_url = state.proxy.audio_manifest_url(&session_id);
    let dvr_status_url = state.proxy.dvr_status_url(&session_id);

    let formats: Vec<ProxiedFormat> = payload
        .details
        .formats
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.url.is_empty() || allow_sabr)
        .map(|(idx, f)| ProxiedFormat {
            itag: f.itag,
            label: format_label(f),
            mime_type: f.mime_type.clone(),
            proxy_url: state.proxy.stream_url_with_index(&session_id, f.itag, idx),
            has_video: f.has_video,
            has_audio: f.has_audio,
            width: f.width,
            height: f.height,
            audio_track_id: f.audio_track_id.clone(),
            audio_track_label: if f.has_audio && !f.has_video && (f.audio_track_id.is_some() || f.audio_track_name.is_some()) {
                Some(f.audio_display_label())
            } else {
                None
            },
        })
        .collect();

    // Collect distinct audio tracks ordered by priority (Original language first).
    let mut audio_tracks: Vec<ProxiedAudioTrack> = Vec::new();
    let mut seen_audio_track_ids = std::collections::HashSet::new();
    for f in payload
        .details
        .formats
        .iter()
        .filter(|f| f.has_audio && !f.has_video && (!f.url.is_empty() || allow_sabr))
    {
        let tid = f
            .audio_track_id
            .clone()
            .unwrap_or_else(|| "default".to_string());
        if !seen_audio_track_ids.insert(tid.clone()) {
            continue;
        }
        let is_primary = audio_tracks.is_empty();
        let lang = f
            .audio_language_code()
            .unwrap_or_else(|| "und".to_string());
        audio_tracks.push(ProxiedAudioTrack {
            id: tid,
            language_code: lang,
            label: f.audio_display_label(),
            role: if is_primary {
                "main".to_string()
            } else {
                "dub".to_string()
            },
            is_original: f.audio_is_original,
            is_auto_dubbed: f.audio_is_auto_dubbed,
            is_default: is_primary,
        });
    }

    let muxed_stream_url = formats
        .iter()
        .find(|f| f.has_video && f.has_audio)
        .map(|f| f.proxy_url.clone());

    let captions: Vec<ProxiedCaption> = payload
        .details
        .captions
        .iter()
        .enumerate()
        .map(|(idx, c)| ProxiedCaption {
            language_code: c.language_code.clone(),
            name: c.name.clone(),
            proxy_url: state.proxy.caption_url(&session_id, idx),
            is_auto_generated: c.is_auto_generated,
        })
        .collect();

    let sponsor_segments = fetch_sponsorblock_if_enabled(&settings, &payload.details).await;

    let is_upcoming_premiere =
        payload.details.is_upcoming || payload.playability_status == "LIVE_STREAM_OFFLINE";
    let is_age_restricted = payload.playability_status == "LOGIN_REQUIRED"
        && payload.playability_reason.as_deref().is_some_and(|r| {
            let lower = r.to_ascii_lowercase();
            lower.contains("age") || lower.contains("inappropriate")
        });
    if is_age_restricted {
        if let Ok(store) = state.store.lock() {
            let _ = store.mark_video_age_restricted(&payload.details.video_id);
        }
    }
    let should_fallback = !is_upcoming_premiere
        && !is_age_restricted
        && (payload.playability_status != "OK"
            || (muxed_stream_url.is_none() && formats.is_empty()));

    Ok(WatchSessionResponse {
        session_id,
        details: payload.details,
        playability_status: payload.playability_status,
        playability_reason: payload.playability_reason,
        manifest_url,
        audio_manifest_url,
        dvr_status_url,
        muxed_stream_url,
        formats,
        audio_tracks,
        captions,
        sponsor_segments,
        should_fallback,
        is_age_restricted,
        uses_account,
    })
}

fn format_label(f: &StreamFormat) -> String {
    if let Some(q) = &f.quality_label {
        if f.has_video && f.has_audio {
            return format!("{q} (muxed)");
        }
        return q.clone();
    }
    if f.has_audio && !f.has_video {
        let kbps = f.bitrate.unwrap_or(0) / 1000;
        return format!("Audio {kbps}kbps");
    }
    format!("itag {}", f.itag)
}

async fn fetch_sponsorblock_if_enabled(
    settings: &AppSettings,
    details: &VideoDetails,
) -> Vec<SponsorSegment> {
    if !settings.use_sponsor_block {
        return Vec::new();
    }
    if settings
        .sponsor_block_excluded_channels
        .iter()
        .any(|c| c == &details.author_id || c.eq_ignore_ascii_case(&details.author))
    {
        return Vec::new();
    }

    let mut categories = Vec::new();
    let pairs = [
        (SponsorCategory::Sponsor, settings.sponsor_block_sponsor.skip),
        (SponsorCategory::Selfpromo, settings.sponsor_block_self_promo.skip),
        (SponsorCategory::Interaction, settings.sponsor_block_interaction.skip),
        (SponsorCategory::Intro, settings.sponsor_block_intro.skip),
        (SponsorCategory::Outro, settings.sponsor_block_outro.skip),
        (SponsorCategory::Preview, settings.sponsor_block_recap.skip),
        (SponsorCategory::MusicOfftopic, settings.sponsor_block_music_off_topic.skip),
        (SponsorCategory::Filler, settings.sponsor_block_filler.skip),
    ];
    for (cat, action) in pairs {
        if action != SponsorAction::DoNothing {
            categories.push(cat);
        }
    }

    if categories.is_empty() {
        return Vec::new();
    }

    match SponsorBlockClient::new(&settings.sponsor_block_url) {
        Ok(client) => client
            .fetch_segments(&details.video_id, &categories)
            .await
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

// =============================================================================
// History & Local Playlists
// =============================================================================

#[tauri::command]
pub fn list_history(state: State<'_, AppState>) -> Result<Vec<HistoryEntry>, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store.list_history().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_age_restricted_videos(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store
        .list_age_restricted_videos()
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn record_watch_history(
    state: State<'_, AppState>,
    entry: HistoryEntry,
) -> Result<(), String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    let settings = store.load_settings().unwrap_or_default();
    if !settings.remember_history {
        return Ok(());
    }
    store.upsert_history(&entry).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn update_watch_progress(
    state: State<'_, AppState>,
    video_id: String,
    watch_progress: f64,
) -> Result<(), String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    let _ = store.update_watch_progress(&video_id, watch_progress);
    Ok(())
}

#[tauri::command]
pub fn remove_history_item(
    state: State<'_, AppState>,
    video_id: String,
) -> Result<Vec<HistoryEntry>, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store
        .delete_history_entry(&video_id)
        .map_err(|e| e.to_string())?;
    store.list_history().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn clear_history(state: State<'_, AppState>) -> Result<(), String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store.clear_history().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_search_history(state: State<'_, AppState>) -> Result<Vec<SearchHistoryEntry>, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store.list_search_history().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn clear_search_history(state: State<'_, AppState>) -> Result<(), String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store.clear_search_history().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_playlists(state: State<'_, AppState>) -> Result<Vec<UserPlaylist>, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store.list_playlists().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn create_playlist(
    state: State<'_, AppState>,
    name: String,
    description: String,
) -> Result<Vec<UserPlaylist>, String> {
    let mut store = state.store.lock().map_err(|e| e.to_string())?;
    let now = now_millis();
    let id = format!("pl-{now}");
    store
        .upsert_playlist(&UserPlaylist {
            id,
            name,
            description,
            protected: false,
            created_at: now,
            last_updated_at: now,
            videos: Vec::new(),
        })
        .map_err(|e| e.to_string())?;
    store.list_playlists().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn rename_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
    name: String,
    description: String,
) -> Result<Vec<UserPlaylist>, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store
        .rename_playlist(&playlist_id, &name, &description)
        .map_err(|e| e.to_string())?;
    store.list_playlists().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn delete_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
) -> Result<Vec<UserPlaylist>, String> {
    let store = state.store.lock().map_err(|e| e.to_string())?;
    store
        .delete_playlist(&playlist_id)
        .map_err(|e| e.to_string())?;
    store.list_playlists().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn add_video_to_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
    video: PlaylistVideo,
) -> Result<Vec<UserPlaylist>, String> {
    let mut store = state.store.lock().map_err(|e| e.to_string())?;
    store
        .add_video_to_playlist(&playlist_id, &video)
        .map_err(|e| e.to_string())?;
    store.list_playlists().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn remove_video_from_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
    playlist_item_id: String,
) -> Result<Vec<UserPlaylist>, String> {
    let mut store = state.store.lock().map_err(|e| e.to_string())?;
    store
        .remove_video_from_playlist(&playlist_id, &playlist_item_id)
        .map_err(|e| e.to_string())?;
    store.list_playlists().map_err(|e| e.to_string())
}

// =============================================================================
// Optional YouTube Account
// =============================================================================

#[tauri::command]
pub fn account_status(state: State<'_, AppState>) -> Result<AccountStatus, String> {
    let mut mgr = state.account.lock().map_err(|e| e.to_string())?;
    Ok(mgr.status())
}

#[tauri::command]
pub async fn account_sign_in(state: State<'_, AppState>) -> Result<AccountActionResult, String> {
    let mut mgr = state.account.lock().map_err(|e| e.to_string())?;
    mgr.sign_in().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn account_finish_sign_in(
    state: State<'_, AppState>,
) -> Result<AccountActionResult, String> {
    let mut mgr = state.account.lock().map_err(|e| e.to_string())?;
    mgr.finish_sign_in().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn account_set_enabled(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<AccountStatus, String> {
    let mut mgr = state.account.lock().map_err(|e| e.to_string())?;
    mgr.set_enabled(enabled).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn account_sign_out(state: State<'_, AppState>) -> Result<AccountActionResult, String> {
    let mut mgr = state.account.lock().map_err(|e| e.to_string())?;
    mgr.sign_out().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn account_import_cookies_dialog(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AccountActionResult, String> {
    let picked = app
        .dialog()
        .file()
        .set_title("Select cookies.txt exported from your browser")
        .add_filter("cookies.txt", &["txt"])
        .blocking_pick_file();

    let Some(file_path) = picked else {
        let mut mgr = state.account.lock().map_err(|e| e.to_string())?;
        return Ok(AccountActionResult {
            status: mgr.status(),
            message: "Import cancelled.".into(),
        });
    };

    let path: PathBuf = file_path.into_path().map_err(|e| e.to_string())?;
    let mut mgr = state.account.lock().map_err(|e| e.to_string())?;
    mgr.import_cookies_txt(&path).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn account_clear_watch_history(state: State<'_, AppState>) -> Result<String, String> {
    let creds = snapshot_creds(&state);
    state
        .innertube
        .clear_account_watch_history(&creds)
        .await
        .map_err(|e| e.to_string())?;
    Ok("Cleared watch history on the signed-in YouTube account.".into())
}

// =============================================================================
// Data Migration & File Import / Export (.db, .csv, .json, .opml)
// =============================================================================

#[tauri::command]
pub async fn import_file_dialog(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<ImportReport>, String> {
    let picked = app
        .dialog()
        .file()
        .set_title("Import Subscriptions or FreeTube Data (.db, .csv, .json, .opml)")
        .add_filter("Supported Imports", &["db", "csv", "json", "opml", "xml"])
        .add_filter("FreeTube Database (.db)", &["db"])
        .add_filter("YouTube / FreeTube CSV (.csv)", &["csv"])
        .add_filter("JSON (.json)", &["json"])
        .add_filter("OPML (.opml)", &["opml", "xml"])
        .blocking_pick_file();

    let Some(file) = picked else {
        return Ok(None);
    };
    let path: PathBuf = file.into_path().map_err(|e| e.to_string())?;
    let mut store = state.store.lock().map_err(|e| e.to_string())?;
    let report = store.import_file(&path).map_err(|e| e.to_string())?;
    Ok(Some(report))
}

#[tauri::command]
pub async fn export_csv_dialog(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    let subs = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store.list_subscriptions().map_err(|e| e.to_string())?
    };
    let csv = export_subscriptions_csv(&subs);

    let picked = app
        .dialog()
        .file()
        .set_title("Export OpenTube Subscriptions as CSV")
        .set_file_name("opentube-subscriptions.csv")
        .add_filter("CSV", &["csv"])
        .blocking_save_file();

    let Some(file) = picked else {
        return Ok(false);
    };
    let path: PathBuf = file.into_path().map_err(|e| e.to_string())?;
    std::fs::write(&path, csv).map_err(|e| e.to_string())?;
    Ok(true)
}

#[tauri::command]
pub async fn import_freetube_dir_dialog(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<ImportReport>, String> {
    let picked = app
        .dialog()
        .file()
        .set_title("Select FreeTube data folder (containing profiles.db / playlists.db)")
        .blocking_pick_folder();

    let Some(folder) = picked else {
        return Ok(None);
    };
    let path: PathBuf = folder.into_path().map_err(|e| e.to_string())?;
    let mut store = state.store.lock().map_err(|e| e.to_string())?;
    let report = store
        .import_freetube_directory(&path)
        .map_err(|e| e.to_string())?;
    Ok(Some(report))
}

#[tauri::command]
pub async fn import_opml_dialog(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<usize, String> {
    let picked = app
        .dialog()
        .file()
        .set_title("Import YouTube Subscriptions OPML")
        .add_filter("OPML", &["opml", "xml"])
        .blocking_pick_file();

    let Some(file) = picked else {
        return Ok(0);
    };
    let path: PathBuf = file.into_path().map_err(|e| e.to_string())?;
    let xml = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let subs = parse_opml(&xml);
    let count = subs.len();
    let store = state.store.lock().map_err(|e| e.to_string())?;
    for sub in subs {
        store.upsert_subscription(&sub).map_err(|e| e.to_string())?;
    }
    Ok(count)
}

#[tauri::command]
pub async fn export_opml_dialog(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    let subs = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store.list_subscriptions().map_err(|e| e.to_string())?
    };
    let xml = export_opml(&subs);

    let picked = app
        .dialog()
        .file()
        .set_title("Export OpenTube Subscriptions as OPML")
        .set_file_name("opentube-subscriptions.opml")
        .add_filter("OPML", &["opml", "xml"])
        .blocking_save_file();

    let Some(file) = picked else {
        return Ok(false);
    };
    let path: PathBuf = file.into_path().map_err(|e| e.to_string())?;
    std::fs::write(&path, xml).map_err(|e| e.to_string())?;
    Ok(true)
}

#[tauri::command]
pub async fn export_backup_dialog(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    let json = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        let backup = store.export_backup().map_err(|e| e.to_string())?;
        serde_json::to_string_pretty(&backup).map_err(|e| e.to_string())?
    };

    let picked = app
        .dialog()
        .file()
        .set_title("Export Full OpenTube Backup (.json)")
        .set_file_name("opentube-backup.json")
        .add_filter("OpenTube JSON Backup", &["json"])
        .blocking_save_file();

    let Some(file) = picked else {
        return Ok(false);
    };
    let path: PathBuf = file.into_path().map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| e.to_string())?;
    Ok(true)
}

#[tauri::command]
pub async fn pick_screenshot_folder_dialog(app: AppHandle) -> Result<Option<String>, String> {
    let picked = app
        .dialog()
        .file()
        .set_title("Select default folder for OpenTube screenshots")
        .blocking_pick_folder();
    match picked {
        Some(f) => {
            let path = f.into_path().map_err(|e| e.to_string())?;
            Ok(Some(path.to_string_lossy().into_owned()))
        }
        None => Ok(None),
    }
}

#[tauri::command]
pub async fn save_screenshot_data(
    app: AppHandle,
    state: State<'_, AppState>,
    suggested_filename: String,
    extension: String,
    bytes: Vec<u8>,
) -> Result<Option<String>, String> {
    let settings = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store.load_settings().unwrap_or_default()
    };

    let ext = match extension.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "jpg",
        "webp" => "webp",
        _ => "png",
    };

    let safe_name: String = suggested_filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let final_name = if safe_name.ends_with(&format!(".{ext}")) {
        safe_name
    } else {
        format!("{safe_name}.{ext}")
    };

    if settings.screenshot_mode == ot_domain::ScreenshotMode::DefaultFolder
        && !settings.screenshot_folder_path.trim().is_empty()
    {
        let dir = PathBuf::from(settings.screenshot_folder_path.trim());
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let dest = dir.join(&final_name);
        std::fs::write(&dest, &bytes).map_err(|e| e.to_string())?;
        return Ok(Some(dest.to_string_lossy().into_owned()));
    }

    let picked = app
        .dialog()
        .file()
        .set_title("Save Video Screenshot")
        .set_file_name(&final_name)
        .add_filter("Image", &[ext])
        .blocking_save_file();

    let Some(file) = picked else {
        return Ok(None);
    };
    let dest = file.into_path().map_err(|e| e.to_string())?;
    std::fs::write(&dest, &bytes).map_err(|e| e.to_string())?;
    Ok(Some(dest.to_string_lossy().into_owned()))
}

// =============================================================================
// Player OS Helpers & YouTube Player Fallback
// =============================================================================

#[tauri::command]
pub fn set_prevent_sleep(active: bool) {
    power::set_prevent_sleep(active);
}

#[tauri::command]
pub fn open_external_url(app: AppHandle, url: String) -> Result<(), String> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err("Only http:// and https:// URLs can be opened externally".into());
    }
    app.opener()
        .open_url(&url, None::<&str>)
        .map_err(|e| e.to_string())
}

// NOTE: These commands MUST be `async` so they execute off the main UI thread.
// In Tauri v2, `Window::add_child` dispatches to `run_on_main_thread` and blocks on `rx.recv()`,
// which deadlocks the Windows WebView2 main thread if called from a synchronous command.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn open_youtube_fallback(
    app: AppHandle,
    state: State<'_, AppState>,
    video_id: String,
    start_seconds: u32,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<(), String> {
    let data_dir = state.data_dir.clone();
    let active_cookies = {
        let mut mgr = state.account.lock().map_err(|e| e.to_string())?;
        mgr.active_account_cookies()
    };
    let rect = youtube_fallback::FallbackRect {
        x,
        y,
        width,
        height,
    };

    tokio::task::spawn_blocking(move || {
        youtube_fallback::open_fallback(
            &app,
            &data_dir,
            active_cookies,
            &video_id,
            start_seconds,
            rect,
        )
    })
    .await
    .map_err(|e| format!("Fallback task failed: {e}"))?
}

#[tauri::command]
pub async fn resize_youtube_fallback(
    app: AppHandle,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<(), String> {
    youtube_fallback::resize_fallback(&app, x, y, width, height)
}

#[tauri::command]
pub async fn close_youtube_fallback(app: AppHandle) {
    youtube_fallback::close_fallback(&app);
}

// =============================================================================
// Video & MP3 Downloads + FFmpeg Management
// =============================================================================

async fn resolve_or_register_download_session(
    app: &AppHandle,
    state: &AppState,
    video_id: &str,
    existing_session_id: Option<&str>,
) -> Result<(String, RegisteredSession), String> {
    if let Some(sid) = existing_session_id.filter(|s| !s.trim().is_empty()) {
        if let Some(existing) = state.proxy.get_session(sid).await {
            if existing.video_id == video_id {
                return Ok((sid.to_string(), existing));
            }
        }
    }

    let creds = snapshot_creds(state);
    let mut sabr_config: Option<SabrSessionConfig> = None;
    let payload = match state
        .botguard
        .prepare_web_sabr_session(
            app,
            state.data_dir.clone(),
            &state.innertube,
            video_id,
            &creds,
        )
        .await
    {
        Ok(WebSabrOutcome::Playable(resolved)) => {
            let ust_bytes = resolved
                .payload
                .sabr
                .as_ref()
                .and_then(|s| s.ustreamer_config.as_deref())
                .and_then(decode_base64_flex);
            sabr_config = Some(SabrSessionConfig {
                server_abr_streaming_url: resolved.deciphered_sabr_url,
                ustreamer_config: ust_bytes,
                po_token: decode_base64_flex(&resolved.po_token),
                client_version: resolved.client_version,
                duration_seconds: resolved.payload.details.length_seconds,
                formats: resolved.payload.details.formats.clone(),
            });
            resolved.payload
        }
        Ok(WebSabrOutcome::NonPlayable(payload)) => payload,
        Err(err) => {
            return Err(format!("Could not prepare video streams for download: {err}"));
        }
    };

    let stream_ua = if payload.stream_user_agent.is_empty() {
        state.innertube.user_agent().to_string()
    } else {
        payload.stream_user_agent.clone()
    };

    let session = RegisteredSession {
        video_id: payload.details.video_id.clone(),
        title: payload.details.title.clone(),
        author: payload.details.author.clone(),
        thumbnail_url: payload.details.thumbnail_url.clone(),
        is_live: payload.details.is_live,
        is_upcoming: payload.details.is_upcoming
            || payload.playability_status == "LIVE_STREAM_OFFLINE",
        duration_seconds: payload.details.length_seconds,
        formats: payload.details.formats.clone(),
        captions: payload.details.captions.clone(),
        user_agent: stream_ua,
        send_browser_headers: payload.send_browser_headers,
        cookie_header: creds.cookie_header,
        po_token: None,
        sabr: sabr_config,
    };
    let (session_id, _manifest_url) = state.proxy.register_session(session.clone()).await;
    Ok((session_id, session))
}

#[tauri::command]
pub fn check_ffmpeg(state: State<'_, AppState>) -> Result<FfmpegStatus, String> {
    let settings = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store.load_settings().unwrap_or_default()
    };
    Ok(state
        .downloads
        .ffmpeg_status(&settings.ffmpeg_path, &state.data_dir))
}

#[tauri::command]
pub async fn install_ffmpeg(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<FfmpegStatus, String> {
    state
        .downloads
        .install_ffmpeg(app, state.data_dir.clone())
        .await
}

#[tauri::command]
pub async fn pick_download_folder_dialog(app: AppHandle) -> Result<Option<String>, String> {
    let picked = app
        .dialog()
        .file()
        .set_title("Select default folder for OpenTube downloads")
        .blocking_pick_folder();
    match picked {
        Some(f) => {
            let path = f.into_path().map_err(|e| e.to_string())?;
            Ok(Some(path.to_string_lossy().into_owned()))
        }
        None => Ok(None),
    }
}

#[tauri::command]
pub async fn pick_ffmpeg_binary_dialog(app: AppHandle) -> Result<Option<String>, String> {
    let dlg = app.dialog().file().set_title("Locate FFmpeg executable");
    #[cfg(windows)]
    let dlg = dlg.add_filter("Executable", &["exe"]);
    let picked = dlg.blocking_pick_file();
    match picked {
        Some(f) => {
            let path = f.into_path().map_err(|e| e.to_string())?;
            Ok(Some(path.to_string_lossy().into_owned()))
        }
        None => Ok(None),
    }
}

#[tauri::command]
pub async fn get_download_options(
    app: AppHandle,
    state: State<'_, AppState>,
    video_id: String,
    session_id: Option<String>,
) -> Result<DownloadOptionsResponse, String> {
    let settings = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store.load_settings().unwrap_or_default()
    };
    let (sid, session) =
        resolve_or_register_download_session(&app, &state, &video_id, session_id.as_deref())
            .await?;

    let (video_options, best_audio) =
        build_download_options(&session.formats, session.duration_seconds);
    let ffmpeg = state
        .downloads
        .ffmpeg_status(&settings.ffmpeg_path, &state.data_dir);

    Ok(DownloadOptionsResponse {
        video_id: session.video_id,
        title: session.title,
        author: session.author,
        length_seconds: session.duration_seconds,
        thumbnail_url: session.thumbnail_url,
        session_id: sid,
        is_live: session.is_live,
        is_upcoming: session.is_upcoming,
        video_options,
        best_audio,
        ffmpeg,
    })
}

#[tauri::command]
pub async fn start_download(
    app: AppHandle,
    state: State<'_, AppState>,
    request: StartDownloadRequest,
) -> Result<Option<DownloadJob>, String> {
    let settings = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store.load_settings().unwrap_or_default()
    };

    let ffmpeg = state
        .downloads
        .ffmpeg_status(&settings.ffmpeg_path, &state.data_dir);

    let needs_ffmpeg = request.clip.is_some()
        || match &request.target {
            DownloadTarget::AudioMp3 { .. } => true,
            DownloadTarget::Video {
                video_itag,
                audio_itag,
                ..
            } => video_itag != audio_itag,
        };
    if needs_ffmpeg && !ffmpeg.available {
        return Err(
            "FFmpeg is required for HD muxing and MP3 conversion. Click 'Download FFmpeg' first."
                .to_string(),
        );
    }
    let ffmpeg_bin = PathBuf::from(ffmpeg.path.unwrap_or_default());

    let (_sid, session) = resolve_or_register_download_session(
        &app,
        &state,
        &request.video_id,
        request.session_id.as_deref(),
    )
    .await?;

    if session.is_live || session.is_upcoming {
        return Err("Live streams and upcoming premieres cannot be downloaded.".to_string());
    }

    let normalized_clip: Option<ClipRange> = if let Some(c) = request.clip {
        let max_dur = session.duration_seconds.max(0) as u64;
        let end = if max_dur > 0 {
            c.end_seconds.min(max_dur)
        } else {
            c.end_seconds
        };
        if end <= c.start_seconds {
            return Err("Clip Mark Out must be later than Mark In.".to_string());
        }
        if c.start_seconds == 0 && max_dur > 0 && end >= max_dur {
            None
        } else {
            Some(ClipRange {
                start_seconds: c.start_seconds,
                end_seconds: end,
                exact_cut: c.exact_cut,
            })
        }
    } else {
        None
    };

    let title = if request.title.trim().is_empty() {
        session.title.clone()
    } else {
        request.title.clone()
    };
    let author = if request.author.trim().is_empty() {
        session.author.clone()
    } else {
        request.author.clone()
    };
    let thumbnail_url = request
        .thumbnail_url
        .clone()
        .or_else(|| session.thumbnail_url.clone());

    let clip_file_tag = normalized_clip.map(|c| {
        format!(
            "{}-{}",
            format_filename_ts(c.start_seconds),
            format_filename_ts(c.end_seconds)
        )
    });

    let (ext, suffix, filter_name) = match &request.target {
        DownloadTarget::Video {
            container, label, ..
        } => {
            let clean_ext = if container.eq_ignore_ascii_case("mkv") {
                "mkv"
            } else {
                "mp4"
            };
            let short_tag = label.split_whitespace().next().unwrap_or("video");
            let combined_tag = match &clip_file_tag {
                Some(ct) => format!("{short_tag} {ct}"),
                None => short_tag.to_string(),
            };
            let fname = if clean_ext == "mkv" {
                "Matroska Video"
            } else {
                "MP4 Video"
            };
            (clean_ext, Some(combined_tag), fname)
        }
        DownloadTarget::AudioMp3 { .. } => ("mp3", clip_file_tag, "MP3 Audio"),
    };

    let suggested = suggested_filename(&title, suffix.as_deref(), ext);
    let base_dir = if settings.download_folder_path.trim().is_empty() {
        default_downloads_dir()
    } else {
        PathBuf::from(settings.download_folder_path.trim())
    };

    let prompt = request.prompt_location || settings.download_mode == DownloadMode::PromptFolder;
    let output_path = if prompt {
        let mut dlg = app
            .dialog()
            .file()
            .set_title("Save OpenTube Download")
            .set_file_name(&suggested)
            .add_filter(filter_name, &[ext]);
        if base_dir.is_dir() {
            dlg = dlg.set_directory(&base_dir);
        }
        let Some(picked) = dlg.blocking_save_file() else {
            return Ok(None);
        };
        picked.into_path().map_err(|e| e.to_string())?
    } else {
        std::fs::create_dir_all(&base_dir).map_err(|e| e.to_string())?;
        resolve_unique_path(&base_dir, &suggested)
    };

    let job = state.downloads.enqueue(
        app,
        session,
        title,
        author,
        thumbnail_url,
        request.target,
        normalized_clip,
        output_path,
        ffmpeg_bin,
    );
    Ok(Some(job))
}

fn format_filename_ts(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h:02}h{m:02}m{s:02}s")
    } else {
        format!("{m:02}m{s:02}s")
    }
}

#[tauri::command]
pub fn list_downloads(state: State<'_, AppState>) -> Vec<DownloadJob> {
    state.downloads.list_jobs()
}

#[tauri::command]
pub fn cancel_download(
    app: AppHandle,
    state: State<'_, AppState>,
    job_id: String,
) -> Vec<DownloadJob> {
    state.downloads.cancel_job(&app, &job_id)
}

#[tauri::command]
pub fn clear_finished_downloads(state: State<'_, AppState>) -> Vec<DownloadJob> {
    state.downloads.clear_finished()
}

#[tauri::command]
pub fn open_downloaded_path(
    app: AppHandle,
    path: String,
    reveal_folder: bool,
) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Err("File no longer exists on disk.".to_string());
    }
    if reveal_folder {
        app.opener()
            .reveal_item_in_dir(&p)
            .map_err(|e| e.to_string())
    } else {
        app.opener()
            .open_path(&path, None::<&str>)
            .map_err(|e| e.to_string())
    }
}
