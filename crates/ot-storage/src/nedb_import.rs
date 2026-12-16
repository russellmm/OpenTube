//! Clean-room importer for NeDB JSON-lines `.db` files (e.g. from an existing FreeTube data folder).
//!
//! NeDB stores records as newline-delimited JSON objects appended over time:
//! - Later records with the same `_id` supersede earlier ones.
//! - A record containing `"$$deleted": true` deletes the prior record with that `_id`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;
use uuid::Uuid;

use ot_domain::{
    clamp_playback_rate, clamp_ui_scale, AppSettings, DefaultViewingMode, HistoryEntry,
    LandingPage, PlaylistVideo, ScreenshotMode, SponsorAction, SponsorCategorySetting,
    Subscription, UserPlaylist, VideoFormatPreference, VideoViewType, WatchedProgressSavingMode,
};
use ot_ipc::ImportReport;

use crate::csv_json_import::{parse_subscriptions_csv, parse_subscriptions_json};
use crate::error::{Result, StorageError};
use crate::opml::parse_opml;
use crate::schema::now_millis;
use crate::store::{OpenTubeBackup, OpenTubeStore};

const MAIN_PROFILE_ID: &str = "allChannels";

/// Replays a NeDB JSON-lines text file into its active set of live documents.
pub fn parse_nedb_documents(input: &str) -> Vec<Value> {
    let mut docs_by_id: BTreeMap<String, Value> = BTreeMap::new();
    let mut anonymous_docs: Vec<Value> = Vec::new();

    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(obj) = value.as_object() else {
            continue;
        };

        // Skip internal NeDB index metadata lines (`$$indexCreated` / `$$indexRemoved`).
        if obj.contains_key("$$indexCreated") || obj.contains_key("$$indexRemoved") {
            continue;
        }

        let is_deleted = obj
            .get("$$deleted")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        if let Some(id) = obj.get("_id").and_then(Value::as_str) {
            if is_deleted {
                docs_by_id.remove(id);
            } else {
                docs_by_id.insert(id.to_string(), value);
            }
        } else if !is_deleted {
            anonymous_docs.push(value);
        }
    }

    let mut result: Vec<Value> = docs_by_id.into_values().collect();
    result.extend(anonymous_docs);
    result
}

impl OpenTubeStore {
    /// Imports a single `.db`, `.csv`, `.json`, or `.opml`/`.xml` file by inspecting its
    /// extension and content structure.
    pub fn import_file(&mut self, path: &Path) -> Result<ImportReport> {
        let text = std::fs::read_to_string(path)?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();

        let mut report = ImportReport::default();

        match ext.as_str() {
            "csv" => {
                let subs = parse_subscriptions_csv(&text);
                report.subscriptions_imported = subs.len();
                for sub in subs {
                    self.upsert_subscription(&sub)?;
                }
            }
            "opml" | "xml" => {
                let subs = parse_opml(&text);
                report.subscriptions_imported = subs.len();
                for sub in subs {
                    self.upsert_subscription(&sub)?;
                }
            }
            "json" => {
                if let Ok(backup) = serde_json::from_str::<OpenTubeBackup>(&text) {
                    report.subscriptions_imported = backup.subscriptions.len();
                    report.playlists_imported = backup.playlists.len();
                    report.playlist_videos_imported =
                        backup.playlists.iter().map(|p| p.videos.len()).sum();
                    report.history_imported = backup.history.len();
                    report.search_history_imported = backup.search_history.len();
                    report.settings_imported = 1;
                    self.import_backup(&backup)?;
                } else {
                    let subs = parse_subscriptions_json(&text);
                    if subs.is_empty() {
                        return Err(StorageError::InvalidData(
                            "JSON file did not contain recognized subscriptions or an OpenTube backup".into(),
                        ));
                    }
                    report.subscriptions_imported = subs.len();
                    for sub in subs {
                        self.upsert_subscription(&sub)?;
                    }
                }
            }
            "db" => {
                let docs = parse_nedb_documents(&text);
                if docs.is_empty() {
                    return Err(StorageError::InvalidData(
                        "No valid records found in .db file".into(),
                    ));
                }
                let has_profiles = docs.iter().any(|d| d.get("subscriptions").and_then(Value::as_array).is_some());
                let has_playlists = docs.iter().any(|d| d.get("playlistName").is_some());
                let has_history = docs.iter().any(|d| d.get("videoId").is_some() && d.get("timeWatched").is_some());
                let has_search = docs.iter().any(|d| d.get("_id").is_some() && d.get("lastUpdatedAt").is_some() && d.get("playlistName").is_none());
                let has_settings = docs.iter().any(|d| d.get("_id").is_some() && d.get("value").is_some());

                if has_profiles {
                    report.subscriptions_imported += self.import_freetube_profiles_db(&text)?;
                }
                if has_playlists {
                    let (p, v) = self.import_freetube_playlists_db(&text)?;
                    report.playlists_imported += p;
                    report.playlist_videos_imported += v;
                }
                if has_history {
                    report.history_imported += self.import_freetube_history_db(&text)?;
                }
                if has_search {
                    report.search_history_imported += self.import_freetube_search_history_db(&text)?;
                }
                if has_settings {
                    report.settings_imported += self.import_freetube_settings_db(&text)?;
                }
            }
            _ => {
                return Err(StorageError::InvalidData(format!(
                    "Unsupported file extension '.{ext}'. Expected .db, .csv, .json, or .opml"
                )));
            }
        }

        Ok(report)
    }

