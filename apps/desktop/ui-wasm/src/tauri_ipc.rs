//! Typed async bindings from Rust WASM (`ot-ui-wasm`) to Tauri v2 IPC commands
//! and `window.otBridge` browser-only helpers (Shaka DASH, canvas screenshots, PiP/fullscreen).

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Element, HtmlVideoElement};

use ot_domain::{
    AccountActionResult, AccountStatus, AppSettings, ChannelAbout, ChannelDetails, ChannelHome,
    ChannelVideoSort, DownloadJob, DownloadOptionsResponse, FfmpegStatus, HistoryEntry,
    PlaylistSummary, PlaylistVideo, SearchFilters, SearchHistoryEntry, SearchResults,
    SponsorSegment, StartDownloadRequest, Subscription, UserPlaylist, VideoDetails, VideoSummary,
};
use ot_ipc::ImportReport;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = invokeTauri)]
    fn js_invoke_tauri(cmd: &str, args: JsValue) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = listenTauriEvent)]
    pub fn bridge_listen_tauri_event(event_name: &str, cb: &Closure<dyn FnMut(JsValue)>);

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = mountDash)]
    fn js_mount_dash(
        video_el: &HtmlVideoElement,
        manifest_url: &str,
        default_quality: &str,
        preferred_audio_lang: &str,
        preferred_audio_role: &str,
        start_time: f64,
        on_error: &Closure<dyn FnMut(String)>,
    ) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = destroyPlayer)]
    fn js_destroy_player() -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = selectDashQuality)]
    pub fn bridge_select_dash_quality(value: &str) -> bool;

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = selectDashAudioTrack)]
    pub fn bridge_select_dash_audio_track(language: &str, role: &str) -> bool;

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = getActiveDashHeight)]
    pub fn bridge_get_active_dash_height() -> u32;

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = setCaptionTrack)]
    pub fn bridge_set_caption_track(video_el: &HtmlVideoElement, track_url: &str);

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = setVideoRotation)]
    pub fn bridge_set_video_rotation(
        video_el: &HtmlVideoElement,
        stage_el: &Element,
        degrees: i32,
    ) -> i32;

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = fetchDvrStatus)]
    fn js_fetch_dvr_status(url: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = captureScreenshot)]
    fn js_capture_screenshot(
        video_el: &HtmlVideoElement,
        format: &str,
        quality_pct: u8,
        to_clipboard: bool,
    ) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = observeFallbackBounds)]
    pub fn bridge_observe_fallback_bounds(
        stage_el: &Element,
        scroll_el: &Element,
        on_rect: &Closure<dyn FnMut(f64, f64, f64, f64)>,
    );

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = stopFallbackObserver)]
    pub fn bridge_stop_fallback_observer();

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = togglePip)]
    fn js_toggle_pip(video_el: &HtmlVideoElement) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = toggleFullscreen)]
    fn js_toggle_fullscreen(el: &Element) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["window", "otBridge"], js_name = copyText)]
    fn js_copy_text(text: &str) -> js_sys::Promise;
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct ProxiedFormat {
    pub itag: u32,
    pub label: String,
    pub mime_type: String,
    pub proxy_url: String,
    pub has_video: bool,
    pub has_audio: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(default)]
    pub audio_track_id: Option<String>,
    #[serde(default)]
    pub audio_track_label: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct ProxiedAudioTrack {
    pub id: String,
    pub language_code: String,
    pub label: String,
    pub role: String,
    #[serde(default)]
    pub is_original: bool,
    #[serde(default)]
    pub is_auto_dubbed: bool,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct ProxiedCaption {
    pub language_code: String,
    pub name: String,
    pub proxy_url: String,
    pub is_auto_generated: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct WatchSessionResponse {
    pub session_id: String,
    pub details: VideoDetails,
    pub playability_status: String,
    pub playability_reason: Option<String>,
    pub manifest_url: String,
    #[serde(default)]
    pub audio_manifest_url: String,
    #[serde(default)]
    pub dvr_status_url: String,
    pub muxed_stream_url: Option<String>,
    pub formats: Vec<ProxiedFormat>,
    #[serde(default)]
    pub audio_tracks: Vec<ProxiedAudioTrack>,
    pub captions: Vec<ProxiedCaption>,
    pub sponsor_segments: Vec<SponsorSegment>,
    pub should_fallback: bool,
    #[serde(default)]
    pub is_age_restricted: bool,
    pub uses_account: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePlaylistPage {
    pub summary: PlaylistSummary,
    pub videos: Vec<VideoSummary>,
    pub continuation: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct DvrStatus {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub ranges: Vec<(f64, f64)>,
    #[serde(default)]
    pub cached_bytes: u64,
    #[serde(default)]
    pub ram_bytes: u64,
    #[serde(default)]
    pub disk_bytes: u64,
    #[serde(default)]
    pub max_disk_bytes: u64,
    #[serde(default)]
    pub prefetching: bool,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub speed_bps: u64,
    #[serde(default)]
    pub total_downloaded_bytes: u64,
    #[serde(default)]
    pub in_flight_bytes: u64,
    #[serde(default)]
    pub in_flight_total_bytes: u64,
    #[serde(default)]
    pub backoff_ms: u64,
    #[serde(default)]
    pub reconnects: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemMemoryInfo {
    pub total_mb: u64,
    pub available_mb: u64,
    pub auto_ram_dvr_mb: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashMountResult {
    pub ok: bool,
    pub heights: Vec<u32>,
    pub selected_height: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotCaptureResult {
    pub ok: bool,
    #[serde(default)]
    pub copied_to_clipboard: bool,
    #[serde(default)]
    pub bytes: Vec<u8>,
    #[serde(default)]
    pub error: Option<String>,
}

fn js_err_to_string(err: JsValue) -> String {
    err.as_string()
        .or_else(|| {
            js_sys::Reflect::get(&err, &JsValue::from_str("message"))
                .ok()
                .and_then(|v| v.as_string())
        })
        .unwrap_or_else(|| format!("{err:?}"))
}

pub async fn invoke_no_args<T: DeserializeOwned>(cmd: &str) -> Result<T, String> {
    let val = JsFuture::from(js_invoke_tauri(cmd, js_sys::Object::new().into()))
        .await
        .map_err(js_err_to_string)?;
    serde_wasm_bindgen::from_value(val).map_err(|e| e.to_string())
}

pub async fn invoke<A: Serialize, T: DeserializeOwned>(cmd: &str, args: &A) -> Result<T, String> {
    let ser = serde_wasm_bindgen::Serializer::json_compatible();
    let js_args = args.serialize(&ser).map_err(|e| e.to_string())?;
    let val = JsFuture::from(js_invoke_tauri(cmd, js_args))
        .await
        .map_err(js_err_to_string)?;
    serde_wasm_bindgen::from_value(val).map_err(|e| e.to_string())
}

pub async fn invoke_unit<A: Serialize>(cmd: &str, args: &A) -> Result<(), String> {
    let ser = serde_wasm_bindgen::Serializer::json_compatible();
    let js_args = args.serialize(&ser).map_err(|e| e.to_string())?;
    JsFuture::from(js_invoke_tauri(cmd, js_args))
        .await
        .map_err(js_err_to_string)?;
    Ok(())
}

pub async fn invoke_unit_no_args(cmd: &str) -> Result<(), String> {
    JsFuture::from(js_invoke_tauri(cmd, js_sys::Object::new().into()))
        .await
        .map_err(js_err_to_string)?;
    Ok(())
}

// --- Bridge async helpers ---

pub async fn mount_dash(
    video_el: &HtmlVideoElement,
    manifest_url: &str,
    default_quality: &str,
    preferred_audio_lang: &str,
    preferred_audio_role: &str,
    start_time: f64,
    on_error: &Closure<dyn FnMut(String)>,
) -> DashMountResult {
    match JsFuture::from(js_mount_dash(
        video_el,
        manifest_url,
        default_quality,
        preferred_audio_lang,
        preferred_audio_role,
        start_time,
        on_error,
    ))
    .await
    {
        Ok(val) => serde_wasm_bindgen::from_value(val).unwrap_or(DashMountResult {
            ok: false,
            heights: Vec::new(),
            selected_height: None,
        }),
        Err(_) => DashMountResult {
            ok: false,
            heights: Vec::new(),
            selected_height: None,
        },
    }
}

pub async fn destroy_player() {
    let _ = JsFuture::from(js_destroy_player()).await;
}

pub async fn capture_screenshot(
    video_el: &HtmlVideoElement,
    format: &str,
    quality_pct: u8,
    to_clipboard: bool,
) -> Result<ScreenshotCaptureResult, String> {
    let val = JsFuture::from(js_capture_screenshot(
        video_el,
        format,
        quality_pct,
        to_clipboard,
    ))
    .await
    .map_err(js_err_to_string)?;
    serde_wasm_bindgen::from_value(val).map_err(|e| e.to_string())
}

pub async fn toggle_pip(video_el: &HtmlVideoElement) -> Result<(), String> {
    JsFuture::from(js_toggle_pip(video_el))
        .await
        .map_err(js_err_to_string)?;
    Ok(())
}

pub async fn toggle_fullscreen(el: &Element) -> Result<(), String> {
    JsFuture::from(js_toggle_fullscreen(el))
        .await
        .map_err(js_err_to_string)?;
    Ok(())
}

pub async fn copy_text(text: &str) -> Result<(), String> {
    JsFuture::from(js_copy_text(text))
        .await
        .map_err(js_err_to_string)?;
    Ok(())
}

// --- Strongly-typed Tauri command wrappers ---

pub async fn get_settings() -> Result<AppSettings, String> {
    invoke_no_args("get_settings").await
}

pub async fn save_settings(settings: &AppSettings) -> Result<AppSettings, String> {
    #[derive(Serialize)]
    struct Args<'a> {
        settings: &'a AppSettings,
    }
    invoke("save_settings", &Args { settings }).await
}

pub async fn list_subscriptions() -> Result<Vec<Subscription>, String> {
    invoke_no_args("list_subscriptions").await
}

pub async fn subscribe_channel(
    channel_id: &str,
    name: &str,
    thumbnail_url: Option<&str>,
) -> Result<Vec<Subscription>, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        channel_id: &'a str,
        name: &'a str,
        thumbnail_url: Option<&'a str>,
    }
    invoke(
        "subscribe_channel",
        &Args {
            channel_id,
            name,
            thumbnail_url,
        },
    )
    .await
}

pub async fn unsubscribe_channel(channel_id: &str) -> Result<Vec<Subscription>, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        channel_id: &'a str,
    }
    invoke("unsubscribe_channel", &Args { channel_id }).await
}

pub async fn update_subscription_tags(
    channel_id: &str,
    tags: &[String],
) -> Result<Vec<Subscription>, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        channel_id: &'a str,
        tags: &'a [String],
    }
    invoke("update_subscription_tags", &Args { channel_id, tags }).await
}

