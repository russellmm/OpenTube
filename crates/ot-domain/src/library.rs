use serde::{Deserialize, Serialize};

/// The built-in protected quick-bookmark playlist ID.
pub const FAVORITES_PLAYLIST_ID: &str = "favorites";

/// A subscribed channel in OpenTube's unified subscription list.
///
/// OpenTube simplifies FreeTube's multi-profile model into a single subscription
/// list with optional user tags (non-default FreeTube profile names become tags
/// on import).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subscription {
    pub channel_id: String,
    pub name: String,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Unix timestamp in milliseconds when subscribed.
    #[serde(default)]
    pub subscribed_at: i64,
}

/// A local user playlist stored in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPlaylist {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub protected: bool,
    pub created_at: i64,
    pub last_updated_at: i64,
    #[serde(default)]
    pub videos: Vec<PlaylistVideo>,
}

/// A single video entry inside a local user playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistVideo {
    pub playlist_item_id: String,
    pub video_id: String,
    pub title: String,
    pub author: String,
    pub author_id: String,
    pub length_seconds: i64,
    #[serde(default)]
    pub published: Option<i64>,
    pub time_added: i64,
}

/// A local watch history record with optional resume progress.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub video_id: String,
    pub title: String,
    pub author: String,
    pub author_id: String,
    pub length_seconds: i64,
    #[serde(default)]
    pub published: Option<i64>,
    /// Playback resume position in seconds.
    #[serde(default)]
    pub watch_progress: f64,
    /// Unix timestamp in milliseconds when last watched.
    pub time_watched: i64,
    #[serde(default)]
    pub last_viewed_playlist_id: Option<String>,
    #[serde(default)]
    pub last_viewed_playlist_type: Option<String>,
    #[serde(default)]
    pub last_viewed_playlist_item_id: Option<String>,
}

/// A local search history entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHistoryEntry {
    pub query: String,
    /// Unix timestamp in milliseconds.
    pub last_updated_at: i64,
}

/// Cached video list for a subscribed channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedChannelFeed {
    pub channel_id: String,
    pub videos: Vec<CachedVideoItem>,
    /// Unix timestamp in milliseconds when last refreshed.
    pub videos_timestamp: i64,
}

/// Compact video metadata stored in the local subscription feed cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedVideoItem {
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
    pub is_live: bool,
    #[serde(default)]
    pub is_upcoming: bool,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
}