    /// Imports all recognized FreeTube `.db` files found inside `dir`.
    pub fn import_freetube_directory(&mut self, dir: &Path) -> Result<ImportReport> {
        let mut report = ImportReport::default();

        let profiles_path = dir.join("profiles.db");
        if profiles_path.exists() {
            let text = std::fs::read_to_string(&profiles_path)?;
            report.subscriptions_imported += self.import_freetube_profiles_db(&text)?;
        }

        let playlists_path = dir.join("playlists.db");
        if playlists_path.exists() {
            let text = std::fs::read_to_string(&playlists_path)?;
            let (playlists, videos) = self.import_freetube_playlists_db(&text)?;
            report.playlists_imported += playlists;
            report.playlist_videos_imported += videos;
        }

        let history_path = dir.join("history.db");
        if history_path.exists() {
            let text = std::fs::read_to_string(&history_path)?;
            report.history_imported += self.import_freetube_history_db(&text)?;
        }

        let search_path = dir.join("search-history.db");
        if search_path.exists() {
            let text = std::fs::read_to_string(&search_path)?;
            report.search_history_imported += self.import_freetube_search_history_db(&text)?;
        }

        let settings_path = dir.join("settings.db");
        if settings_path.exists() {
            let text = std::fs::read_to_string(&settings_path)?;
            report.settings_imported += self.import_freetube_settings_db(&text)?;
        }

        Ok(report)
    }

    /// Merges channels across all profiles in a FreeTube `profiles.db` file into OpenTube's
    /// unified subscriptions table. Non-default profile names are preserved as channel tags.
    pub fn import_freetube_profiles_db(&mut self, input: &str) -> Result<usize> {
        let docs = parse_nedb_documents(input);
        let mut merged: BTreeMap<String, (String, Option<String>, BTreeSet<String>)> =
            BTreeMap::new();

        for doc in docs {
            let profile_id = doc.get("_id").and_then(Value::as_str).unwrap_or_default();
            let profile_name = doc
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let Some(subs) = doc.get("subscriptions").and_then(Value::as_array) else {
                continue;
            };

            for item in subs {
                let Some(channel_id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if channel_id.trim().is_empty() {
                    continue;
                }
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(channel_id)
                    .to_string();
                let thumbnail = item
                    .get("thumbnail")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);

                let entry = merged
                    .entry(channel_id.to_string())
                    .or_insert_with(|| (name.clone(), thumbnail.clone(), BTreeSet::new()));

                if entry.0 == channel_id && name != channel_id {
                    entry.0 = name;
                }
                if entry.1.is_none() && thumbnail.is_some() {
                    entry.1 = thumbnail;
                }
                if profile_id != MAIN_PROFILE_ID {
                    if let Some(tag) = profile_name {
                        entry.2.insert(tag.to_string());
                    }
                }
            }
        }

        let now = now_millis();
        let count = merged.len();
        for (channel_id, (name, thumbnail_url, tags)) in merged {
            self.upsert_subscription(&Subscription {
                channel_id,
                name,
                thumbnail_url,
                tags: tags.into_iter().collect(),
                subscribed_at: now,
            })?;
        }

        Ok(count)
    }

