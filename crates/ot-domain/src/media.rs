use serde::{Deserialize, Serialize};

/// Lightweight video summary used in feeds, search results, and channel tabs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoSummary {
    pub video_id: String,
    pub title: String,
    pub author: String,
    pub author_id: String,
    pub length_seconds: i64,
    #[serde(default)]
    pub view_count: Option<u64>,
    #[serde(default)]
    pub published: Option<i64>,
    #[serde(default)]
    pub published_text: Option<String>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default)]
    pub is_upcoming: bool,
}

/// Full video details returned for the Watch view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoDetails {
    pub video_id: String,
    pub title: String,
    pub description_text: String,
    pub author: String,
    pub author_id: String,
    #[serde(default)]
    pub author_thumbnail_url: Option<String>,
    #[serde(default)]
    pub subscriber_count_text: Option<String>,
    pub length_seconds: i64,
    #[serde(default)]
    pub view_count: Option<u64>,
    #[serde(default)]
    pub like_count: Option<u64>,
    #[serde(default)]
    pub published: Option<i64>,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default)]
    pub is_upcoming: bool,
    #[serde(default)]
    pub is_unlisted: bool,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub captions: Vec<CaptionTrack>,
    #[serde(default)]
    pub formats: Vec<StreamFormat>,
    #[serde(default)]
    pub storyboard: Option<StoryboardSpec>,
}

/// Parsed YouTube storyboard sprite-sheet specification for timeline hover previews.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryboardSpec {
    /// URL template containing `$M` for the 0-based sprite sheet index.
    pub sheet_url_template: String,
    pub frame_width: u32,
    pub frame_height: u32,
    pub frame_count: u32,
    pub cols: u32,
    pub rows: u32,
    /// Milliseconds between consecutive frames (0 means derive from `duration / frame_count`).
    pub interval_ms: u64,
}

/// A single playable audio/video stream format.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamFormat {
    pub itag: u32,
    pub url: String,
    pub mime_type: String,
    #[serde(default)]
    pub quality_label: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub bitrate: Option<u64>,
    #[serde(default)]
    pub has_video: bool,
    #[serde(default)]
    pub has_audio: bool,
    #[serde(default)]
    pub init_range: Option<(u64, u64)>,
    #[serde(default)]
    pub index_range: Option<(u64, u64)>,
    #[serde(default)]
    pub last_modified: Option<u64>,
    #[serde(default)]
    pub xtags: Option<String>,
    #[serde(default)]
    pub content_length: Option<u64>,
    /// Multi-language audio track identifier from YouTube (e.g. `"ja.4"`, `"en-US.10"`).
    #[serde(default)]
    pub audio_track_id: Option<String>,
    /// Human-readable audio track name from YouTube (e.g. `"Japanese original"`, `"English (US)"`).
    #[serde(default)]
    pub audio_track_name: Option<String>,
    /// Whether YouTube marked `audioTrack.audioIsDefault = true` for the current locale.
    #[serde(default)]
    pub audio_is_default: bool,
    /// Whether this audio stream is the video's original language track (`acont=original` / `.4`).
    #[serde(default)]
    pub audio_is_original: bool,
    /// Whether this audio stream is AI auto-dubbed (`isAutoDubbed=true` / `acont=dubbed-auto`).
    #[serde(default)]
    pub audio_is_auto_dubbed: bool,
}

impl StreamFormat {
    /// Extracts the BCP-47 language code for an audio format (e.g. `"ja.4"` -> `"ja"`, `"en-US.10"` -> `"en-US"`).
    pub fn audio_language_code(&self) -> Option<String> {
        let id = self.audio_track_id.as_deref()?.trim();
        if id.is_empty() {
            return None;
        }
        let code = id.split('.').next().unwrap_or(id).trim();
        if code.is_empty() {
            None
        } else {
            Some(code.to_string())
        }
    }

    /// Clean user-facing label for an audio language track (e.g. `"Japanese (Original)"`, `"English (US) (Auto-dubbed)"`).
    pub fn audio_display_label(&self) -> String {
        let base = self
            .audio_track_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| self.audio_language_code())
            .unwrap_or_else(|| "Original".to_string());

        let lower = base.to_ascii_lowercase();
        if self.audio_is_original {
            if let Some(stripped) = base
                .strip_suffix(" original")
                .or_else(|| base.strip_suffix(" Original"))
            {
                return format!("{} (Original)", stripped.trim());
            }
            if lower.contains("original") {
                return base;
            }
            return format!("{base} (Original)");
        }
        if self.audio_is_auto_dubbed && !lower.contains("dub") {
            return format!("{base} (Auto-dubbed)");
        }
        base
    }

    /// Priority rank for selecting the default audio track (lower is preferred):
    /// `0` = Original language, `1` = Non-auto-dubbed default, `2` = Other human dub/track, `3` = AI auto-dub.
    pub fn audio_track_priority(&self) -> u8 {
        if self.audio_is_original {
            0
        } else if !self.audio_is_auto_dubbed && self.audio_is_default {
            1
        } else if !self.audio_is_auto_dubbed {
            2
        } else {
            3
        }
    }

    /// Unique cache key distinguishing multi-language tracks that share the same `itag`.
    pub fn track_cache_key(&self) -> (u32, Option<String>) {
        (
            self.itag,
            self.xtags.as_deref().filter(|s| !s.is_empty()).map(ToString::to_string),
        )
    }
}

