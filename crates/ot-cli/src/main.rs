//! Headless diagnostic & verification CLI for OpenTube core crates.

mod download;

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ot_account::cdp_pipe::read_profile_cookies;
use ot_account::{find_browser, AccountManager};
use ot_domain::{
    ChannelVideoSort, SearchDuration, SearchFilters, SearchItem, SearchResultType, SearchSortBy,
    SearchUploadDate, SponsorCategory,
};
use ot_innertube::{AccountCredentials, InnerTubeClient};
use ot_sabr::{MediaProxyServer, RegisteredSession};
use ot_sponsorblock::SponsorBlockClient;
use ot_storage::OpenTubeStore;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return ExitCode::SUCCESS;
    }

    let result = match args[0].as_str() {
        "storage" => handle_storage(&args[1..]),
        "account" => handle_account(&args[1..]),
        "search" => handle_search(&args[1..]).await,
        "rss" => handle_rss(&args[1..]).await,
        "channel" => handle_channel(&args[1..]).await,
        "watch" => handle_watch(&args[1..]).await,
        "download" => download::handle_download_or_clip(&args[1..], false).await,
        "clip" => download::handle_download_or_clip(&args[1..], true).await,
        "sponsorblock" => handle_sponsorblock(&args[1..]).await,
        other => Err(format!("Unknown command: {other}")),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("Error: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    println!(
        "\
OpenTube CLI — headless verification & management tool

Usage:
  ot-cli storage summary [--db <path>]
  ot-cli storage import-file <file> [--db <path>]
  ot-cli storage import-freetube <freetube-dir> [--db <path>]

  ot-cli account detect-browser
  ot-cli account status [--data-dir <dir>]
  ot-cli account sign-in [--data-dir <dir>]
  ot-cli account import-cookies <cookies.txt> [--data-dir <dir>]
  ot-cli account set-enabled <true|false> [--data-dir <dir>]
  ot-cli account sign-out [--data-dir <dir>]
  ot-cli account test-cdp-pipe

  ot-cli search <query> [--data-dir <dir>]
  ot-cli rss <channel-id>
  ot-cli channel <channel-id-or-handle> [--sort newest|popular|oldest] [--data-dir <dir>]
  ot-cli watch <video-id> [--data-dir <dir>]
  ot-cli download <video-id-or-url> [--quality 1080p|2160p|720p|best|mp3] [--bitrate 192] [--out <file>] [--dir <dir>] [--ffmpeg <path>] [--list-formats] [--data-dir <dir>]
  ot-cli clip <video-id-or-url> --in <time> --out-time <time> [--exact-cut] [--quality 1080p|2160p|720p|best|mp3] [--bitrate 192] [--out <file>] [--dir <dir>] [--ffmpeg <path>] [--data-dir <dir>]
  ot-cli sponsorblock <video-id>"
    );
}

pub(crate) fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("OpenTube");
        }
    }
    #[cfg(unix)]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("OpenTube");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".config").join("OpenTube");
        }
    }
    PathBuf::from(".opentube-data")
}

pub(crate) fn parse_flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find_map(|w| {
        if w[0] == flag {
            Some(w[1].clone())
        } else {
            None
        }
    })
}

pub(crate) fn load_creds(args: &[String]) -> AccountCredentials {
    let data_dir = parse_flag_value(args, "--data-dir")
        .map(PathBuf::from)
        .unwrap_or_else(default_data_dir);
    let mut mgr = AccountManager::new(data_dir);
    AccountCredentials::from_manager(&mut mgr)
}