    /// Imports user playlists and their videos from a FreeTube `playlists.db` file.
    pub fn import_freetube_playlists_db(&mut self, input: &str) -> Result<(usize, usize)> {
        let docs = parse_nedb_documents(input);
        let now = now_millis();
        let mut playlists_count = 0;
        let mut videos_count = 0;

        for doc in docs {
            let Some(id) = doc.get("_id").and_then(Value::as_str) else {
                continue;
            };
            let name = doc
                .get("playlistName")
                .and_then(Value::as_str)
                .unwrap_or("Imported Playlist")
                .to_string();
            let description = doc
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let protected = doc
                .get("protected")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let created_at = doc.get("createdAt").and_then(Value::as_i64).unwrap_or(now);
            let last_updated_at = doc
                .get("lastUpdatedAt")
                .and_then(Value::as_i64)
                .unwrap_or(created_at);

            let mut videos = Vec::new();
            if let Some(raw_videos) = doc.get("videos").and_then(Value::as_array) {
                for v in raw_videos {
                    let Some(video_id) = v.get("videoId").and_then(Value::as_str) else {
                        continue;
                    };
                    let playlist_item_id = v
                        .get("playlistItemId")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                        .unwrap_or_else(|| Uuid::new_v4().to_string());
                    videos.push(PlaylistVideo {
                        playlist_item_id,
                        video_id: video_id.to_string(),
                        title: v
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        author: v
                            .get("author")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        author_id: v
                            .get("authorId")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        length_seconds: v
                            .get("lengthSeconds")
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                        published: v.get("published").and_then(Value::as_i64),
                        time_added: v.get("timeAdded").and_then(Value::as_i64).unwrap_or(now),
                    });
                }
            }

            videos_count += videos.len();
            self.upsert_playlist(&UserPlaylist {
                id: id.to_string(),
                name,
                description,
                protected,
                created_at,
                last_updated_at,
                videos,
            })?;
            playlists_count += 1;
        }

        Ok((playlists_count, videos_count))
    }

