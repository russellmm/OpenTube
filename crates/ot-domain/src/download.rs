use serde::{Deserialize, Serialize};

/// Whether downloads automatically save to the configured folder or prompt every time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DownloadMode {
    #[default]
    DefaultFolder,
    PromptFolder,
}

/// Availability and discovery status of the `ffmpeg` binary used for lossless muxing and MP3 encoding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FfmpegStatus {
    pub available: bool,
    #[serde(default)]
    pub path: Option<String>,
    /// One of `"custom"`, `"app"`, `"system"`, or `"missing"`.
    pub source: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub installing: bool,
    #[serde(default)]
    pub install_progress: Option<String>,
}

/// A selectable resolution option for video download (paired with its matching best audio track
/// and a stream-copy-compatible container so video is never re-encoded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadVideoOption {
    pub video_itag: u32,
    pub audio_itag: u32,
    pub label: String,
    pub height: u32,
    #[serde(default)]
    pub fps: Option<u32>,
    pub video_codec: String,
    pub audio_codec: String,
    /// `"mp4"` or `"mkv"` (chosen so FFmpeg muxes with `-c copy`, zero re-encoding).
    pub container: String,
    #[serde(default)]
    pub estimated_bytes: Option<u64>,
}

/// Best audio source track used for MP3 conversion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadAudioOption {
    pub audio_itag: u32,
    pub audio_codec: String,
    pub bitrate_kbps: u32,
    #[serde(default)]
    pub estimated_bytes: Option<u64>,
}

/// Downloadable format list and FFmpeg availability returned for a video.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadOptionsResponse {
    pub video_id: String,
    pub title: String,
    pub author: String,
    pub length_seconds: i64,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    pub session_id: String,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default)]
    pub is_upcoming: bool,
    #[serde(default)]
    pub video_options: Vec<DownloadVideoOption>,
    #[serde(default)]
    pub best_audio: Option<DownloadAudioOption>,
    pub ffmpeg: FfmpegStatus,
}

/// Selected output mode for a download job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DownloadTarget {
    Video {
        video_itag: u32,
        audio_itag: u32,
        container: String,
        label: String,
    },
    AudioMp3 {
        audio_itag: u32,
        /// `0` means VBR best quality (`-q:a 0`), otherwise CBR bitrate in kbps (e.g. 128, 192, 256, 320).
        bitrate_kbps: u16,
        embed_metadata: bool,
    },
}

/// Optional time window (in whole seconds) for downloading only a clipped portion of a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipRange {
    pub start_seconds: u64,
    pub end_seconds: u64,
    /// When `false` (default), clips losslessly (`-c copy`) snapped to the nearest keyframe.
    /// When `true`, re-encodes the clip so it starts and ends at the exact Mark In / Mark Out points.
    #[serde(default)]
    pub exact_cut: bool,
}

impl ClipRange {
    pub fn duration_seconds(self) -> u64 {
        self.end_seconds.saturating_sub(self.start_seconds)
    }
}

/// Request sent from the UI to enqueue a new download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartDownloadRequest {
    pub video_id: String,
    #[serde(default)]
    pub session_id: Option<String>,
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    pub target: DownloadTarget,
    #[serde(default)]
    pub clip: Option<ClipRange>,
    #[serde(default)]
    pub prompt_location: bool,
}

/// Lifecycle state of an in-session download job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus {
    Queued,
    Preparing,
    Downloading,
    Muxing,
    Reencoding,
    ConvertingMp3,
    Completed,
    Failed,
    Cancelled,
}

impl DownloadStatus {
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Preparing
                | Self::Downloading
                | Self::Muxing
                | Self::Reencoding
                | Self::ConvertingMp3
        )
    }
}

/// Snapshot of a single in-session download job for UI display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadJob {
    pub id: String,
    pub video_id: String,
    pub title: String,
    pub author: String,
    pub format_label: String,
    pub status: DownloadStatus,
    pub phase_text: String,
    pub bytes_downloaded: u64,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    pub percent: f32,
    pub speed_bps: u64,
    #[serde(default)]
    pub output_path: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    pub created_at_ms: i64,
}