pub async fn backfill_channel_avatars(force: bool) -> Result<Vec<Subscription>, String> {
    #[derive(Serialize)]
    struct Args {
        force: bool,
    }
    invoke("backfill_channel_avatars", &Args { force }).await
}

pub async fn refresh_subscriptions(force: bool) -> Result<Vec<VideoSummary>, String> {
    #[derive(Serialize)]
    struct Args {
        force: bool,
    }
    invoke("refresh_subscriptions", &Args { force }).await
}

pub async fn search_videos(
    query: &str,
    filters: Option<&SearchFilters>,
    continuation: Option<&str>,
) -> Result<SearchResults, String> {
    #[derive(Serialize)]
    struct Args<'a> {
        query: &'a str,
        filters: Option<&'a SearchFilters>,
        continuation: Option<&'a str>,
    }
    invoke(
        "search_videos",
        &Args {
            query,
            filters,
            continuation,
        },
    )
    .await
}

pub async fn search_suggestions(query: &str) -> Result<Vec<String>, String> {
    #[derive(Serialize)]
    struct Args<'a> {
        query: &'a str,
    }
    invoke("search_suggestions", &Args { query }).await
}

pub async fn get_channel(
    id_or_handle: &str,
    sort: ChannelVideoSort,
    continuation: Option<&str>,
    channel_name: Option<&str>,
) -> Result<ChannelDetails, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        id_or_handle: &'a str,
        sort: ChannelVideoSort,
        continuation: Option<&'a str>,
        channel_name: Option<&'a str>,
    }
    invoke(
        "get_channel",
        &Args {
            id_or_handle,
            sort,
            continuation,
            channel_name,
        },
    )
    .await
}

