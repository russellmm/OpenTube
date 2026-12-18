//! Typed IPC contracts shared between the Tauri v2 desktop host and the UI.

use ot_domain::{AccountStatus, AppSettings, DownloadJob};
use serde::{Deserialize, Serialize};

/// Standardized error envelope returned across IPC boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcError {
    pub code: String,
    pub message: String,
}

impl IpcError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// Summary returned after importing FreeTube `.db` files, OPML, or OpenTube backups.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub subscriptions_imported: usize,
    pub playlists_imported: usize,
    pub playlist_videos_imported: usize,
    pub history_imported: usize,
    pub search_history_imported: usize,
    pub settings_imported: usize,
    pub warnings: Vec<String>,
}

/// Request to prepare playback for a video ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparePlaybackRequest {
    pub video_id: String,
    #[serde(default)]
    pub prefer_audio_only: bool,
}

/// Resolved playback session returned by the Rust backend to the player UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackSession {
    pub video_id: String,
    /// Authenticated localhost proxy URL serving the DASH/HLS/legacy manifest or stream.
    pub manifest_url: String,
    pub manifest_mime_type: String,
    pub proxy_token: String,
    pub uses_account: bool,
}

/// Request to open or update the isolated YouTube Player Fallback WebView.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareFallbackPlayerRequest {
    pub video_id: String,
    pub start_seconds: u32,
}

/// Server-to-UI push events emitted by the Tauri host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "camelCase")]
pub enum AppEvent {
    SettingsUpdated(Box<AppSettings>),
    AccountStatusChanged(AccountStatus),
    SystemThemeChanged { dark: bool },
    OpenDeepLink { url: String },
    NavigateTo { route: String },
    DownloadUpdated(Box<DownloadJob>),
    Toast { message: String, is_error: bool },
}