fn handle_storage(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let db_path = parse_flag_value(args, "--db")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_data_dir().join("opentube.sqlite"));

    match sub {
        "summary" => {
            let store = OpenTubeStore::open(&db_path).map_err(|e| e.to_string())?;
            let subs = store.list_subscriptions().map_err(|e| e.to_string())?;
            let playlists = store.list_playlists().map_err(|e| e.to_string())?;
            let history = store.list_history().map_err(|e| e.to_string())?;
            let searches = store.list_search_history().map_err(|e| e.to_string())?;
            println!("Database: {}", db_path.display());
            println!("  Subscriptions:  {}", subs.len());
            println!("  Playlists:      {}", playlists.len());
            println!("  History items:  {}", history.len());
            println!("  Search queries: {}", searches.len());
            Ok(())
        }
        "import-file" => {
            let file = args
                .get(1)
                .ok_or_else(|| "Missing <file> argument".to_string())?;
            let mut store = OpenTubeStore::open(&db_path).map_err(|e| e.to_string())?;
            let report = store
                .import_file(Path::new(file))
                .map_err(|e| e.to_string())?;
            println!("Imported {} into {}:", file, db_path.display());
            println!("  Subscriptions:   {}", report.subscriptions_imported);
            println!("  Playlists:       {}", report.playlists_imported);
            println!("  Playlist videos: {}", report.playlist_videos_imported);
            println!("  History items:   {}", report.history_imported);
            println!("  Search queries:  {}", report.search_history_imported);
            println!("  Settings keys:   {}", report.settings_imported);
            Ok(())
        }
        "import-freetube" => {
            let dir = args
                .get(1)
                .ok_or_else(|| "Missing <freetube-dir> argument".to_string())?;
            let mut store = OpenTubeStore::open(&db_path).map_err(|e| e.to_string())?;
            let report = store
                .import_freetube_directory(Path::new(dir))
                .map_err(|e| e.to_string())?;
            println!("Imported FreeTube directory into {}:", db_path.display());
            println!("  Subscriptions:   {}", report.subscriptions_imported);
            println!("  Playlists:       {}", report.playlists_imported);
            println!("  Playlist videos: {}", report.playlist_videos_imported);
            println!("  History items:   {}", report.history_imported);
            println!("  Search queries:  {}", report.search_history_imported);
            println!("  Settings keys:   {}", report.settings_imported);
            Ok(())
        }
        _ => Err("Unknown storage subcommand. Expected: summary | import-freetube".into()),
    }
}

fn handle_account(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let data_dir = parse_flag_value(args, "--data-dir")
        .map(PathBuf::from)
        .unwrap_or_else(default_data_dir);

    match sub {
        "detect-browser" => {
            match find_browser() {
                Some(path) => println!("Found browser: {}", path.display()),
                None => println!("No supported Chromium browser found."),
            }
            Ok(())
        }
        "status" => {
            let mut mgr = AccountManager::new(&data_dir);
            let status = mgr.status();
            println!("Data dir: {}", data_dir.display());
            println!("  Signed in:       {}", status.signed_in);
            println!("  Enabled:         {}", status.enabled);
            println!("  Sign-in running: {}", status.sign_in_running);
            Ok(())
        }
        "sign-in" => {
            let mut mgr = AccountManager::new(&data_dir);
            let start = mgr.sign_in().map_err(|e| e.to_string())?;
            println!("{}", start.message);
            if !start.status.sign_in_running {
                return Ok(());
            }

            print!("Press Enter after signing in to YouTube to finish and capture cookies... ");
            let _ = io::stdout().flush();
            let mut line = String::new();
            let _ = io::stdin().read_line(&mut line);

            let finish = mgr.finish_sign_in().map_err(|e| e.to_string())?;
            println!("{}", finish.message);
            println!(
                "Signed in: {} | Enabled: {}",
                finish.status.signed_in, finish.status.enabled
            );
            Ok(())
        }
        "import-cookies" => {
            let file = args
                .get(1)
                .ok_or_else(|| "Missing <cookies.txt> path".to_string())?;
            let mut mgr = AccountManager::new(&data_dir);
            let res = mgr
                .import_cookies_txt(Path::new(file))
                .map_err(|e| e.to_string())?;
            println!("{}", res.message);
            Ok(())
        }
        "set-enabled" => {
            let val = args
                .get(1)
                .ok_or_else(|| "Missing <true|false> argument".to_string())?;
            let enabled = match val.as_str() {
                "true" | "1" | "on" => true,
                "false" | "0" | "off" => false,
                _ => return Err(format!("Invalid boolean value: {val}")),
            };
            let mut mgr = AccountManager::new(&data_dir);
            let status = mgr.set_enabled(enabled).map_err(|e| e.to_string())?;
            println!(
                "Account enabled={} (signed_in={})",
                status.enabled, status.signed_in
            );
            Ok(())
        }
        "sign-out" => {
            let mut mgr = AccountManager::new(&data_dir);
            let res = mgr.sign_out().map_err(|e| e.to_string())?;
            println!("{}", res.message);
            Ok(())
        }
        "test-cdp-pipe" => {
            let browser = find_browser().ok_or_else(|| {
                "No Chromium-based browser found for CDP pipe smoke test".to_string()
            })?;
            let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
            println!("Testing --remote-debugging-pipe with: {}", browser.display());
            let cookies = read_profile_cookies(&browser, tmp.path()).map_err(|e| e.to_string())?;
            println!(
                "CDP pipe round-trip succeeded! Storage.getCookies returned {} cookie(s) and Browser.close exited cleanly.",
                cookies.len()
            );
            Ok(())
        }
        _ => Err(
            "Unknown account subcommand. Expected: detect-browser | status | sign-in | import-cookies | set-enabled | sign-out | test-cdp-pipe".into(),
        ),
    }
}

