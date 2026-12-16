//! Cross-platform Chromium browser discovery and normal sign-in window lifecycle.
//!
//! Google refuses sign-in from browsers reporting automation (`navigator.webdriver`),
//! so interactive sign-in always launches a completely normal browser window with
//! a dedicated `--user-data-dir` and zero remote-debugging flags.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::error::{AccountError, Result};

/// Locates an installed Chromium-based browser on Windows, Linux, or macOS.
pub fn find_browser() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let roots = ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"];
        let relative = [
            r"Google\Chrome\Application\chrome.exe",
            r"Microsoft\Edge\Application\msedge.exe",
            r"BraveSoftware\Brave-Browser\Application\brave.exe",
        ];

        for rel in relative {
            for env_var in roots {
                if let Ok(root) = std::env::var(env_var) {
                    let candidate = PathBuf::from(root).join(rel);
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
        None
    }

    #[cfg(target_os = "macos")]
    {
        let candidates = [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ];
        candidates
            .into_iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let direct = [
            "/usr/bin/google-chrome-stable",
            "/usr/bin/google-chrome",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/snap/bin/chromium",
            "/usr/bin/microsoft-edge-stable",
            "/usr/bin/microsoft-edge",
            "/usr/bin/brave-browser",
            "/snap/bin/brave",
            "/usr/bin/vivaldi-stable",
            "/usr/bin/vivaldi",
        ];

        if let Some(found) = direct.into_iter().map(PathBuf::from).find(|p| p.is_file()) {
            return Some(found);
        }

        let names = [
            "google-chrome-stable",
            "google-chrome",
            "chromium",
            "chromium-browser",
            "microsoft-edge-stable",
            "microsoft-edge",
            "brave-browser",
            "vivaldi-stable",
            "vivaldi",
        ];

        if let Ok(path_env) = std::env::var("PATH") {
            for name in names {
                for dir in std::env::split_paths(&path_env) {
                    let candidate = dir.join(name);
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }

        None
    }
}

/// Launches a normal browser window (zero debugging flags) with an isolated profile directory.
pub fn launch_sign_in_browser(browser: &Path, profile_dir: &Path, url: &str) -> Result<Child> {
    std::fs::create_dir_all(profile_dir)?;

    let mut user_data_arg = std::ffi::OsString::from("--user-data-dir=");
    user_data_arg.push(profile_dir.as_os_str());

    Command::new(browser)
        .arg(user_data_arg)
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| AccountError::Browser(format!("Failed to launch {}: {e}", browser.display())))
}

/// Requests the browser window to close gracefully so it flushes cookies to disk,
/// waiting up to `timeout` for the process to exit.
pub fn close_browser_gracefully(child: &mut Child, timeout: Duration) -> bool {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return true;
    }

    let pid = child.id();

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Without /F, taskkill sends WM_CLOSE so Chromium flushes its profile cookies cleanly.
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    #[cfg(unix)]
    {
        // SAFETY: Sending SIGTERM to our own child process PID.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }

    wait_for_exit(child, timeout)
}

fn wait_for_exit(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => return true,
        }
    }
}