    /// Imports watch history records from a FreeTube `history.db` file.
    pub fn import_freetube_history_db(&mut self, input: &str) -> Result<usize> {
        let docs = parse_nedb_documents(input);
        let now = now_millis();
        let mut count = 0;

        for doc in docs {
            let Some(video_id) = doc.get("videoId").and_then(Value::as_str) else {
                continue;
            };
            let entry = HistoryEntry {
                video_id: video_id.to_string(),
                title: doc
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                author: doc
                    .get("author")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                author_id: doc
                    .get("authorId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                length_seconds: doc
                    .get("lengthSeconds")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
                published: doc.get("published").and_then(Value::as_i64),
                watch_progress: doc
                    .get("watchProgress")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                time_watched: doc.get("timeWatched").and_then(Value::as_i64).unwrap_or(now),
                last_viewed_playlist_id: doc
                    .get("lastViewedPlaylistId")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                last_viewed_playlist_type: doc
                    .get("lastViewedPlaylistType")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                last_viewed_playlist_item_id: doc
                    .get("lastViewedPlaylistItemId")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
            };
            self.upsert_history(&entry)?;
            count += 1;
        }

        Ok(count)
    }

    /// Imports search queries from a FreeTube `search-history.db` file.
    pub fn import_freetube_search_history_db(&mut self, input: &str) -> Result<usize> {
        let docs = parse_nedb_documents(input);
        let now = now_millis();
        let mut count = 0;

        for doc in docs {
            let Some(query) = doc.get("_id").and_then(Value::as_str) else {
                continue;
            };
            if query.trim().is_empty() {
                continue;
            }
            let ts = doc
                .get("lastUpdatedAt")
                .and_then(Value::as_i64)
                .unwrap_or(now);
            self.upsert_search_history(query, ts)?;
            count += 1;
        }

        Ok(count)
    }

    /// Imports recognized settings from a FreeTube `settings.db` file, ignoring removed
    /// settings and clamping out-of-range values to OpenTube's supported bounds.
    pub fn import_freetube_settings_db(&mut self, input: &str) -> Result<usize> {
        let docs = parse_nedb_documents(input);
        let mut settings = self.load_settings()?;
        let mut applied = 0;

        for doc in docs {
            let Some(key) = doc.get("_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(val) = doc.get("value") else {
                continue;
            };

            if apply_freetube_setting(&mut settings, key, val) {
                applied += 1;
            }
        }

        self.save_settings(&settings.sanitize())?;
        Ok(applied)
    }
}

fn apply_freetube_setting(settings: &mut AppSettings, key: &str, val: &Value) -> bool {
    match key {
        // General
        "landingPage" => {
            if let Some(s) = val.as_str() {
                settings.landing_page = match s {
                    "history" => LandingPage::History,
                    "userPlaylists" | "playlists" => LandingPage::UserPlaylists,
                    "subscribedChannels" | "channels" => LandingPage::SubscribedChannels,
                    "settings" => LandingPage::Settings,
                    // Removed landing pages (trending, popular, etc.) fall back to subscriptions.
                    _ => LandingPage::Subscriptions,
                };
                return true;
            }
        }
        "listType" => {
            if let Some(s) = val.as_str() {
                settings.list_type = if s == "list" {
                    VideoViewType::List
                } else {
                    VideoViewType::Grid
                };
                return true;
            }
        }
        "thumbnailPreference" => {
            if let Some(s) = val.as_str() {
                settings.thumbnail_preference = s.to_string();
                return true;
            }
        }
        "blurThumbnails" => return set_bool(&mut settings.blur_thumbnails, val),
        "enableSearchSuggestions" => return set_bool(&mut settings.enable_search_suggestions, val),
        "hideToTrayOnMinimize" => return set_bool(&mut settings.hide_to_tray_on_minimize, val),
        "externalLinkHandling" => {
            if let Some(s) = val.as_str() {
                settings.external_link_handling = s.to_string();
                return true;
            }
        }
        "openDeepLinksInNewWindow" => {
            return set_bool(&mut settings.open_deep_links_in_new_window, val);
        }
        "checkForUpdates" => return set_bool(&mut settings.check_for_updates, val),
        "generalAutoLoadMorePaginatedItemsEnabled" => {
            return set_bool(&mut settings.general_auto_load_more_paginated_items, val);
        }

        // Theme
        "baseTheme" => {
            if let Some(s) = val.as_str() {
                settings.base_theme = s.to_string();
                return true;
            }
        }
        "mainColor" => {
            if let Some(s) = val.as_str() {
                settings.main_color = s.to_string();
                return true;
            }
        }
        "secColor" => {
            if let Some(s) = val.as_str() {
                settings.sec_color = s.to_string();
                return true;
            }
        }
        "uiScale" => {
            if let Some(n) = val.as_u64() {
                settings.ui_scale = clamp_ui_scale(n.min(u16::MAX as u64) as u16);
                return true;
            }
        }
        "expandSideBar" => return set_bool(&mut settings.expand_side_bar, val),
        "hideLabelsSideBar" => return set_bool(&mut settings.hide_labels_side_bar, val),

        // Player
        "autoplayVideos" => return set_bool(&mut settings.autoplay_videos, val),
        "defaultVolume" => {
            if let Some(v) = val.as_f64() {
                settings.default_volume = v.clamp(0.0, 1.0);
                return true;
            }
        }
        "defaultPlayback" => {
            if let Some(v) = val.as_f64() {
                settings.default_playback = clamp_playback_rate(v);
                return true;
            }
        }
        "defaultQuality" => {
            if let Some(s) = val.as_str() {
                settings.default_quality = s.to_string();
                return true;
            }
        }
        "defaultVideoFormat" => {
            if let Some(s) = val.as_str() {
                settings.default_video_format = match s {
                    "legacy" => VideoFormatPreference::Legacy,
                    "audio" => VideoFormatPreference::Audio,
                    _ => VideoFormatPreference::Dash,
                };
                return true;
            }
        }
        "defaultViewingMode" => {
            if let Some(s) = val.as_str() {
                settings.default_viewing_mode = match s {
                    "fullwindow" => DefaultViewingMode::Fullwindow,
                    "fullscreen" => DefaultViewingMode::Fullscreen,
                    // Removed modes (theatre, external_player) fall back to Default.
                    _ => DefaultViewingMode::Default,
                };
                return true;
            }
        }
        "defaultSkipInterval" => {
            if let Some(n) = val.as_u64() {
                settings.default_skip_interval = (n as u32).max(1);
                return true;
            }
        }
        "enableSubtitlesByDefault" => {
            return set_bool(&mut settings.enable_subtitles_by_default, val);
        }
        "defaultCaptionSettings" => {
            if let Some(s) = val.as_str() {
                settings.default_caption_settings = s.to_string();
                return true;
            }
        }
        "enableScreenshot" => return set_bool(&mut settings.enable_screenshot, val),
        "screenshotMode" => {
            if let Some(s) = val.as_str() {
                settings.screenshot_mode = match s {
                    "default_folder" => ScreenshotMode::DefaultFolder,
                    "clipboard" => ScreenshotMode::Clipboard,
                    _ => ScreenshotMode::PromptFolder,
                };
                return true;
            }
        }
        "screenshotFormat" => {
            if let Some(s) = val.as_str() {
                settings.screenshot_format = s.to_string();
                return true;
            }
        }
        "screenshotQuality" => {
            if let Some(n) = val.as_u64() {
                settings.screenshot_quality = n.clamp(1, 100) as u8;
                return true;
            }
        }
        "screenshotFolderPath" => {
            if let Some(s) = val.as_str() {
                settings.screenshot_folder_path = s.to_string();
                return true;
            }
        }
        "screenshotFilenamePattern" => {
            if let Some(s) = val.as_str() {
                settings.screenshot_filename_pattern = s.to_string();
                return true;
            }
        }

        // Distraction Free
        "hideVideoViews" => return set_bool(&mut settings.hide_video_views, val),
        "hideChannelSubscriptions" => {
            return set_bool(&mut settings.hide_channel_subscriptions, val);
        }
        "hideLiveStreams" => return set_bool(&mut settings.hide_live_streams, val),
        "hideUpcomingPremieres" => return set_bool(&mut settings.hide_upcoming_premieres, val),
        "hideVideoLikesAndDislikes" => {
            return set_bool(&mut settings.hide_video_likes_and_dislikes, val);
        }
        "hideVideoDescription" => return set_bool(&mut settings.hide_video_description, val),
        "channelsHidden" => return set_string_list(&mut settings.channels_hidden, val),
        "forbiddenTitles" => return set_string_list(&mut settings.forbidden_titles, val),
        "showAddedChannelsHidden" => {
            return set_bool(&mut settings.show_added_channels_hidden, val);
        }
        "showAddedForbiddenTitles" => {
            return set_bool(&mut settings.show_added_forbidden_titles, val);
        }

        // Subscriptions & Privacy
        "useRssFeeds" => return set_bool(&mut settings.use_rss_feeds, val),
        "fetchSubscriptionsAutomatically" => {
            return set_bool(&mut settings.fetch_subscriptions_automatically, val);
        }
        "onlyShowLatestFromChannel" => {
            return set_bool(&mut settings.only_show_latest_from_channel, val);
        }
        "onlyShowLatestFromChannelNumber" => {
            if let Some(n) = val.as_u64() {
                settings.only_show_latest_from_channel_number = (n as u32).max(1);
                return true;
            }
        }
        "unsubscriptionPopupStatus" => {
            return set_bool(&mut settings.unsubscription_popup_status, val);
        }
        "quickBookmarkTargetPlaylistId" => {
            if let Some(s) = val.as_str() {
                settings.quick_bookmark_target_playlist_id = s.to_string();
                return true;
            }
        }
        "rememberHistory" => return set_bool(&mut settings.remember_history, val),
        "rememberSearchHistory" => return set_bool(&mut settings.remember_search_history, val),
        "watchedProgressSavingMode" => {
            if let Some(s) = val.as_str() {
                settings.watched_progress_saving_mode = match s {
                    "semi-auto" => WatchedProgressSavingMode::SemiAuto,
                    "never" => WatchedProgressSavingMode::Never,
                    _ => WatchedProgressSavingMode::Auto,
                };
                return true;
            }
        }
        "saveVideoHistoryWithLastViewedPlaylist" => {
            return set_bool(
                &mut settings.save_video_history_with_last_viewed_playlist,
                val,
            );
        }

        // SponsorBlock
        "useSponsorBlock" => return set_bool(&mut settings.use_sponsor_block, val),
        "sponsorBlockUrl" => {
            if let Some(s) = val.as_str() {
                settings.sponsor_block_url = s.to_string();
                return true;
            }
        }
        "sponsorBlockShowSkippedToast" => {
            return set_bool(&mut settings.sponsor_block_show_skipped_toast, val);
        }
        "sponsorBlockExcludedChannels" => {
            return set_string_list(&mut settings.sponsor_block_excluded_channels, val);
        }
        "sponsorBlockShowExcludedChannels" => {
            return set_bool(&mut settings.sponsor_block_show_excluded_channels, val);
        }
        "sponsorBlockSponsor" => return set_sponsor_cat(&mut settings.sponsor_block_sponsor, val),
        "sponsorBlockSelfPromo" => {
            return set_sponsor_cat(&mut settings.sponsor_block_self_promo, val);
        }
        "sponsorBlockInteraction" => {
            return set_sponsor_cat(&mut settings.sponsor_block_interaction, val);
        }
        "sponsorBlockIntro" => return set_sponsor_cat(&mut settings.sponsor_block_intro, val),
        "sponsorBlockOutro" => return set_sponsor_cat(&mut settings.sponsor_block_outro, val),
        "sponsorBlockRecap" => return set_sponsor_cat(&mut settings.sponsor_block_recap, val),
        "sponsorBlockMusicOffTopic" => {
            return set_sponsor_cat(&mut settings.sponsor_block_music_off_topic, val);
        }
        "sponsorBlockFiller" => return set_sponsor_cat(&mut settings.sponsor_block_filler, val),

        // YouTube Player Fallback
        "useYoutubePlayerFallback" => {
            return set_bool(&mut settings.use_youtube_player_fallback, val);
        }

        // Unknown / removed FreeTube settings (Invidious, DeArrow, Comments, Shorts, etc.) are intentionally ignored.
        _ => {}
    }

    false
}

fn set_bool(target: &mut bool, val: &Value) -> bool {
    if let Some(b) = val.as_bool() {
        *target = b;
        true
    } else {
        false
    }
}

fn set_string_list(target: &mut Vec<String>, val: &Value) -> bool {
    if let Some(arr) = val.as_array() {
        *target = arr
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
        return true;
    }
    if let Some(s) = val.as_str() {
        if let Ok(parsed) = serde_json::from_str::<Vec<String>>(s) {
            *target = parsed;
            return true;
        }
    }
    false
}

fn set_sponsor_cat(target: &mut SponsorCategorySetting, val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    let mut updated = false;
    if let Some(color) = obj.get("color").and_then(Value::as_str) {
        target.color = color.to_string();
        updated = true;
    }
    if let Some(skip) = obj.get("skip").and_then(Value::as_str) {
        target.skip = match skip {
            "autoSkip" => SponsorAction::AutoSkip,
            "showInSeekBar" => SponsorAction::ShowInSeekBar,
            _ => SponsorAction::DoNothing,
        };
        updated = true;
    }
    updated
}