pub async fn get_channel_home(
    id_or_handle: &str,
    channel_name: Option<&str>,
) -> Result<ChannelHome, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        id_or_handle: &'a str,
        channel_name: Option<&'a str>,
    }
    invoke(
        "get_channel_home",
        &Args {
            id_or_handle,
            channel_name,
        },
    )
    .await
}

pub async fn get_channel_about(
    id_or_handle: &str,
    about_token: Option<&str>,
) -> Result<ChannelAbout, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        id_or_handle: &'a str,
        about_token: Option<&'a str>,
    }
    invoke(
        "get_channel_about",
        &Args {
            id_or_handle,
            about_token,
        },
    )
    .await
}

pub async fn get_playlist(
    playlist_id: &str,
    continuation: Option<&str>,
) -> Result<RemotePlaylistPage, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        playlist_id: &'a str,
        continuation: Option<&'a str>,
    }
    invoke(
        "get_playlist",
        &Args {
            playlist_id,
            continuation,
        },
    )
    .await
}

pub async fn prepare_watch(video_id: &str) -> Result<WatchSessionResponse, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        video_id: &'a str,
    }
    invoke("prepare_watch", &Args { video_id }).await
}

pub async fn list_history() -> Result<Vec<HistoryEntry>, String> {
    invoke_no_args("list_history").await
}

