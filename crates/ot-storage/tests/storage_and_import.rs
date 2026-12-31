use ot_domain::{
    CachedChannelFeed, CachedVideoItem, DefaultViewingMode, HistoryEntry, LandingPage,
    PlaylistVideo, SponsorAction, Subscription, UserPlaylist, FAVORITES_PLAYLIST_ID,
};
use ot_storage::nedb_import::parse_nedb_documents;
use ot_storage::opml::{export_opml, parse_opml};
use ot_storage::{OpenTubeStore, StorageError};

#[test]
fn initializes_default_protected_favorites_playlist() {
    let store = OpenTubeStore::open_in_memory().expect("open in-memory db");
    let fav = store
        .get_playlist(FAVORITES_PLAYLIST_ID)
        .expect("query favorites")
        .expect("favorites seeded");
    assert!(fav.protected);
    assert_eq!(fav.name, "Favorites");

    let err = store
        .delete_playlist(FAVORITES_PLAYLIST_ID)
        .expect_err("protected playlist must not be deletable");
    assert!(matches!(err, StorageError::ProtectedPlaylist(_)));
}

#[test]
fn crud_round_trip_across_all_tables() {
    let mut store = OpenTubeStore::open_in_memory().expect("open db");

    // Settings
    let mut settings = store.load_settings().expect("default settings");
    settings.default_playback = 4.5; // should clamp to 2.0 on save
    settings.ui_scale = 123; // should round to 125
    settings.check_for_updates = false;
    store.save_settings(&settings).expect("save settings");

    let loaded = store.load_settings().expect("reload settings");
    assert_eq!(loaded.default_playback, 2.0);
    assert_eq!(loaded.ui_scale, 125);
    assert!(!loaded.check_for_updates);

    // Subscriptions + tag filtering
    store
        .upsert_subscription(&Subscription {
            channel_id: "UC111".into(),
            name: "Rust Channel".into(),
            thumbnail_url: Some("https://example.com/1.jpg".into()),
            tags: vec!["Tech".into(), "Rust".into()],
            subscribed_at: 1000,
        })
        .expect("upsert sub");
    store
        .upsert_subscription(&Subscription {
            channel_id: "UC222".into(),
            name: "Cooking Channel".into(),
            thumbnail_url: None,
            tags: vec!["Food".into()],
            subscribed_at: 2000,
        })
        .expect("upsert sub 2");

    assert_eq!(store.list_subscriptions().unwrap().len(), 2);
    let tech = store.list_subscriptions_by_tag("tech").unwrap();
    assert_eq!(tech.len(), 1);
    assert_eq!(tech[0].channel_id, "UC111");

    // Playlists
    store
        .upsert_playlist(&UserPlaylist {
            id: "pl-1".into(),
            name: "Watch Later".into(),
            description: "Queued videos".into(),
            protected: false,
            created_at: 10,
            last_updated_at: 10,
            videos: vec![],
        })
        .expect("create playlist");

    store
        .add_video_to_playlist(
            "pl-1",
            &PlaylistVideo {
                playlist_item_id: "item-1".into(),
                video_id: "dQw4w9WgXcQ".into(),
                title: "Sample Video".into(),
                author: "Rust Channel".into(),
                author_id: "UC111".into(),
                length_seconds: 212,
                published: Some(1_700_000_000),
                time_added: 500,
            },
        )
        .expect("add video");

    let pl = store.get_playlist("pl-1").unwrap().unwrap();
    assert_eq!(pl.videos.len(), 1);
    assert_eq!(pl.videos[0].video_id, "dQw4w9WgXcQ");

    assert!(store.remove_video_from_playlist("pl-1", "item-1").unwrap());
    assert!(store.get_playlist("pl-1").unwrap().unwrap().videos.is_empty());

    // History + progress update
    store
        .upsert_history(&HistoryEntry {
            video_id: "vid-1".into(),
            title: "Hello Rust".into(),
            author: "Rust Channel".into(),
            author_id: "UC111".into(),
            length_seconds: 600,
            published: None,
            watch_progress: 42.5,
            time_watched: 9000,
            last_viewed_playlist_id: None,
            last_viewed_playlist_type: None,
            last_viewed_playlist_item_id: None,
        })
        .expect("upsert history");

    assert!(store.update_watch_progress("vid-1", 120.0).unwrap());
    let history = store.list_history().unwrap();

    // Age-restricted video cache
    assert!(store.list_age_restricted_videos().unwrap().is_empty());
    store.mark_video_age_restricted("UbdUdPY2JBM").unwrap();
    store.mark_video_age_restricted("UbdUdPY2JBM").unwrap(); // idempotent upsert
    let restricted = store.list_age_restricted_videos().unwrap();
    assert_eq!(restricted, vec!["UbdUdPY2JBM".to_string()]);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].watch_progress, 120.0);

    // Search history
    store.upsert_search_history("rust tauri", 100).unwrap();
    store.upsert_search_history("rust sqlite", 200).unwrap();
    let searches = store.list_search_history().unwrap();
    assert_eq!(searches[0].query, "rust sqlite");
    assert_eq!(searches[1].query, "rust tauri");

    // Subscription cache
    store
        .upsert_cached_feed(&CachedChannelFeed {
            channel_id: "UC111".into(),
            videos: vec![CachedVideoItem {
                video_id: "vid-9".into(),
                title: "Cached Clip".into(),
                author: "Rust Channel".into(),
                author_id: "UC111".into(),
                length_seconds: 95,
                view_count: Some(1234),
                published: Some(1_700_000_000),
                published_text: None,
                is_live: false,
                is_upcoming: false,
                thumbnail_url: None,
            }],
            videos_timestamp: 5555,
        })
        .unwrap();
    let feeds = store.list_cached_feeds().unwrap();
    assert_eq!(feeds.len(), 1);
    assert_eq!(feeds[0].videos[0].video_id, "vid-9");
}