async fn handle_search(args: &[String]) -> Result<(), String> {
    let query = args
        .first()
        .ok_or_else(|| "Missing <query> argument".to_string())?;
    let sort_by = match parse_flag_value(args, "--sort")
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("relevance") => SearchSortBy::Relevance,
        Some("date") | Some("upload_date") | Some("newest") => SearchSortBy::UploadDate,
        Some("views") | Some("view_count") | Some("popular") => SearchSortBy::ViewCount,
        Some("rating") => SearchSortBy::Rating,
        Some(other) => return Err(format!("Invalid --sort value '{other}'")),
    };
    let upload_date = match parse_flag_value(args, "--date")
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("any") => SearchUploadDate::Any,
        Some("hour") | Some("last_hour") => SearchUploadDate::LastHour,
        Some("today") => SearchUploadDate::Today,
        Some("week") | Some("this_week") => SearchUploadDate::ThisWeek,
        Some("month") | Some("this_month") => SearchUploadDate::ThisMonth,
        Some("year") | Some("this_year") => SearchUploadDate::ThisYear,
        Some(other) => return Err(format!("Invalid --date value '{other}'")),
    };
    let result_type = match parse_flag_value(args, "--type")
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("all") => SearchResultType::All,
        Some("video") | Some("videos") => SearchResultType::Video,
        Some("channel") | Some("channels") => SearchResultType::Channel,
        Some("playlist") | Some("playlists") => SearchResultType::Playlist,
        Some(other) => return Err(format!("Invalid --type value '{other}'")),
    };
    let duration = match parse_flag_value(args, "--duration")
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("any") => SearchDuration::Any,
        Some("short") => SearchDuration::Short,
        Some("medium") => SearchDuration::Medium,
        Some("long") => SearchDuration::Long,
        Some(other) => return Err(format!("Invalid --duration value '{other}'")),
    };
    let filters = SearchFilters {
        sort_by,
        upload_date,
        result_type,
        duration,
        date_after: parse_flag_value(args, "--after"),
        date_before: parse_flag_value(args, "--before"),
        max_results: parse_flag_value(args, "--limit")
            .and_then(|v| v.parse::<u32>().ok()),
        min_duration_secs: parse_flag_value(args, "--min-duration")
            .and_then(|v| v.parse::<u64>().ok()),
        max_duration_secs: parse_flag_value(args, "--max-duration")
            .and_then(|v| v.parse::<u64>().ok()),
        min_views: parse_flag_value(args, "--min-views")
            .and_then(|v| v.parse::<u64>().ok()),
        max_views: parse_flag_value(args, "--max-views")
            .and_then(|v| v.parse::<u64>().ok()),
        exclude_shorts: args.iter().any(|a| a == "--exclude-shorts"),
        hd_only: args.iter().any(|a| a == "--hd"),
        four_k_only: args.iter().any(|a| a == "--4k"),
        live_only: args.iter().any(|a| a == "--live"),
        subtitles_only: args.iter().any(|a| a == "--cc"),
        creative_commons_only: args.iter().any(|a| a == "--creative-commons"),
    };
    let creds = load_creds(args);
    let client = InnerTubeClient::new().map_err(|e| e.to_string())?;
    let res = client
        .search(query, Some(&filters), None, &creds)
        .await
        .map_err(|e| e.to_string())?;

    println!(
        "Search results for {:?} (signed_in={}, items={}, pages_scanned={}, raw_scanned={}, has_more={}):",
        query,
        creds.is_signed_in(),
        res.items.len(),
        res.pages_scanned,
        res.raw_scanned,
        res.continuation.is_some()
    );
    for item in res.items.iter().take(8) {
        match item {
            SearchItem::Video(v) => {
                println!(
                    "  [Video] {} — {} ({}s, views={:?}, uploaded={:?}) [{}]",
                    v.video_id, v.title, v.length_seconds, v.view_count, v.published_text, v.author
                );
            }
            SearchItem::Channel(c) => {
                println!("  [Channel] {} — {}", c.channel_id, c.name);
            }
            SearchItem::Playlist(p) => {
                println!("  [Playlist] {} — {}", p.playlist_id, p.title);
            }
        }
    }
    Ok(())
}