/// Subtitle / closed-caption track metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionTrack {
    pub language_code: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub is_auto_generated: bool,
}

/// Channel summary returned in search or channel lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelSummary {
    pub channel_id: String,
    pub name: String,
    #[serde(default)]
    pub handle: Option<String>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub subscriber_count_text: Option<String>,
    #[serde(default)]
    pub description_snippet: Option<String>,
}

/// Sort order for videos on a channel's Videos tab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChannelVideoSort {
    #[default]
    Newest,
    MostPopular,
    Oldest,
}

/// InnerTube chip continuation tokens for switching channel Videos tab sort order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelSortTokens {
    #[serde(default)]
    pub newest: Option<String>,
    #[serde(default)]
    pub most_popular: Option<String>,
    #[serde(default)]
    pub oldest: Option<String>,
}

impl ChannelSortTokens {
    pub fn token_for(&self, sort: ChannelVideoSort) -> Option<&str> {
        match sort {
            ChannelVideoSort::Newest => self.newest.as_deref(),
            ChannelVideoSort::MostPopular => self.most_popular.as_deref(),
            ChannelVideoSort::Oldest => self.oldest.as_deref(),
        }
    }

    pub fn merge_from(&mut self, other: ChannelSortTokens) {
        if other.newest.is_some() {
            self.newest = other.newest;
        }
        if other.most_popular.is_some() {
            self.most_popular = other.most_popular;
        }
        if other.oldest.is_some() {
            self.oldest = other.oldest;
        }
    }
}

/// Active tab on a channel page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChannelTab {
    Home,
    #[default]
    Videos,
    About,
}

/// A horizontal/grid shelf on a channel's Home tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelHomeShelf {
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub videos: Vec<VideoSummary>,
}

/// Channel Home tab content (featured video + shelves).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelHome {
    pub channel_id: String,
    #[serde(default)]
    pub featured_video: Option<VideoSummary>,
    #[serde(default)]
    pub shelves: Vec<ChannelHomeShelf>,
}

/// External link displayed on a channel's About tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelLink {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub display_url: Option<String>,
}

/// Detailed metadata displayed on a channel's About tab.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelAbout {
    pub channel_id: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub joined_date_text: Option<String>,
    #[serde(default)]
    pub subscriber_count_text: Option<String>,
    #[serde(default)]
    pub view_count_text: Option<String>,
    #[serde(default)]
    pub video_count_text: Option<String>,
    #[serde(default)]
    pub canonical_url: Option<String>,
    #[serde(default)]
    pub links: Vec<ChannelLink>,
}

/// Full channel metadata for the Channel view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelDetails {
    pub channel_id: String,
    pub name: String,
    #[serde(default)]
    pub handle: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub banner_url: Option<String>,
    #[serde(default)]
    pub subscriber_count_text: Option<String>,
    #[serde(default)]
    pub sort: ChannelVideoSort,
    #[serde(default)]
    pub sort_tokens: ChannelSortTokens,
    #[serde(default)]
    pub about_token: Option<String>,
    #[serde(default)]
    pub videos: Vec<VideoSummary>,
    #[serde(default)]
    pub continuation: Option<String>,
}

/// Sort order for YouTube search results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SearchSortBy {
    #[default]
    Relevance,
    UploadDate,
    ViewCount,
    Rating,
}

/// Upload date filter for YouTube search results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SearchUploadDate {
    #[default]
    Any,
    LastHour,
    Today,
    ThisWeek,
    ThisMonth,
    ThisYear,
}

/// Content type filter for YouTube search results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SearchResultType {
    #[default]
    All,
    Video,
    Channel,
    Playlist,
}

/// Video duration filter for YouTube search results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SearchDuration {
    #[default]
    Any,
    Short,
    Medium,
    Long,
}