#[test]
fn nedb_replay_handles_overwrites_and_deletions() {
    let raw = r#"
{"_id":"a","value":1}
{"_id":"b","value":2}
{"_id":"a","value":10}
{"_id":"b","$$deleted":true}
{"$$indexCreated":{"fieldName":"videoId"}}
not valid json should be skipped
"#;
    let docs = parse_nedb_documents(raw);
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0]["_id"], "a");
    assert_eq!(docs[0]["value"], 10);
}

#[test]
fn imports_freetube_directory_seamlessly() {
    let dir = tempfile::tempdir().expect("tempdir");

    std::fs::write(
        dir.path().join("profiles.db"),
        r#"
{"_id":"allChannels","name":"All Channels","subscriptions":[{"id":"UC_A","name":"Alpha","thumbnail":"https://img/a.jpg"},{"id":"UC_B","name":"Beta"}]}
{"_id":"prof-tech","name":"Tech","subscriptions":[{"id":"UC_A","name":"Alpha"}]}
{"_id":"prof-music","name":"Music","subscriptions":[{"id":"UC_B","name":"Beta"}]}
"#,
    )
    .unwrap();

    std::fs::write(
        dir.path().join("playlists.db"),
        r#"
{"_id":"favorites","playlistName":"Favorites","protected":true,"createdAt":1,"lastUpdatedAt":2,"videos":[{"playlistItemId":"pi-1","videoId":"v1","title":"Fav 1","author":"Alpha","authorId":"UC_A","lengthSeconds":180,"timeAdded":2}]}
"#,
    )
    .unwrap();

    std::fs::write(
        dir.path().join("history.db"),
        r#"
{"_id":"h1","videoId":"v1","title":"Fav 1","author":"Alpha","authorId":"UC_A","lengthSeconds":180,"watchProgress":75.5,"timeWatched":5000}
"#,
    )
    .unwrap();

    std::fs::write(
        dir.path().join("search-history.db"),
        r#"
{"_id":"rust audio","lastUpdatedAt":7000}
"#,
    )
    .unwrap();

    std::fs::write(
        dir.path().join("settings.db"),
        r#"
{"_id":"defaultPlayback","value":3.0}
{"_id":"landingPage","value":"trending"}
{"_id":"defaultViewingMode","value":"theatre"}
{"_id":"useYoutubePlayerFallback","value":true}
{"_id":"sponsorBlockIntro","value":{"color":"Cyan","skip":"autoSkip"}}
{"_id":"backendPreference","value":"invidious"}
{"_id":"useDeArrowTitles","value":true}
"#,
    )
    .unwrap();

    let mut store = OpenTubeStore::open_in_memory().expect("open db");
    let report = store
        .import_freetube_directory(dir.path())
        .expect("import directory");

    assert_eq!(report.subscriptions_imported, 2);
    assert_eq!(report.playlists_imported, 1);
    assert_eq!(report.playlist_videos_imported, 1);
    assert_eq!(report.history_imported, 1);
    assert_eq!(report.search_history_imported, 1);
    assert_eq!(report.settings_imported, 5); // 2 removed settings cleanly ignored

    let subs = store.list_subscriptions().unwrap();
    let alpha = subs.iter().find(|s| s.channel_id == "UC_A").unwrap();
    assert_eq!(alpha.tags, vec!["Tech".to_string()]);
    assert_eq!(alpha.thumbnail_url.as_deref(), Some("https://img/a.jpg"));

    let settings = store.load_settings().unwrap();
    assert_eq!(settings.default_playback, 2.0);
    assert_eq!(settings.landing_page, LandingPage::Subscriptions);
    assert_eq!(settings.default_viewing_mode, DefaultViewingMode::Default);
    assert!(settings.use_youtube_player_fallback);
    assert_eq!(settings.sponsor_block_intro.skip, SponsorAction::AutoSkip);
}

