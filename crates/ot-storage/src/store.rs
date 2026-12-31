use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use ot_domain::{
    AppSettings, CachedChannelFeed, CachedVideoItem, HistoryEntry, PlaylistVideo,
    SearchHistoryEntry, Subscription, UserPlaylist,
};

use crate::error::{Result, StorageError};
use crate::schema::{self, now_millis};

const APP_SETTINGS_KEY: &str = "app_settings";

/// Portable full backup payload for OpenTube JSON export/import.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenTubeBackup {
    pub format_version: u32,
    pub settings: AppSettings,
    pub subscriptions: Vec<Subscription>,
    pub playlists: Vec<UserPlaylist>,
    pub history: Vec<HistoryEntry>,
    pub search_history: Vec<SearchHistoryEntry>,
}

/// Embedded SQLite datastore for all local OpenTube user data.
pub struct OpenTubeStore {
    conn: Connection,
}

impl OpenTubeStore {
    /// Opens (or creates) a SQLite database at `path` and runs schema migrations.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        schema::initialize(&conn)?;
        Ok(Self { conn })
    }

    /// Opens an in-memory SQLite database (useful for tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        schema::initialize(&conn)?;
        Ok(Self { conn })
    }

    // -------------------------------------------------------------------------
    // Settings
    // -------------------------------------------------------------------------

    pub fn load_settings(&self) -> Result<AppSettings> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = ?1",
                params![APP_SETTINGS_KEY],
                |row| row.get(0),
            )
            .optional()?;

        match json {
            Some(raw) => {
                let parsed: AppSettings = serde_json::from_str(&raw)?;
                Ok(parsed.sanitize())
            }
            None => Ok(AppSettings::default()),
        }
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let sanitized = settings.clone().sanitize();
        let json = serde_json::to_string(&sanitized)?;
        self.conn.execute(
            r#"
            INSERT INTO settings (key, value_json, updated_at)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(key) DO UPDATE SET
                value_json = excluded.value_json,
                updated_at = excluded.updated_at
            "#,
            params![APP_SETTINGS_KEY, json, now_millis()],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Subscriptions
    // -------------------------------------------------------------------------

    pub fn list_subscriptions(&self) -> Result<Vec<Subscription>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT channel_id, name, thumbnail_url, tags_json, subscribed_at
            FROM subscriptions
            ORDER BY name COLLATE NOCASE ASC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            let tags_json: String = row.get(3)?;
            let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
            Ok(Subscription {
                channel_id: row.get(0)?,
                name: row.get(1)?,
                thumbnail_url: row.get(2)?,
                tags,
                subscribed_at: row.get(4)?,
            })
        })?;

        let mut subs = Vec::new();
        for row in rows {
            subs.push(row?);
        }
        Ok(subs)
    }

    pub fn list_subscriptions_by_tag(&self, tag: &str) -> Result<Vec<Subscription>> {
        let needle = tag.to_lowercase();
        Ok(self
            .list_subscriptions()?
            .into_iter()
            .filter(|sub| sub.tags.iter().any(|t| t.to_lowercase() == needle))
            .collect())
    }

    pub fn upsert_subscription(&self, sub: &Subscription) -> Result<()> {
        let tags_json = serde_json::to_string(&sub.tags)?;
        self.conn.execute(
            r#"
            INSERT INTO subscriptions (channel_id, name, thumbnail_url, tags_json, subscribed_at)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(channel_id) DO UPDATE SET
                name = excluded.name,
                thumbnail_url = COALESCE(excluded.thumbnail_url, subscriptions.thumbnail_url),
                tags_json = excluded.tags_json,
                subscribed_at = CASE
                    WHEN subscriptions.subscribed_at > 0 THEN subscriptions.subscribed_at
                    ELSE excluded.subscribed_at
                END
            "#,
            params![
                sub.channel_id,
                sub.name,
                sub.thumbnail_url,
                tags_json,
                sub.subscribed_at
            ],
        )?;
        Ok(())
    }

    pub fn remove_subscription(&self, channel_id: &str) -> Result<bool> {
        let affected = self.conn.execute(
            "DELETE FROM subscriptions WHERE channel_id = ?1",
            params![channel_id],
        )?;
        let _ = self.conn.execute(
            "DELETE FROM subscription_cache WHERE channel_id = ?1",
            params![channel_id],
        );
        Ok(affected > 0)
    }

    pub fn update_subscription_tags(&self, channel_id: &str, tags: &[String]) -> Result<bool> {
        let mut cleaned: Vec<String> = Vec::new();
        for t in tags {
            let trimmed = t.trim();
            if !trimmed.is_empty() && !cleaned.iter().any(|x| x.eq_ignore_ascii_case(trimmed)) {
                cleaned.push(trimmed.to_string());
            }
        }
        let tags_json = serde_json::to_string(&cleaned)?;
        let affected = self.conn.execute(
            "UPDATE subscriptions SET tags_json = ?1 WHERE channel_id = ?2",
            params![tags_json, channel_id],
        )?;
        Ok(affected > 0)
    }

    pub fn update_subscription_thumbnail(
        &self,
        channel_id: &str,
        thumbnail_url: &str,
    ) -> Result<bool> {
        let trimmed = thumbnail_url.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let affected = self.conn.execute(
            "UPDATE subscriptions SET thumbnail_url = ?1 WHERE channel_id = ?2",
            params![trimmed, channel_id],
        )?;
        Ok(affected > 0)
    }

    // -------------------------------------------------------------------------
    // Playlists
    // -------------------------------------------------------------------------

    pub fn list_playlists(&self) -> Result<Vec<UserPlaylist>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, name, description, is_protected, created_at, last_updated_at
            FROM playlists
            ORDER BY is_protected DESC, last_updated_at DESC
            "#,
        )?;

        let mut playlists = Vec::new();
        let rows = stmt.query_map([], |row| {
            Ok(UserPlaylist {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                protected: row.get::<_, i64>(3)? != 0,
                created_at: row.get(4)?,
                last_updated_at: row.get(5)?,
                videos: Vec::new(),
            })
        })?;

        for row in rows {
            let mut playlist = row?;
            playlist.videos = self.list_playlist_videos(&playlist.id)?;
            playlists.push(playlist);
        }
        Ok(playlists)
    }

    pub fn get_playlist(&self, id: &str) -> Result<Option<UserPlaylist>> {
        let playlist = self
            .conn
            .query_row(
                r#"
                SELECT id, name, description, is_protected, created_at, last_updated_at
                FROM playlists
                WHERE id = ?1
                "#,
                params![id],
                |row| {
                    Ok(UserPlaylist {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        description: row.get(2)?,
                        protected: row.get::<_, i64>(3)? != 0,
                        created_at: row.get(4)?,
                        last_updated_at: row.get(5)?,
                        videos: Vec::new(),
                    })
                },
            )
            .optional()?;

        match playlist {
            Some(mut pl) => {
                pl.videos = self.list_playlist_videos(&pl.id)?;
                Ok(Some(pl))
            }
            None => Ok(None),
        }
    }

    fn list_playlist_videos(&self, playlist_id: &str) -> Result<Vec<PlaylistVideo>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT playlist_item_id, video_id, title, author, author_id, length_seconds, published, time_added
            FROM playlist_videos
            WHERE playlist_id = ?1
            ORDER BY position ASC
            "#,
        )?;

        let rows = stmt.query_map(params![playlist_id], |row| {
            Ok(PlaylistVideo {
                playlist_item_id: row.get(0)?,
                video_id: row.get(1)?,
                title: row.get(2)?,
                author: row.get(3)?,
                author_id: row.get(4)?,
                length_seconds: row.get(5)?,
                published: row.get(6)?,
                time_added: row.get(7)?,
            })
        })?;

        let mut videos = Vec::new();
        for row in rows {
            videos.push(row?);
        }
        Ok(videos)
    }

    pub fn upsert_playlist(&mut self, playlist: &UserPlaylist) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            r#"
            INSERT INTO playlists (id, name, description, is_protected, created_at, last_updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                description = excluded.description,
                is_protected = excluded.is_protected,
                last_updated_at = excluded.last_updated_at
            "#,
            params![
                playlist.id,
                playlist.name,
                playlist.description,
                if playlist.protected { 1 } else { 0 },
                playlist.created_at,
                playlist.last_updated_at
            ],
        )?;

        tx.execute(
            "DELETE FROM playlist_videos WHERE playlist_id = ?1",
            params![playlist.id],
        )?;

        for (idx, video) in playlist.videos.iter().enumerate() {
            tx.execute(
                r#"
                INSERT INTO playlist_videos (
                    playlist_item_id, playlist_id, video_id, title, author, author_id,
                    length_seconds, published, time_added, position
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                "#,
                params![
                    video.playlist_item_id,
                    playlist.id,
                    video.video_id,
                    video.title,
                    video.author,
                    video.author_id,
                    video.length_seconds,
                    video.published,
                    video.time_added,
                    idx as i64
                ],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    pub fn add_video_to_playlist(
        &mut self,
        playlist_id: &str,
        video: &PlaylistVideo,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let next_pos: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM playlist_videos WHERE playlist_id = ?1",
            params![playlist_id],
            |row| row.get(0),
        )?;

        tx.execute(
            r#"
            INSERT OR REPLACE INTO playlist_videos (
                playlist_item_id, playlist_id, video_id, title, author, author_id,
                length_seconds, published, time_added, position
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
            params![
                video.playlist_item_id,
                playlist_id,
                video.video_id,
                video.title,
                video.author,
                video.author_id,
                video.length_seconds,
                video.published,
                video.time_added,
                next_pos
            ],
        )?;

        tx.execute(
            "UPDATE playlists SET last_updated_at = ?1 WHERE id = ?2",
            params![now_millis(), playlist_id],
        )?;

        tx.commit()?;
        Ok(())
    }

    pub fn remove_video_from_playlist(
        &mut self,
        playlist_id: &str,
        playlist_item_id: &str,
    ) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let affected = tx.execute(
            "DELETE FROM playlist_videos WHERE playlist_id = ?1 AND playlist_item_id = ?2",
            params![playlist_id, playlist_item_id],
        )?;
        if affected > 0 {
            tx.execute(
                "UPDATE playlists SET last_updated_at = ?1 WHERE id = ?2",
                params![now_millis(), playlist_id],
            )?;
        }
        tx.commit()?;
        Ok(affected > 0)
    }

    pub fn rename_playlist(
        &self,
        playlist_id: &str,
        name: &str,
        description: &str,
    ) -> Result<bool> {
        let affected = self.conn.execute(
            "UPDATE playlists SET name = ?1, description = ?2, last_updated_at = ?3 WHERE id = ?4",
            params![name.trim(), description.trim(), now_millis(), playlist_id],
        )?;
        Ok(affected > 0)
    }

    pub fn delete_playlist(&self, playlist_id: &str) -> Result<bool> {
        let is_protected: Option<i64> = self
            .conn
            .query_row(
                "SELECT is_protected FROM playlists WHERE id = ?1",
                params![playlist_id],
                |row| row.get(0),
            )
            .optional()?;

        if is_protected == Some(1) {
            return Err(StorageError::ProtectedPlaylist(playlist_id.to_string()));
        }

        let affected = self
            .conn
            .execute("DELETE FROM playlists WHERE id = ?1", params![playlist_id])?;
        Ok(affected > 0)
    }

    // -------------------------------------------------------------------------
    // History
    // -------------------------------------------------------------------------

    pub fn list_history(&self) -> Result<Vec<HistoryEntry>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT video_id, title, author, author_id, length_seconds, published,
                   watch_progress, time_watched, last_viewed_playlist_id,
                   last_viewed_playlist_type, last_viewed_playlist_item_id
            FROM history
            ORDER BY time_watched DESC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            Ok(HistoryEntry {
                video_id: row.get(0)?,
                title: row.get(1)?,
                author: row.get(2)?,
                author_id: row.get(3)?,
                length_seconds: row.get(4)?,
                published: row.get(5)?,
                watch_progress: row.get(6)?,
                time_watched: row.get(7)?,
                last_viewed_playlist_id: row.get(8)?,
                last_viewed_playlist_type: row.get(9)?,
                last_viewed_playlist_item_id: row.get(10)?,
            })
        })?;

        let mut items = Vec::new();
        for row in rows {
            items.push(row?);
        }
        Ok(items)
    }

    pub fn upsert_history(&self, entry: &HistoryEntry) -> Result<()> {
        self.conn.execute(
            r#"
            INSERT INTO history (
                video_id, title, author, author_id, length_seconds, published,
                watch_progress, time_watched, last_viewed_playlist_id,
                last_viewed_playlist_type, last_viewed_playlist_item_id
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            ON CONFLICT(video_id) DO UPDATE SET
                title = excluded.title,
                author = excluded.author,
                author_id = excluded.author_id,
                length_seconds = excluded.length_seconds,
                published = excluded.published,
                watch_progress = excluded.watch_progress,
                time_watched = excluded.time_watched,
                last_viewed_playlist_id = excluded.last_viewed_playlist_id,
                last_viewed_playlist_type = excluded.last_viewed_playlist_type,
                last_viewed_playlist_item_id = excluded.last_viewed_playlist_item_id
            "#,
            params![
                entry.video_id,
                entry.title,
                entry.author,
                entry.author_id,
                entry.length_seconds,
                entry.published,
                entry.watch_progress,
                entry.time_watched,
                entry.last_viewed_playlist_id,
                entry.last_viewed_playlist_type,
                entry.last_viewed_playlist_item_id
            ],
        )?;
        Ok(())
    }

    pub fn update_watch_progress(&self, video_id: &str, watch_progress: f64) -> Result<bool> {
        let affected = self.conn.execute(
            "UPDATE history SET watch_progress = ?1 WHERE video_id = ?2",
            params![watch_progress.max(0.0), video_id],
        )?;
        Ok(affected > 0)
    }

    pub fn delete_history_entry(&self, video_id: &str) -> Result<bool> {
        let affected = self
            .conn
            .execute("DELETE FROM history WHERE video_id = ?1", params![video_id])?;
        Ok(affected > 0)
    }

    pub fn clear_history(&self) -> Result<()> {
        self.conn.execute("DELETE FROM history", [])?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Search History
    // -------------------------------------------------------------------------

    pub fn list_search_history(&self) -> Result<Vec<SearchHistoryEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT query, last_updated_at FROM search_history ORDER BY last_updated_at DESC",
        )?;

        let rows = stmt.query_map([], |row| {
            Ok(SearchHistoryEntry {
                query: row.get(0)?,
                last_updated_at: row.get(1)?,
            })
        })?;

        let mut items = Vec::new();
        for row in rows {
            items.push(row?);
        }
        Ok(items)
    }

    pub fn upsert_search_history(&self, query: &str, last_updated_at: i64) -> Result<()> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        self.conn.execute(
            r#"
            INSERT INTO search_history (query, last_updated_at)
            VALUES (?1, ?2)
            ON CONFLICT(query) DO UPDATE SET last_updated_at = excluded.last_updated_at
            "#,
            params![trimmed, last_updated_at],
        )?;
        Ok(())
    }

    pub fn delete_search_history(&self, query: &str) -> Result<bool> {
        let affected = self
            .conn
            .execute("DELETE FROM search_history WHERE query = ?1", params![query])?;
        Ok(affected > 0)
    }

    pub fn clear_search_history(&self) -> Result<()> {
        self.conn.execute("DELETE FROM search_history", [])?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Subscription Feed Cache
    // -------------------------------------------------------------------------

    pub fn list_cached_feeds(&self) -> Result<Vec<CachedChannelFeed>> {
        let mut stmt = self
            .conn
            .prepare("SELECT channel_id, videos_json, videos_timestamp FROM subscription_cache")?;

        let rows = stmt.query_map([], |row| {
            let videos_json: String = row.get(1)?;
            let videos: Vec<CachedVideoItem> =
                serde_json::from_str(&videos_json).unwrap_or_default();
            Ok(CachedChannelFeed {
                channel_id: row.get(0)?,
                videos,
                videos_timestamp: row.get(2)?,
            })
        })?;

        let mut feeds = Vec::new();
        for row in rows {
            feeds.push(row?);
        }
        Ok(feeds)
    }

    pub fn upsert_cached_feed(&self, feed: &CachedChannelFeed) -> Result<()> {
        let videos_json = serde_json::to_string(&feed.videos)?;
        self.conn.execute(
            r#"
            INSERT INTO subscription_cache (channel_id, videos_json, videos_timestamp)
            VALUES (?1, ?2, ?3)
            ON CONFLICT(channel_id) DO UPDATE SET
                videos_json = excluded.videos_json,
                videos_timestamp = excluded.videos_timestamp
            "#,
            params![feed.channel_id, videos_json, feed.videos_timestamp],
        )?;
        Ok(())
    }

    pub fn clear_subscription_cache(&self) -> Result<()> {
        self.conn.execute("DELETE FROM subscription_cache", [])?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Age-Restricted Video Cache
    // -------------------------------------------------------------------------

    pub fn list_age_restricted_videos(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT video_id FROM age_restricted_videos")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row?);
        }
        Ok(ids)
    }

    pub fn mark_video_age_restricted(&self, video_id: &str) -> Result<()> {
        if video_id.trim().is_empty() {
            return Ok(());
        }
        self.conn.execute(
            r#"
            INSERT INTO age_restricted_videos (video_id, detected_at)
            VALUES (?1, ?2)
            ON CONFLICT(video_id) DO UPDATE SET
                detected_at = excluded.detected_at
            "#,
            params![video_id, now_millis()],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Portable OpenTube Backup Export / Import
    // -------------------------------------------------------------------------

    pub fn export_backup(&self) -> Result<OpenTubeBackup> {
        Ok(OpenTubeBackup {
            format_version: 1,
            settings: self.load_settings()?.for_export(),
            subscriptions: self.list_subscriptions()?,
            playlists: self.list_playlists()?,
            history: self.list_history()?,
            search_history: self.list_search_history()?,
        })
    }

    pub fn import_backup(&mut self, backup: &OpenTubeBackup) -> Result<()> {
        self.save_settings(&backup.settings)?;
        for sub in &backup.subscriptions {
            self.upsert_subscription(sub)?;
        }
        for pl in &backup.playlists {
            self.upsert_playlist(pl)?;
        }
        for entry in &backup.history {
            self.upsert_history(entry)?;
        }
        for item in &backup.search_history {
            self.upsert_search_history(&item.query, item.last_updated_at)?;
        }
        Ok(())
    }
}
