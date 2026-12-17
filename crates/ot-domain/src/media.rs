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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Combined YouTube search filter options.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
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
}

impl SearchFilters {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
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