#[test]
fn opml_export_and_import_round_trip() {
    let subs = vec![
        Subscription {
            channel_id: "UC12345".into(),
            name: "Science & Engineering".into(),
            thumbnail_url: None,
            tags: vec![],
            subscribed_at: 1,
        },
        Subscription {
            channel_id: "UC67890".into(),
            name: "Rust <Daily>".into(),
            thumbnail_url: None,
            tags: vec![],
            subscribed_at: 2,
        },
    ];

    let xml = export_opml(&subs);
    let parsed = parse_opml(&xml);

    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].channel_id, "UC12345");
    assert_eq!(parsed[0].name, "Science & Engineering");
    assert_eq!(parsed[1].channel_id, "UC67890");
    assert_eq!(parsed[1].name, "Rust <Daily>");
}

#[test]
fn imports_csv_json_and_standalone_freetube_db_files() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 1. Standalone FreeTube subscriptions export (.db with anonymous profile rows lacking `_id`)
    let db_path = dir.path().join("freetube-subscriptions-2026-12-16.db");
    std::fs::write(
        &db_path,
        r#"{"_id":"allChannels","name":"Profile.All Channels","subscriptions":[{"id":"UC_1","name":"Alpha","thumbnail":"https://img/1.jpg"},{"id":"UC_2","name":"Beta"}]}
{"name":"FavoritesTag","subscriptions":[{"id":"UC_1","name":"Alpha"}]}
"#,
    )
    .unwrap();

    // 2. YouTube / FreeTube CSV file (including commas & escaped quotes in title)
    let csv_path = dir.path().join("youtube-subscriptions.csv");
    std::fs::write(
        &csv_path,
        "Channel ID,Channel URL,Channel title\n\
         UC_3,https://www.youtube.com/channel/UC_3,\"Gamma, \"\"Live\"\"\"\n\
         ,https://www.youtube.com/channel/UC_4,\"Delta\"\n",
    )
    .unwrap();

    // 3. YouTube Takeout JSON file
    let json_path = dir.path().join("youtube-subscriptions.json");
    std::fs::write(
        &json_path,
        r#"[{"kind":"youtube#subscription","snippet":{"channelId":"UC_5","resourceId":{"channelId":"UC_5"},"title":"Epsilon","thumbnails":{"high":{"url":"https://img/5.jpg"}}}}]"#,
    )
    .unwrap();

    let mut store = OpenTubeStore::open_in_memory().expect("open db");

    let r1 = store.import_file(&db_path).expect("import standalone db");
    assert_eq!(r1.subscriptions_imported, 2);

    let r2 = store.import_file(&csv_path).expect("import csv");
    assert_eq!(r2.subscriptions_imported, 2);

    let r3 = store.import_file(&json_path).expect("import json");
    assert_eq!(r3.subscriptions_imported, 1);

    let subs = store.list_subscriptions().unwrap();
    assert_eq!(subs.len(), 5);
    let alpha = subs.iter().find(|s| s.channel_id == "UC_1").unwrap();
    assert_eq!(alpha.tags, vec!["FavoritesTag".to_string()]);
    let gamma = subs.iter().find(|s| s.channel_id == "UC_3").unwrap();
    assert_eq!(gamma.name, "Gamma, \"Live\"");
    let eps = subs.iter().find(|s| s.channel_id == "UC_5").unwrap();
    assert_eq!(eps.thumbnail_url.as_deref(), Some("https://img/5.jpg"));

    // CSV export round-trip
    let exported_csv = ot_storage::csv_json_import::export_subscriptions_csv(&subs);
    let reparsed = ot_storage::csv_json_import::parse_subscriptions_csv(&exported_csv);
    assert_eq!(reparsed.len(), 5);
    assert_eq!(
        reparsed.iter().find(|s| s.channel_id == "UC_3").unwrap().name,
        "Gamma, \"Live\""
    );
}
