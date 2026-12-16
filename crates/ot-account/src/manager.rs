//! High-level YouTube account state manager.
//!
//! Persists:
//! - `<data_dir>/account.json` (`{"enabled": bool}`)
//! - `<data_dir>/account-cookies.bin` (OS-encrypted cookies on Windows; Secret Service on Linux)
//! - `<data_dir>/account-browser-profile/` (isolated Chromium profile used only for sign-in)

use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use ot_domain::{AccountActionResult, AccountCookie, AccountStatus};

use crate::browser::{close_browser_gracefully, find_browser, launch_sign_in_browser};
use crate::cdp_pipe::read_profile_cookies;
use crate::cookies::{
    active_cookies, build_cookie_header, has_sapisid, is_youtube_domain, parse_cookies_txt,
    sapisidhash_header_for_cookies, YOUTUBE_ORIGIN,
};
use crate::error::Result;
use crate::secure_store;

pub const SIGN_IN_URL: &str = "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2Fchannel_switcher%3Fnext%3D%252F";

const ACCOUNT_STATE_FILE: &str = "account.json";
const BROWSER_PROFILE_DIR: &str = "account-browser-profile";
const GRACEFUL_CLOSE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedAccountState {
    enabled: bool,
}

/// Manages optional YouTube account sign-in, encrypted cookie persistence,
/// and outgoing request header generation.
pub struct AccountManager {
    data_dir: PathBuf,
    loaded: bool,
    enabled: bool,
    jar: Vec<AccountCookie>,
    sign_in_child: Option<Child>,
    sign_in_browser_path: Option<PathBuf>,
}

impl AccountManager {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            loaded: false,
            enabled: false,
            jar: Vec::new(),
            sign_in_child: None,
            sign_in_browser_path: None,
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn profile_dir(&self) -> PathBuf {
        self.data_dir.join(BROWSER_PROFILE_DIR)
    }

    fn state_path(&self) -> PathBuf {
        self.data_dir.join(ACCOUNT_STATE_FILE)
    }

    fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;

        if let Ok(raw) = std::fs::read_to_string(self.state_path()) {
            if let Ok(state) = serde_json::from_str::<PersistedAccountState>(&raw) {
                self.enabled = state.enabled;
            }
        }