pub async fn list_age_restricted_videos() -> Result<Vec<String>, String> {
    invoke_no_args("list_age_restricted_videos").await
}

pub async fn record_watch_history(entry: &HistoryEntry) -> Result<(), String> {
    #[derive(Serialize)]
    struct Args<'a> {
        entry: &'a HistoryEntry,
    }
    invoke_unit("record_watch_history", &Args { entry }).await
}

pub async fn update_watch_progress(video_id: &str, watch_progress: f64) -> Result<(), String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        video_id: &'a str,
        watch_progress: f64,
    }
    invoke_unit(
        "update_watch_progress",
        &Args {
            video_id,
            watch_progress,
        },
    )
    .await
}

pub async fn remove_history_item(video_id: &str) -> Result<Vec<HistoryEntry>, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        video_id: &'a str,
    }
    invoke("remove_history_item", &Args { video_id }).await
}

pub async fn clear_history() -> Result<(), String> {
    invoke_unit_no_args("clear_history").await
}

pub async fn list_search_history() -> Result<Vec<SearchHistoryEntry>, String> {
    invoke_no_args("list_search_history").await
}

pub async fn clear_search_history() -> Result<(), String> {
    invoke_unit_no_args("clear_search_history").await
}

pub async fn list_playlists() -> Result<Vec<UserPlaylist>, String> {
    invoke_no_args("list_playlists").await
}

pub async fn create_playlist(name: &str, description: &str) -> Result<Vec<UserPlaylist>, String> {
    #[derive(Serialize)]
    struct Args<'a> {
        name: &'a str,
        description: &'a str,
    }
    invoke("create_playlist", &Args { name, description }).await
}

pub async fn rename_playlist(
    playlist_id: &str,
    name: &str,
    description: &str,
) -> Result<Vec<UserPlaylist>, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        playlist_id: &'a str,
        name: &'a str,
        description: &'a str,
    }
    invoke(
        "rename_playlist",
        &Args {
            playlist_id,
            name,
            description,
        },
    )
    .await
}

pub async fn delete_playlist(playlist_id: &str) -> Result<Vec<UserPlaylist>, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        playlist_id: &'a str,
    }
    invoke("delete_playlist", &Args { playlist_id }).await
}

pub async fn add_video_to_playlist(
    playlist_id: &str,
    video: &PlaylistVideo,
) -> Result<Vec<UserPlaylist>, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        playlist_id: &'a str,
        video: &'a PlaylistVideo,
    }
    invoke("add_video_to_playlist", &Args { playlist_id, video }).await
}

pub async fn remove_video_from_playlist(
    playlist_id: &str,
    playlist_item_id: &str,
) -> Result<Vec<UserPlaylist>, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        playlist_id: &'a str,
        playlist_item_id: &'a str,
    }
    invoke(
        "remove_video_from_playlist",
        &Args {
            playlist_id,
            playlist_item_id,
        },
    )
    .await
}

pub async fn account_status() -> Result<AccountStatus, String> {
    invoke_no_args("account_status").await
}

pub async fn account_sign_in() -> Result<AccountActionResult, String> {
    invoke_no_args("account_sign_in").await
}

pub async fn account_finish_sign_in() -> Result<AccountActionResult, String> {
    invoke_no_args("account_finish_sign_in").await
}

pub async fn account_set_enabled(enabled: bool) -> Result<AccountStatus, String> {
    #[derive(Serialize)]
    struct Args {
        enabled: bool,
    }
    invoke("account_set_enabled", &Args { enabled }).await
}

pub async fn account_sign_out() -> Result<AccountActionResult, String> {
    invoke_no_args("account_sign_out").await
}

pub async fn account_import_cookies_dialog() -> Result<AccountActionResult, String> {
    invoke_no_args("account_import_cookies_dialog").await
}

pub async fn account_clear_watch_history() -> Result<String, String> {
    invoke_no_args("account_clear_watch_history").await
}

pub async fn import_file_dialog() -> Result<Option<ImportReport>, String> {
    invoke_no_args("import_file_dialog").await
}

pub async fn import_freetube_dir_dialog() -> Result<Option<ImportReport>, String> {
    invoke_no_args("import_freetube_dir_dialog").await
}

pub async fn export_csv_dialog() -> Result<bool, String> {
    invoke_no_args("export_csv_dialog").await
}

