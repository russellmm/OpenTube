use serde::{Deserialize, Serialize};

use crate::download::DownloadMode;
use crate::library::FAVORITES_PLAYLIST_ID;

pub const PLAYBACK_RATE_MIN: f64 = 0.25;
pub const PLAYBACK_RATE_MAX: f64 = 2.0;
pub const PLAYBACK_RATE_STEP: f64 = 0.25;

pub const UI_SCALE_MIN: u16 = 50;
pub const UI_SCALE_MAX: u16 = 300;
pub const UI_SCALE_STEP: u16 = 5;

/// Clamps a playback rate to `[0.25, 2.0]` and rounds to the nearest `0.25` increment.
pub fn clamp_playback_rate(rate: f64) -> f64 {
    if !rate.is_finite() {
        return 1.0;
    }
    let clamped = rate.clamp(PLAYBACK_RATE_MIN, PLAYBACK_RATE_MAX);
    (clamped / PLAYBACK_RATE_STEP).round() * PLAYBACK_RATE_STEP
}

/// Clamps UI scale to `[50, 300]` in steps of `5`.
pub fn clamp_ui_scale(scale: u16) -> u16 {
    let clamped = scale.clamp(UI_SCALE_MIN, UI_SCALE_MAX);
    ((clamped + UI_SCALE_STEP / 2) / UI_SCALE_STEP) * UI_SCALE_STEP
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LandingPage {
    #[default]
    Subscriptions,
    History,
    UserPlaylists,
    SubscribedChannels,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoViewType {
    #[default]
    Grid,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DefaultViewingMode {
    #[default]
    Default,
    Fullwindow,
    Fullscreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoFormatPreference {
    #[default]
    Dash,
    Legacy,
    Audio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DvrCacheMode {
    /// Store DVR look-ahead segments purely in RAM up to `dvr_cache_limit_mb` (or 50% of
    /// available free RAM when set to `0` / Auto) — zero disk writes, fastest scrubbing.
    #[default]
    Ram,
    /// Spill segments beyond a 96 MiB hot-RAM window into an ephemeral temporary `.dvr` file on
    /// disk up to `dvr_cache_limit_mb` (low RAM usage).
    Disk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WatchedProgressSavingMode {
    #[default]
    Auto,
    SemiAuto,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ScreenshotMode {
    #[default]
    PromptFolder,
    DefaultFolder,
    Clipboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SponsorAction {
    #[default]
    DoNothing,
    ShowInSeekBar,
    AutoSkip,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SponsorCategorySetting {
    pub color: String,
    pub skip: SponsorAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub maximized: bool,
}

/// Complete, strongly-typed application settings for OpenTube.
///
/// Reflects the confirmed scope:
/// - General settings kept in full (minus Invidious-only fields).
/// - Theme, Player, Distraction Free, Subscription, Privacy, SponsorBlock, and YouTube Account settings.
/// - Excludes Invidious, Profiles, Posts/Hashtags, and DeArrow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    // --- General (kept as-is, minus Invidious) ---
    pub landing_page: LandingPage,
    pub list_type: VideoViewType,
    pub thumbnail_preference: String,
    pub blur_thumbnails: bool,
    pub enable_search_suggestions: bool,
    pub hide_to_tray_on_minimize: bool,
    pub disable_hardware_acceleration: bool,
    pub external_link_handling: String,
    pub open_deep_links_in_new_window: bool,
    pub check_for_updates: bool,
    pub general_auto_load_more_paginated_items: bool,

    // --- Theme ---
    pub base_theme: String,
    pub main_color: String,
    pub sec_color: String,
    pub ui_scale: u16,
    pub expand_side_bar: bool,
    pub hide_labels_side_bar: bool,

    // --- Player ---
    pub autoplay_videos: bool,
    pub default_volume: f64,
    pub default_playback: f64,
    pub default_quality: String,
    pub default_video_format: VideoFormatPreference,
    pub default_viewing_mode: DefaultViewingMode,
    pub default_skip_interval: u32,
    pub dvr_cache_mode: DvrCacheMode,
    /// Maximum DVR buffer size in MiB (applies to RAM in `Ram` mode, or temp `.dvr` file in `Disk` mode).
    pub dvr_cache_limit_mb: u32,
    /// Proactive DVR look-ahead horizon in seconds (`0` disables background prefetching).
    pub dvr_readahead_seconds: u32,
    pub enable_subtitles_by_default: bool,
    pub default_caption_settings: String,
    pub enable_screenshot: bool,
    pub screenshot_mode: ScreenshotMode,
    pub screenshot_format: String,
    pub screenshot_quality: u8,
    pub screenshot_folder_path: String,
    pub screenshot_filename_pattern: String,

    // --- Distraction Free ---
    pub hide_video_views: bool,
    pub hide_channel_subscriptions: bool,
    pub hide_live_streams: bool,
    pub hide_upcoming_premieres: bool,
    pub hide_video_likes_and_dislikes: bool,
    pub hide_video_description: bool,
    pub channels_hidden: Vec<String>,
    pub forbidden_titles: Vec<String>,
    pub show_added_channels_hidden: bool,
    pub show_added_forbidden_titles: bool,

    // --- Subscriptions & Playlists ---
    pub use_rss_feeds: bool,
    pub fetch_subscriptions_automatically: bool,
    pub refresh_feed_on_startup: bool,
    pub only_show_latest_from_channel: bool,
    pub only_show_latest_from_channel_number: u32,
    pub unsubscription_popup_status: bool,
    pub quick_bookmark_target_playlist_id: String,
    pub user_playlist_sort_order: String,
    pub user_playlists_sort_by: String,
    pub user_history_sort_by: String,

    // --- Privacy ---
    pub remember_history: bool,
    pub remember_search_history: bool,
    pub watched_progress_saving_mode: WatchedProgressSavingMode,
    pub save_video_history_with_last_viewed_playlist: bool,

    // --- SponsorBlock (no DeArrow) ---
    pub use_sponsor_block: bool,
    pub sponsor_block_url: String,
    pub sponsor_block_show_skipped_toast: bool,
    pub sponsor_block_excluded_channels: Vec<String>,
    pub sponsor_block_show_excluded_channels: bool,
    pub sponsor_block_sponsor: SponsorCategorySetting,
    pub sponsor_block_self_promo: SponsorCategorySetting,
    pub sponsor_block_interaction: SponsorCategorySetting,
    pub sponsor_block_intro: SponsorCategorySetting,
    pub sponsor_block_outro: SponsorCategorySetting,
    pub sponsor_block_recap: SponsorCategorySetting,
    pub sponsor_block_music_off_topic: SponsorCategorySetting,
    pub sponsor_block_filler: SponsorCategorySetting,

    // --- Downloads ---
    pub download_mode: DownloadMode,
    pub download_folder_path: String,
    /// `0` = VBR Best (`-q:a 0`), otherwise CBR kbps (`128`, `192`, `256`, `320`).
    pub download_mp3_bitrate: u16,
    pub download_embed_metadata: bool,
    pub ffmpeg_path: String,

    // --- YouTube Account / Fallback ---
    pub use_youtube_player_fallback: bool,

    // --- Non-transferable OS/window state ---
    pub window_bounds: Option<WindowBounds>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            // General
            landing_page: LandingPage::Subscriptions,
            list_type: VideoViewType::Grid,
            thumbnail_preference: String::new(),
            blur_thumbnails: false,
            enable_search_suggestions: true,
            hide_to_tray_on_minimize: false,
            disable_hardware_acceleration: false,
            external_link_handling: String::new(),
            open_deep_links_in_new_window: false,
            check_for_updates: true,
            general_auto_load_more_paginated_items: false,

            // Theme
            base_theme: "system".to_string(),
            main_color: "Red".to_string(),
            sec_color: "Blue".to_string(),
            ui_scale: 100,
            expand_side_bar: false,
            hide_labels_side_bar: false,

            // Player
            autoplay_videos: true,
            default_volume: 1.0,
            default_playback: 1.0,
            default_quality: "720".to_string(),
            default_video_format: VideoFormatPreference::Dash,
            default_viewing_mode: DefaultViewingMode::Default,
            default_skip_interval: 5,
            dvr_cache_mode: DvrCacheMode::Ram,
            dvr_cache_limit_mb: 0,
            dvr_readahead_seconds: 180,
            enable_subtitles_by_default: false,
            default_caption_settings: "{}".to_string(),
            enable_screenshot: false,
            screenshot_mode: ScreenshotMode::PromptFolder,
            screenshot_format: "png".to_string(),
            screenshot_quality: 95,
            screenshot_folder_path: String::new(),
            screenshot_filename_pattern: "%Y%M%D-%H%N%S".to_string(),

            // Distraction Free
            hide_video_views: false,
            hide_channel_subscriptions: false,
            hide_live_streams: false,
            hide_upcoming_premieres: false,
            hide_video_likes_and_dislikes: false,
            hide_video_description: false,
            channels_hidden: Vec::new(),
            forbidden_titles: Vec::new(),
            show_added_channels_hidden: true,
            show_added_forbidden_titles: true,

            // Subscriptions & Playlists
            use_rss_feeds: false,
            fetch_subscriptions_automatically: true,
            refresh_feed_on_startup: false,
            only_show_latest_from_channel: false,
            only_show_latest_from_channel_number: 1,
            unsubscription_popup_status: false,
            quick_bookmark_target_playlist_id: FAVORITES_PLAYLIST_ID.to_string(),
            user_playlist_sort_order: "date_added_descending".to_string(),
            user_playlists_sort_by: "latest_played_first".to_string(),
            user_history_sort_by: "latest_played_first".to_string(),

            // Privacy
            remember_history: true,
            remember_search_history: true,
            watched_progress_saving_mode: WatchedProgressSavingMode::Auto,
            save_video_history_with_last_viewed_playlist: true,

            // SponsorBlock
            use_sponsor_block: false,
            sponsor_block_url: "https://sponsor.ajay.app".to_string(),
            sponsor_block_show_skipped_toast: true,
            sponsor_block_excluded_channels: Vec::new(),
            sponsor_block_show_excluded_channels: true,
            sponsor_block_sponsor: SponsorCategorySetting {
                color: "Green".to_string(),
                skip: SponsorAction::AutoSkip,
            },
            sponsor_block_self_promo: SponsorCategorySetting {
                color: "Yellow".to_string(),
                skip: SponsorAction::ShowInSeekBar,
            },
            sponsor_block_interaction: SponsorCategorySetting {
                color: "Pink".to_string(),
                skip: SponsorAction::ShowInSeekBar,
            },
            sponsor_block_intro: SponsorCategorySetting {
                color: "Cyan".to_string(),
                skip: SponsorAction::DoNothing,
            },
            sponsor_block_outro: SponsorCategorySetting {
                color: "Blue".to_string(),
                skip: SponsorAction::DoNothing,
            },
            sponsor_block_recap: SponsorCategorySetting {
                color: "Indigo".to_string(),
                skip: SponsorAction::DoNothing,
            },
            sponsor_block_music_off_topic: SponsorCategorySetting {
                color: "Orange".to_string(),
                skip: SponsorAction::DoNothing,
            },
            sponsor_block_filler: SponsorCategorySetting {
                color: "Purple".to_string(),
                skip: SponsorAction::DoNothing,
            },

            // Downloads
            download_mode: DownloadMode::DefaultFolder,
            download_folder_path: String::new(),
            download_mp3_bitrate: 192,
            download_embed_metadata: true,
            ffmpeg_path: String::new(),

            // YouTube Account
            use_youtube_player_fallback: false,

            // Window state
            window_bounds: None,
        }
    }
}

impl AppSettings {
    /// Returns a sanitized copy with values clamped to supported ranges.
    pub fn sanitize(mut self) -> Self {
        self.default_playback = clamp_playback_rate(self.default_playback);
        self.default_volume = self.default_volume.clamp(0.0, 1.0);
        self.ui_scale = clamp_ui_scale(self.ui_scale);
        self.screenshot_quality = self.screenshot_quality.clamp(1, 100);
        if self.default_skip_interval == 0 {
            self.default_skip_interval = 5;
        }
        // `0` = Auto (50% of available free RAM in RAM mode / 16 GB in Disk mode).
        if self.dvr_cache_limit_mb != 0 {
            self.dvr_cache_limit_mb = self.dvr_cache_limit_mb.clamp(512, 65_536);
        }
        self.dvr_readahead_seconds = self.dvr_readahead_seconds.min(86_400);
        if self.only_show_latest_from_channel_number == 0 {
            self.only_show_latest_from_channel_number = 1;
        }
        self
    }

    /// Strips OS-specific or machine-local fields before exporting settings to a file.
    pub fn for_export(&self) -> Self {
        let mut exported = self.clone();
        exported.screenshot_folder_path.clear();
        exported.download_folder_path.clear();
        exported.ffmpeg_path.clear();
        exported.window_bounds = None;
        exported
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_and_rounds_playback_rate() {
        assert_eq!(clamp_playback_rate(0.1), 0.25);
        assert_eq!(clamp_playback_rate(3.5), 2.0);
        assert_eq!(clamp_playback_rate(1.13), 1.25);
        assert_eq!(clamp_playback_rate(1.12), 1.0);
        assert_eq!(clamp_playback_rate(f64::NAN), 1.0);
    }

    #[test]
    fn clamps_ui_scale_to_step_of_five() {
        assert_eq!(clamp_ui_scale(10), 50);
        assert_eq!(clamp_ui_scale(400), 300);
        assert_eq!(clamp_ui_scale(103), 105);
        assert_eq!(clamp_ui_scale(102), 100);
    }
}
