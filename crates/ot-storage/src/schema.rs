use rusqlite::Connection;

use crate::error::Result;
use ot_domain::FAVORITES_PLAYLIST_ID;

const CURRENT_SCHEMA_VERSION: i64 = 3;

/// Initializes pragmas, runs pending schema migrations, and seeds default records.
pub fn initialize(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        PRAGMA journal_mode = WAL;
        PRAGMA foreign_keys = ON;
        PRAGMA synchronous = NORMAL;

        CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );
        "#,
    )?;

    let current: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )?;

    if current < 1 {
        apply_v1(conn)?;
    }
    if current < 2 {
        // v2: Clear legacy subscription_cache entries that may contain mixed YouTube Shorts
        // so feeds re-populate cleanly from UULF long-form RSS feeds.
        conn.execute("DELETE FROM subscription_cache", [])?;
        conn.execute(
            "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (2, ?1)",
            rusqlite::params![now_millis()],
        )?;
    }
    if current < 3 {
        // v3: Remember age-restricted video IDs once encountered so video cards can show
        // an 18+ Age-Restricted badge with zero extra YouTube API traffic on feed load.
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS age_restricted_videos (
                video_id TEXT PRIMARY KEY,
                detected_at INTEGER NOT NULL
            );
            "#,
        )?;
        conn.execute(
            "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            rusqlite::params![CURRENT_SCHEMA_VERSION, now_millis()],
        )?;
    }

    Ok(())
}

fn apply_v1(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value_json TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS subscriptions (
            channel_id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            thumbnail_url TEXT,
            tags_json TEXT NOT NULL DEFAULT '[]',
            subscribed_at INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_subscriptions_name ON subscriptions(name COLLATE NOCASE);

        CREATE TABLE IF NOT EXISTS playlists (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            is_protected INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL,
            last_updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS playlist_videos (
            playlist_item_id TEXT PRIMARY KEY,
            playlist_id TEXT NOT NULL,
            video_id TEXT NOT NULL,
            title TEXT NOT NULL,
            author TEXT NOT NULL,
            author_id TEXT NOT NULL,
            length_seconds INTEGER NOT NULL DEFAULT 0,
            published INTEGER,
            time_added INTEGER NOT NULL,
            position INTEGER NOT NULL,
            FOREIGN KEY (playlist_id) REFERENCES playlists(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_playlist_videos_playlist_pos
            ON playlist_videos(playlist_id, position);
        CREATE INDEX IF NOT EXISTS idx_playlist_videos_video_id
            ON playlist_videos(video_id);

        CREATE TABLE IF NOT EXISTS history (
            video_id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            author TEXT NOT NULL,
            author_id TEXT NOT NULL,
            length_seconds INTEGER NOT NULL DEFAULT 0,
            published INTEGER,
            watch_progress REAL NOT NULL DEFAULT 0,
            time_watched INTEGER NOT NULL,
            last_viewed_playlist_id TEXT,
            last_viewed_playlist_type TEXT,
            last_viewed_playlist_item_id TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_history_time_watched
            ON history(time_watched DESC);

        CREATE TABLE IF NOT EXISTS search_history (
            query TEXT PRIMARY KEY,
            last_updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_search_history_updated
            ON search_history(last_updated_at DESC);

        CREATE TABLE IF NOT EXISTS subscription_cache (
            channel_id TEXT PRIMARY KEY,
            videos_json TEXT NOT NULL,
            videos_timestamp INTEGER NOT NULL
        );
        "#,
    )?;

    let now = now_millis();

    // Seed the default protected Favorites playlist for quick bookmarking.
    conn.execute(
        r#"
        INSERT OR IGNORE INTO playlists (id, name, description, is_protected, created_at, last_updated_at)
        VALUES (?1, 'Favorites', '', 1, ?2, ?2)
        "#,
        rusqlite::params![FAVORITES_PLAYLIST_ID, now],
    )?;

    conn.execute(
        "INSERT OR REPLACE INTO schema_migrations (version, applied_at) VALUES (1, ?1)",
        rusqlite::params![now],
    )?;

    Ok(())
}

pub(crate) fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