pub async fn export_opml_dialog() -> Result<bool, String> {
    invoke_no_args("export_opml_dialog").await
}

pub async fn export_backup_dialog() -> Result<bool, String> {
    invoke_no_args("export_backup_dialog").await
}

pub async fn pick_screenshot_folder_dialog() -> Result<Option<String>, String> {
    invoke_no_args("pick_screenshot_folder_dialog").await
}

pub async fn save_screenshot_data(
    suggested_filename: &str,
    extension: &str,
    bytes: Vec<u8>,
) -> Result<Option<String>, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        suggested_filename: &'a str,
        extension: &'a str,
        bytes: Vec<u8>,
    }
    invoke(
        "save_screenshot_data",
        &Args {
            suggested_filename,
            extension,
            bytes,
        },
    )
    .await
}

pub async fn set_prevent_sleep(active: bool) {
    #[derive(Serialize)]
    struct Args {
        active: bool,
    }
    let _ = invoke_unit("set_prevent_sleep", &Args { active }).await;
}

pub async fn open_external_url(url: &str) -> Result<(), String> {
    #[derive(Serialize)]
    struct Args<'a> {
        url: &'a str,
    }
    invoke_unit("open_external_url", &Args { url }).await
}

pub async fn open_youtube_fallback(
    video_id: &str,
    start_seconds: u32,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<(), String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        video_id: &'a str,
        start_seconds: u32,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }
    invoke_unit(
        "open_youtube_fallback",
        &Args {
            video_id,
            start_seconds,
            x,
            y,
            width,
            height,
        },
    )
    .await
}

pub async fn resize_youtube_fallback(x: f64, y: f64, width: f64, height: f64) {
    #[derive(Serialize)]
    struct Args {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }
    let _ = invoke_unit(
        "resize_youtube_fallback",
        &Args {
            x,
            y,
            width,
            height,
        },
    )
    .await;
}

pub async fn close_youtube_fallback() {
    let _ = invoke_unit_no_args("close_youtube_fallback").await;
}

// --- Downloads & FFmpeg ---

pub async fn check_ffmpeg() -> Result<FfmpegStatus, String> {
    invoke_no_args("check_ffmpeg").await
}

pub async fn install_ffmpeg() -> Result<FfmpegStatus, String> {
    invoke_no_args("install_ffmpeg").await
}

pub async fn pick_download_folder_dialog() -> Result<Option<String>, String> {
    invoke_no_args("pick_download_folder_dialog").await
}

pub async fn pick_ffmpeg_binary_dialog() -> Result<Option<String>, String> {
    invoke_no_args("pick_ffmpeg_binary_dialog").await
}

pub async fn get_download_options(
    video_id: &str,
    session_id: Option<&str>,
) -> Result<DownloadOptionsResponse, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        video_id: &'a str,
        session_id: Option<&'a str>,
    }
    invoke(
        "get_download_options",
        &Args {
            video_id,
            session_id,
        },
    )
    .await
}

pub async fn start_download(
    request: &StartDownloadRequest,
) -> Result<Option<DownloadJob>, String> {
    #[derive(Serialize)]
    struct Args<'a> {
        request: &'a StartDownloadRequest,
    }
    invoke("start_download", &Args { request }).await
}

pub async fn list_downloads() -> Result<Vec<DownloadJob>, String> {
    invoke_no_args("list_downloads").await
}

pub async fn cancel_download(job_id: &str) -> Result<Vec<DownloadJob>, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        job_id: &'a str,
    }
    invoke("cancel_download", &Args { job_id }).await
}

pub async fn clear_finished_downloads() -> Result<Vec<DownloadJob>, String> {
    invoke_no_args("clear_finished_downloads").await
}

pub async fn open_downloaded_path(path: &str, reveal_folder: bool) -> Result<(), String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Args<'a> {
        path: &'a str,
        reveal_folder: bool,
    }
    invoke_unit(
        "open_downloaded_path",
        &Args {
            path,
            reveal_folder,
        },
    )
    .await
}

pub async fn get_system_memory_info() -> Option<SystemMemoryInfo> {
    invoke_no_args::<Option<SystemMemoryInfo>>("get_system_memory_info")
        .await
        .ok()
        .flatten()
}

pub async fn fetch_dvr_status(url: &str) -> Option<DvrStatus> {
    if url.is_empty() {
        return None;
    }
    let val = JsFuture::from(js_fetch_dvr_status(url)).await.ok()?;
    if val.is_null() || val.is_undefined() {
        return None;
    }
    serde_wasm_bindgen::from_value(val).ok()
}