async fn handle_rss(args: &[String]) -> Result<(), String> {
    let channel_id = args
        .first()
        .ok_or_else(|| "Missing <channel-id> argument".to_string())?;
    let client = InnerTubeClient::new().map_err(|e| e.to_string())?;
    let videos = client
        .rss_channel_feed(channel_id)
        .await
        .map_err(|e| e.to_string())?;
    println!("RSS feed for {channel_id} ({} entries):", videos.len());
    for v in videos.iter().take(5) {
        println!("  {} — {} ({})", v.video_id, v.title, v.author);
    }
    Ok(())
}

async fn handle_channel(args: &[String]) -> Result<(), String> {
    let target = args
        .first()
        .ok_or_else(|| "Missing <channel-id-or-handle> argument".to_string())?;
    let tab = parse_flag_value(args, "--tab")
        .unwrap_or_else(|| "videos".to_string())
        .to_ascii_lowercase();
    let creds = load_creds(args);
    let client = InnerTubeClient::new().map_err(|e| e.to_string())?;

    if tab == "home" {
        let home = client
            .channel_home(target, None, &creds)
            .await
            .map_err(|e| e.to_string())?;
        println!(
            "Channel Home ({}): featured={} | shelves={}",
            home.channel_id,
            home.featured_video.as_ref().map(|v| v.title.as_str()).unwrap_or("<none>"),
            home.shelves.len()
        );
        for s in &home.shelves {
            println!("  Shelf {:?} ({} videos)", s.title, s.videos.len());
        }
        return Ok(());
    }
    if tab == "about" {
        let about = client
            .channel_about(target, None, &creds)
            .await
            .map_err(|e| e.to_string())?;
        println!("Channel About ({}):", about.channel_id);
        println!("  Subs:    {:?}", about.subscriber_count_text);
        println!("  Views:   {:?}", about.view_count_text);
        println!("  Videos:  {:?}", about.video_count_text);
        println!("  Joined:  {:?}", about.joined_date_text);
        println!("  Country: {:?}", about.country);
        println!("  Links:   {}", about.links.len());
        for l in about.links.iter().take(5) {
            println!("    - {} -> {}", l.title, l.url);
        }
        return Ok(());
    }

    let sort = match parse_flag_value(args, "--sort")
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("newest") | Some("latest") => ChannelVideoSort::Newest,
        Some("popular") | Some("most_popular") | Some("mostpopular") => {
            ChannelVideoSort::MostPopular
        }
        Some("oldest") => ChannelVideoSort::Oldest,
        Some(other) => {
            return Err(format!(
                "Invalid --sort value '{other}'. Expected: newest | popular | oldest"
            ));
        }
    };
    let ch = client
        .channel(target, sort, None, None, &creds)
        .await
        .map_err(|e| e.to_string())?;
    println!(
        "Channel: {} ({}) | sort={:?} | subs={:?} | videos={} | has_about_tok={}",
        ch.name,
        ch.channel_id,
        ch.sort,
        ch.subscriber_count_text,
        ch.videos.len(),
        ch.about_token.is_some()
    );
    for v in ch.videos.iter().take(5) {
        println!(
            "  {} — {} ({}s, views={:?}, uploaded={:?})",
            v.video_id, v.title, v.length_seconds, v.view_count, v.published_text
        );
    }
    Ok(())
}