/// Combined YouTube search filter options (server-side facets + granular client-side ranges).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchFilters {
    #[serde(default)]
    pub sort_by: SearchSortBy,
    #[serde(default)]
    pub upload_date: SearchUploadDate,
    #[serde(default)]
    pub result_type: SearchResultType,
    #[serde(default)]
    pub duration: SearchDuration,

    /// Custom date range lower bound (`YYYY-MM-DD`, mapped to YouTube `after:` operator).
    #[serde(default)]
    pub date_after: Option<String>,
    /// Custom date range upper bound (`YYYY-MM-DD`, mapped to YouTube `before:` operator).
    #[serde(default)]
    pub date_before: Option<String>,

    /// Desired number of matching results (triggers auto-pagination when > ~20 or when client filters are active).
    #[serde(default)]
    pub max_results: Option<u32>,

    /// Minimum video duration in seconds (client-side + automatic YouTube duration bucket).
    #[serde(default)]
    pub min_duration_secs: Option<u64>,
    /// Maximum video duration in seconds (client-side + automatic YouTube duration bucket).
    #[serde(default)]
    pub max_duration_secs: Option<u64>,

    /// Minimum view count (client-side filter on parsed `view_count`).
    #[serde(default)]
    pub min_views: Option<u64>,
    /// Maximum view count (client-side filter on parsed `view_count`).
    #[serde(default)]
    pub max_views: Option<u64>,

    /// Exclude short-form clips (`<= 60s`).
    #[serde(default)]
    pub exclude_shorts: bool,
    /// Server-side YouTube `HD` feature flag.
    #[serde(default)]
    pub hd_only: bool,
    /// Server-side YouTube `4K` feature flag.
    #[serde(default)]
    pub four_k_only: bool,
    /// Server-side YouTube `Live` feature flag.
    #[serde(default)]
    pub live_only: bool,
    /// Server-side YouTube `Subtitles/CC` feature flag.
    #[serde(default)]
    pub subtitles_only: bool,
    /// Server-side YouTube `Creative Commons` feature flag.
    #[serde(default)]
    pub creative_commons_only: bool,
}

impl SearchFilters {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn has_custom_date_range(&self) -> bool {
        self.date_after
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .date_before
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    pub fn has_client_side_filters(&self) -> bool {
        self.min_duration_secs.is_some()
            || self.max_duration_secs.is_some()
            || self.min_views.is_some()
            || self.max_views.is_some()
            || self.exclude_shorts
    }

    pub fn has_video_feature_flags(&self) -> bool {
        self.hd_only
            || self.four_k_only
            || self.live_only
            || self.subtitles_only
            || self.creative_commons_only
    }

    /// Effective result count target when multi-page fetching should run.
    pub fn effective_target_results(&self) -> Option<usize> {
        if let Some(n) = self.max_results.filter(|&v| v > 0) {
            return Some((n as usize).clamp(1, 250));
        }
        if self.has_client_side_filters() {
            return Some(25);
        }
        None
    }

    /// Number of non-default filter facets currently active (for UI badge counts).
    pub fn active_count(&self) -> usize {
        let mut n = 0;
        if self.sort_by != SearchSortBy::Relevance {
            n += 1;
        }
        if self.has_custom_date_range() || self.upload_date != SearchUploadDate::Any {
            n += 1;
        }
        if self.result_type != SearchResultType::All {
            n += 1;
        }
        if self.duration != SearchDuration::Any
            || self.min_duration_secs.is_some()
            || self.max_duration_secs.is_some()
        {
            n += 1;
        }
        if self.max_results.is_some_and(|v| v > 0) {
            n += 1;
        }
        if self.min_views.is_some() || self.max_views.is_some() {
            n += 1;
        }
        if self.exclude_shorts {
            n += 1;
        }
        if self.hd_only {
            n += 1;
        }
        if self.four_k_only {
            n += 1;
        }
        if self.live_only {
            n += 1;
        }
        if self.subtitles_only {
            n += 1;
        }
        if self.creative_commons_only {
            n += 1;
        }
        n
    }
}

/// Remote YouTube playlist summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistSummary {
    pub playlist_id: String,
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub author_id: Option<String>,
    #[serde(default)]
    pub video_count: Option<u32>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
}

/// A search result item (video, channel, or playlist).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SearchItem {
    Video(VideoSummary),
    Channel(ChannelSummary),
    Playlist(PlaylistSummary),
}

/// Paginated search results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResults {
    pub query: String,
    pub items: Vec<SearchItem>,
    #[serde(default)]
    pub continuation: Option<String>,
    /// Number of YouTube search pages fetched to produce this batch.
    #[serde(default)]
    pub pages_scanned: u32,
    /// Total raw items inspected across scanned pages before client-side filters.
    #[serde(default)]
    pub raw_scanned: u32,
}

/// SponsorBlock segment category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SponsorCategory {
    Sponsor,
    Selfpromo,
    Interaction,
    Intro,
    Outro,
    Preview,
    MusicOfftopic,
    Filler,
}

impl SponsorCategory {
    pub fn api_name(self) -> &'static str {
        match self {
            Self::Sponsor => "sponsor",
            Self::Selfpromo => "selfpromo",
            Self::Interaction => "interaction",
            Self::Intro => "intro",
            Self::Outro => "outro",
            Self::Preview => "preview",
            Self::MusicOfftopic => "music_offtopic",
            Self::Filler => "filler",
        }
    }
}

/// A SponsorBlock time range segment for a video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SponsorSegment {
    pub uuid: String,
    pub category: SponsorCategory,
    pub action_type: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
    #[serde(default)]
    pub video_duration: f64,
}
