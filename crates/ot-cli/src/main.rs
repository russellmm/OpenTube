//! Headless diagnostic & verification CLI for OpenTube core crates.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ot_account::cdp_pipe::read_profile_cookies;
use ot_account::{find_browser, AccountManager};
use ot_storage::OpenTubeStore;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return ExitCode::SUCCESS;
    }

    let result = match args[0].as_str() {
        "storage" => handle_storage(&args[1..]),
        "account" => handle_account(&args[1..]),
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
  ot-cli storage import-freetube <freetube-dir> [--db <path>]

  ot-cli account detect-browser
  ot-cli account status [--data-dir <dir>]
  ot-cli account sign-in [--data-dir <dir>]
  ot-cli account import-cookies <cookies.txt> [--data-dir <dir>]
  ot-cli account set-enabled <true|false> [--data-dir <dir>]
  ot-cli account sign-out [--data-dir <dir>]
  ot-cli account test-cdp-pipe"
    );
}

fn default_data_dir() -> PathBuf {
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

fn parse_flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find_map(|w| {
        if w[0] == flag {
            Some(w[1].clone())
        } else {
            None
        }
    })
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