async fn handle_watch(args: &[String]) -> Result<(), String> {
    let video_id = args
        .first()
        .ok_or_else(|| "Missing <video-id> argument".to_string())?;
    let creds = load_creds(args);
    let client = InnerTubeClient::new().map_err(|e| e.to_string())?;
    let payload = client
        .watch(video_id, None, &creds)
        .await
        .map_err(|e| e.to_string())?;

    println!("Video: {} ({})", payload.details.title, payload.details.video_id);
    println!("  Author:      {} ({})", payload.details.author, payload.details.author_id);
    println!("  Duration:    {}s", payload.details.length_seconds);
    println!("  Playability: {} ({:?})", payload.playability_status, payload.playability_reason);
    println!("  Formats:     {}", payload.details.formats.len());
    println!("  Captions:    {}", payload.details.captions.len());
    println!("  SABR URL:    {}", payload.sabr.is_some());
    println!("  HLS URL:     {}", payload.hls_manifest_url.is_some());
    if let Some(ref sb) = payload.details.storyboard {
        println!(
            "  Storyboard:  {}x{} ({} frames, {}x{} grid, {}ms interval)",
            sb.frame_width, sb.frame_height, sb.frame_count, sb.cols, sb.rows, sb.interval_ms
        );
    } else {
        println!("  Storyboard:  none");
    }

    // Quick verification that the localhost media proxy can register and synthesize a DASH MPD.
    let proxy = MediaProxyServer::start().await.map_err(|e| e.to_string())?;
    let (_sid, manifest_url) = proxy
        .register_session(RegisteredSession {
            video_id: payload.details.video_id.clone(),
            title: payload.details.title.clone(),
            author: payload.details.author.clone(),
            thumbnail_url: payload.details.thumbnail_url.clone(),
            is_live: payload.details.is_live,
            is_upcoming: payload.details.is_upcoming,
            duration_seconds: payload.details.length_seconds,
            formats: payload.details.formats.clone(),
            captions: payload.details.captions.clone(),
            user_agent: if payload.stream_user_agent.is_empty() {
                client.user_agent().to_string()
            } else {
                payload.stream_user_agent.clone()
            },
            send_browser_headers: payload.send_browser_headers,
            cookie_header: creds.cookie_header,
            po_token: None,
            sabr: None,
        })
        .await;
    println!("  Local proxy manifest ready (ephemeral): {}", manifest_url.split('?').next().unwrap_or(""));
    Ok(())
}

async fn handle_sponsorblock(args: &[String]) -> Result<(), String> {
    let video_id = args
        .first()
        .ok_or_else(|| "Missing <video-id> argument".to_string())?;
    let sb = SponsorBlockClient::default_client().map_err(|e| e.to_string())?;
    let categories = [
        SponsorCategory::Sponsor,
        SponsorCategory::Selfpromo,
        SponsorCategory::Interaction,
        SponsorCategory::Intro,
        SponsorCategory::Outro,
    ];
    let segments = sb
        .fetch_segments(video_id, &categories)
        .await
        .map_err(|e| e.to_string())?;
    println!("SponsorBlock segments for {video_id} ({} found):", segments.len());
    for seg in &segments {
        println!(
            "  [{:?}] {:.1}s -> {:.1}s ({})",
            seg.category, seg.start_seconds, seg.end_seconds, seg.action_type
        );
    }
    Ok(())
}
