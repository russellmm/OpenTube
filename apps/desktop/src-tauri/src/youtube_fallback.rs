//! Isolated child WebView for the optional YouTube Player Fallback.
//!
//! Security properties:
//! - Mounted as a separate child WebView (`ytfallback`) with NO Tauri IPC capability grants.
//! - Uses an isolated data directory separate from the main OpenTube window.
//! - Loads only `https://www.youtube.com/watch?v=...`; external links open in the system browser.
//! - Injects CSS hiding YouTube chrome so only `#movie_player` fills the player area.

use std::path::Path;

use tauri::webview::{Cookie, WebviewBuilder};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, WebviewUrl};
use tauri_plugin_opener::OpenerExt;
use url::Url;

use ot_domain::AccountCookie;

pub const FALLBACK_WEBVIEW_LABEL: &str = "ytfallback";

const PLAYER_ONLY_INIT_SCRIPT: &str = r#"
(function () {
  try {
    document.cookie = "SOCS=CAI; domain=.youtube.com; path=/; SameSite=None; Secure";
    document.cookie = "CONSENT=YES+; domain=.youtube.com; path=/; SameSite=None; Secure";
  } catch (_) {}

  const css = `
    html, body {
      overflow: hidden !important;
      background: #000 !important;
      margin: 0 !important;
      padding: 0 !important;
    }
    #movie_player {
      position: fixed !important;
      inset: 0 !important;
      width: 100vw !important;
      height: 100vh !important;
      z-index: 2147483646 !important;
      background: #000 !important;
    }
    #masthead-container, ytd-masthead, #below, #secondary,
    tp-yt-app-drawer, ytd-mini-guide-renderer, #chat-container {
      display: none !important;
    }
  `;

  function applyStyle() {
    if (document.getElementById('opentube-fallback-style')) return;
    const style = document.createElement('style');
    style.id = 'opentube-fallback-style';
    style.textContent = css;
    (document.head || document.documentElement).appendChild(style);
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', applyStyle);
  } else {
    applyStyle();
  }

  window.addEventListener('load', () => {
    applyStyle();
    window.dispatchEvent(new Event('resize'));
    setTimeout(() => window.dispatchEvent(new Event('resize')), 800);
  });
})();
"#;

#[derive(Debug, Clone, Copy)]
pub struct FallbackRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Opens (or replaces) the isolated YouTube Player Fallback child WebView positioned
/// directly over the player area inside the main window.
///
/// MUST be invoked from a background/blocking worker thread (never synchronously on the main
/// UI thread), because `Window::add_child` dispatches onto the main thread and waits on a channel.
pub fn open_fallback(
    app: &AppHandle,
    data_dir: &Path,
    active_cookies: Vec<AccountCookie>,
    video_id: &str,
    start_seconds: u32,
    rect: FallbackRect,
) -> Result<(), String> {
    let FallbackRect {
        x,
        y,
        width,
        height,
    } = rect;
    if !is_valid_video_id(video_id) {
        return Err("Invalid YouTube video ID".into());
    }

    // Close any prior fallback WebView so cookies & playback reset cleanly.
    close_fallback(app);

    let main_window = app
        .get_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;

    let mut url_str = format!("https://www.youtube.com/watch?v={video_id}");
    if start_seconds > 0 {
        url_str.push_str(&format!("&t={start_seconds}s"));
    }
    let watch_url = Url::parse(&url_str).map_err(|e| e.to_string())?;

    let fallback_profile = data_dir.join("ytfallback-profile");
    let _ = std::fs::create_dir_all(&fallback_profile);

    let blank_url = Url::parse("about:blank").map_err(|e| e.to_string())?;
    let app_for_nav = app.clone();
    let builder = WebviewBuilder::new(FALLBACK_WEBVIEW_LABEL, WebviewUrl::External(blank_url))
        .data_directory(fallback_profile)
        .incognito(true)
        .initialization_script(PLAYER_ONLY_INIT_SCRIPT)
        .on_navigation(move |target_url| {
            let s = target_url.as_str();
            if s.starts_with("https://www.youtube.com/watch?")
                || s.starts_with("https://accounts.google.com/")
                || s.starts_with("about:blank")
            {
                return true;
            }
            if s.starts_with("https://") || s.starts_with("http://") {
                let _ = app_for_nav.opener().open_url(s, None::<&str>);
            }
            false
        });

    let pos = LogicalPosition::new(x.max(0.0), y.max(0.0));
    let size = LogicalSize::new(width.max(320.0), height.max(180.0));

    let webview = main_window
        .add_child(builder, pos, size)
        .map_err(|e| format!("Failed to mount YouTube fallback WebView: {e}"))?;

    // Inject consent cookies and optional active signed-in cookies synchronously into the
    // clean incognito session before navigating to YouTube (avoids async ClearBrowsingDataAll race).
    for (name, value) in [("SOCS", "CAI"), ("CONSENT", "YES+")] {
        let mut c = Cookie::new(name, value);
        c.set_domain(".youtube.com");
        c.set_path("/");
        c.set_secure(true);
        let _ = webview.set_cookie(c);
    }

    for acc in active_cookies {
        let mut c = Cookie::new(acc.name, acc.value);
        c.set_domain(acc.domain);
        c.set_path(if acc.path.is_empty() {
            "/".to_string()
        } else {
            acc.path
        });
        c.set_secure(acc.secure);
        c.set_http_only(acc.http_only);
        let _ = webview.set_cookie(c);
    }

    webview
        .navigate(watch_url)
        .map_err(|e| format!("Failed to navigate YouTube fallback WebView: {e}"))?;

    Ok(())
}

/// Repositions and resizes the active YouTube Player Fallback child WebView.
pub fn resize_fallback(app: &AppHandle, x: f64, y: f64, width: f64, height: f64) -> Result<(), String> {
    if let Some(wv) = app.get_webview(FALLBACK_WEBVIEW_LABEL) {
        wv.set_position(LogicalPosition::new(x.max(0.0), y.max(0.0)))
            .map_err(|e| e.to_string())?;
        wv.set_size(LogicalSize::new(width.max(320.0), height.max(180.0)))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Closes the YouTube Player Fallback child WebView if open.
pub fn close_fallback(app: &AppHandle) {
    if let Some(wv) = app.get_webview(FALLBACK_WEBVIEW_LABEL) {
        let _ = wv.close();
    }
}

fn is_valid_video_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 20
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}