        match secure_store::load_cookies(&self.data_dir) {
            Ok(cookies) => self.jar = cookies,
            Err(_) => self.jar.clear(),
        }
    }

    fn save_enabled(&self) -> Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        let json = serde_json::to_string_pretty(&PersistedAccountState {
            enabled: self.enabled,
        })?;
        std::fs::write(self.state_path(), json)?;
        Ok(())
    }

    fn refresh_child_running(&mut self) -> bool {
        if let Some(child) = self.sign_in_child.as_mut() {
            match child.try_wait() {
                Ok(None) => return true,
                _ => {
                    self.sign_in_child = None;
                }
            }
        }
        false
    }

    pub fn status(&mut self) -> AccountStatus {
        self.ensure_loaded();
        let sign_in_running = self.refresh_child_running();
        let active = active_cookies(&self.jar, now_unix_secs());
        AccountStatus {
            enabled: self.enabled,
            signed_in: has_sapisid(&active),
            sign_in_running,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) -> Result<AccountStatus> {
        self.ensure_loaded();
        self.enabled = enabled;
        self.save_enabled()?;
        Ok(self.status())
    }

    /// Returns active `youtube.com` cookies when the account is enabled and signed in.
    /// Used by the isolated YouTube Player Fallback WebView.
    pub fn active_account_cookies(&mut self) -> Vec<AccountCookie> {
        self.ensure_loaded();
        if !self.enabled {
            return Vec::new();
        }
        let active = active_cookies(&self.jar, now_unix_secs());
        if has_sapisid(&active) {
            active
        } else {
            Vec::new()
        }
    }

    /// Returns the `Cookie` header value when the account is enabled and signed in.
    pub fn cookie_header(&mut self) -> Option<String> {
        self.ensure_loaded();
        if !self.enabled {
            return None;
        }
        build_cookie_header(&self.jar, now_unix_secs())
    }

    /// Returns the `Authorization: SAPISIDHASH ...` header when enabled and signed in.
    pub fn authorization_header(&mut self) -> Option<String> {
        self.ensure_loaded();
        if !self.enabled {
            return None;
        }
        sapisidhash_header_for_cookies(&self.jar, YOUTUBE_ORIGIN, now_unix_secs())
    }

    /// Opens the user's installed Chromium-based browser on Google's YouTube sign-in page
    /// with an isolated profile and zero debugging flags.
    pub fn sign_in(&mut self) -> Result<AccountActionResult> {
        self.ensure_loaded();

        if self.refresh_child_running() {
            return Ok(AccountActionResult {
                status: self.status(),
                message: "A sign-in browser window is already open.".into(),
            });
        }

        let Some(browser) = find_browser() else {
            return Ok(AccountActionResult {
                status: self.status(),
                message: "Could not find Chrome, Chromium, Edge, or Brave. Use cookies.txt import instead.".into(),
            });
        };

        let child = launch_sign_in_browser(&browser, &self.profile_dir(), SIGN_IN_URL)?;
        self.sign_in_child = Some(child);
        self.sign_in_browser_path = Some(browser);

        Ok(AccountActionResult {
            status: self.status(),
            message: "Browser opened. Sign in, choose your YouTube channel, confirm YouTube loads, then run Finish sign-in.".into(),
        })
    }

    /// Gracefully closes the sign-in browser, reads `youtube.com` cookies via a private
    /// headless `--remote-debugging-pipe`, encrypts them with OS secure storage, and enables the account.
    pub fn finish_sign_in(&mut self) -> Result<AccountActionResult> {
        self.ensure_loaded();

        let browser = self.sign_in_browser_path.clone().or_else(find_browser);
        let is_running = self.refresh_child_running();
        let profile = self.profile_dir();

        let Some(browser) = browser else {
            return Ok(AccountActionResult {
                status: self.status(),
                message: "No supported browser found.".into(),
            });
        };

        if !is_running && !profile.exists() {
            return Ok(AccountActionResult {
                status: self.status(),
                message: "No sign-in browser session is open.".into(),
            });
        }

        if let Some(mut child) = self.sign_in_child.take() {
            if !close_browser_gracefully(&mut child, GRACEFUL_CLOSE_TIMEOUT) {
                self.sign_in_child = Some(child);
                return Ok(AccountActionResult {
                    status: self.status(),
                    message: "The sign-in browser did not close in time. Close its window, then click Finish sign-in again.".into(),
                });
            }
        }

        let all_cookies = match read_profile_cookies(&browser, &profile) {
            Ok(c) => c,
            Err(err) => {
                return Ok(AccountActionResult {
                    status: self.status(),
                    message: format!("Could not read browser cookies: {err}"),
                });
            }
        };

        let yt_cookies: Vec<AccountCookie> = all_cookies
            .into_iter()
            .filter(|c| is_youtube_domain(&c.domain))
            .collect();

        if !has_sapisid(&yt_cookies) {
            return Ok(AccountActionResult {
                status: self.status(),
                message: "Not signed in. Sign in to YouTube in the browser window, then run Finish sign-in.".into(),
            });
        }

        secure_store::save_cookies(&self.data_dir, &yt_cookies)?;
        self.jar = yt_cookies;
        self.enabled = true;
        self.save_enabled()?;

        Ok(AccountActionResult {
            status: self.status(),
            message: "Signed in.".into(),
        })
    }

    /// Imports YouTube cookies from a Netscape `cookies.txt` file and stores them encrypted.
    pub fn import_cookies_txt(&mut self, path: &Path) -> Result<AccountActionResult> {
        self.ensure_loaded();

        let text = std::fs::read_to_string(path)?;
        let cookies = parse_cookies_txt(&text);

        if !has_sapisid(&cookies) {
            return Ok(AccountActionResult {
                status: self.status(),
                message: "No signed-in YouTube cookies (SAPISID) found in that file. Export cookies while signed in to youtube.com.".into(),
            });
        }

        let count = cookies.len();
        secure_store::save_cookies(&self.data_dir, &cookies)?;
        self.jar = cookies;
        self.enabled = true;
        self.save_enabled()?;

        Ok(AccountActionResult {
            status: self.status(),
            message: format!("Imported {count} YouTube cookies."),
        })
    }

    /// Signs out: clears memory, deletes encrypted cookies and the isolated sign-in browser profile,
    /// and disables account usage.
    pub fn sign_out(&mut self) -> Result<AccountActionResult> {
        self.ensure_loaded();

        if let Some(mut child) = self.sign_in_child.take() {
            let _ = close_browser_gracefully(&mut child, Duration::from_secs(5));
        }

        self.jar.clear();
        self.enabled = false;
        secure_store::delete_cookies(&self.data_dir)?;

        let profile = self.profile_dir();
        if profile.exists() {
            let _ = std::fs::remove_dir_all(&profile);
        }

        self.save_enabled()?;

        Ok(AccountActionResult {
            status: self.status(),
            message: "Signed out.".into(),
        })
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn imports_cookies_txt_persists_encrypted_and_signs_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cookies_file = dir.path().join("cookies.txt");
        std::fs::write(
            &cookies_file,
            ".youtube.com\tTRUE\t/\tTRUE\t2147483647\t__Secure-3PAPISID\tmy_secret_token\n\
             .youtube.com\tTRUE\t/\tTRUE\t2147483647\tLOGIN_INFO\tinfo_val\n",
        )
        .unwrap();

        let data_dir = dir.path().join("appdata");
        let mut mgr = AccountManager::new(&data_dir);
        assert!(!mgr.status().signed_in);
        assert!(mgr.cookie_header().is_none());

        let res = mgr.import_cookies_txt(&cookies_file).expect("import");
        assert!(res.status.signed_in);
        assert!(res.status.enabled);
        assert!(mgr.cookie_header().unwrap().contains("SAPISID=my_secret_token"));
        assert!(mgr
            .authorization_header()
            .unwrap()
            .starts_with("SAPISIDHASH "));

        // Reload in a brand-new manager instance to verify persistence.
        let mut mgr2 = AccountManager::new(&data_dir);
        assert!(mgr2.status().signed_in);
        assert!(mgr2.status().enabled);

        // Toggle off without signing out.
        let st = mgr2.set_enabled(false).expect("disable");
        assert!(st.signed_in);
        assert!(!st.enabled);
        assert!(mgr2.cookie_header().is_none());
        assert!(mgr2.active_account_cookies().is_empty());

        // Sign out removes everything.
        let out = mgr2.sign_out().expect("sign out");
        assert!(!out.status.signed_in);
        assert!(!out.status.enabled);
        assert!(!data_dir.join("account-cookies.bin").exists());
    }
}
