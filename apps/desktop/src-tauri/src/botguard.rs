//! Isolated, off-main-thread BotGuard WebPo PO-Token minter.
//!
//! Used strictly as OpenTube's secondary ad-free native playback insurance when the primary
//! `IOS` adaptive DASH path fails and YouTube requires a `WEB` `poToken` + SABR UMP stream.
//!
//! Security & stability properties:
//! - Mounted as a temporary hidden `.incognito(true)` child WebView (`otbotguard`) with ZERO
//!   Tauri IPC capability grants.
//! - Always created and destroyed via `tokio::task::spawn_blocking` (never synchronously on the
//!   main UI thread) so it can never deadlock the Win32/GTK event loop.
//! - Communicates results solely back to OpenTube's token-authenticated `127.0.0.1` proxy.
//! - Serialized via an async mutex and cached in memory for 30 minutes to avoid redundant work.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::webview::WebviewBuilder;
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, WebviewUrl};
use url::Url;

use ot_innertube::{AccountCredentials, InnerTubeClient, WebPoChallenge};
use ot_sabr::MediaProxyServer;

pub const BOTGUARD_WEBVIEW_LABEL: &str = "otbotguard";
const PO_TOKEN_TTL: Duration = Duration::from_secs(30 * 60);
const BOTGUARD_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone)]
pub struct MintedPoToken {
    pub po_token: String,
    pub visitor_data: String,
}

#[derive(Debug, Clone)]
struct CachedToken {
    token: MintedPoToken,
    expires_at: Instant,
}

/// Serialized, caching BotGuard PO-token minter stored in `AppState`.
pub struct BotGuardMinter {
    cache: Mutex<Option<CachedToken>>,
    mint_lock: tokio::sync::Mutex<()>,
}

impl Default for BotGuardMinter {
    fn default() -> Self {
        Self::new()
    }
}

impl BotGuardMinter {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(None),
            mint_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn cached(&self) -> Option<MintedPoToken> {
        let guard = self.cache.lock().ok()?;
        let entry = guard.as_ref()?;
        if Instant::now() < entry.expires_at {
            Some(entry.token.clone())
        } else {
            None
        }
    }

    fn store_cached(&self, token: MintedPoToken) {
        if let Ok(mut guard) = self.cache.lock() {
            *guard = Some(CachedToken {
                token,
                expires_at: Instant::now() + PO_TOKEN_TTL,
            });
        }
    }

    /// Returns a cached PO token or mints a fresh one using an isolated hidden child WebView.
    pub async fn get_or_mint(
        &self,
        app: &AppHandle,
        data_dir: PathBuf,
        proxy: &MediaProxyServer,
        innertube: &InnerTubeClient,
        creds: &AccountCredentials,
    ) -> Result<MintedPoToken, String> {
        if let Some(hit) = self.cached() {
            return Ok(hit);
        }

        let _guard = self.mint_lock.lock().await;
        if let Some(hit) = self.cached() {
            return Ok(hit);
        }

        let challenge = innertube
            .fetch_webpo_challenge(creds)
            .await
            .map_err(|e| format!("Failed to fetch BotGuard challenge: {e}"))?;

        let (job_id, harness_url, rx) = proxy
            .register_botguard_job(|result_url| build_botguard_harness_html(&challenge, result_url))
            .await;

        let app_spawn = app.clone();
        let data_spawn = data_dir.clone();
        let url_spawn = harness_url.clone();
        let mount_res = tokio::task::spawn_blocking(move || {
            mount_hidden_botguard_webview(&app_spawn, &data_spawn, &url_spawn)
        })
        .await
        .map_err(|e| format!("BotGuard worker panicked: {e}"))?;

        if let Err(err) = mount_res {
            proxy.remove_botguard_job(&job_id).await;
            return Err(err);
        }

        let outcome = tokio::time::timeout(BOTGUARD_TIMEOUT, rx).await;

        // Always tear down the temporary hidden WebView and clean up the job.
        proxy.remove_botguard_job(&job_id).await;
        let app_close = app.clone();
        let _ = tokio::task::spawn_blocking(move || close_hidden_botguard_webview(&app_close)).await;

        let payload = match outcome {
            Ok(Ok(p)) => p,
            Ok(Err(_)) => return Err("BotGuard job channel closed unexpectedly".into()),
            Err(_) => return Err("BotGuard attestation timed out".into()),
        };

        if !payload.ok {
            return Err(payload
                .error
                .unwrap_or_else(|| "BotGuard execution failed".into()));
        }

        let token_str = payload
            .po_token
            .or(payload.botguard_response)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "BotGuard returned an empty token".to_string())?;

        let minted = MintedPoToken {
            po_token: token_str,
            visitor_data: challenge.visitor_data,
        };
        self.store_cached(minted.clone());
        Ok(minted)
    }
}

fn mount_hidden_botguard_webview(
    app: &AppHandle,
    data_dir: &std::path::Path,
    harness_url: &str,
) -> Result<(), String> {
    close_hidden_botguard_webview(app);

    let main_window = app
        .get_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;
    let parsed_url = Url::parse(harness_url).map_err(|e| e.to_string())?;
    let profile_dir = data_dir.join("botguard-profile");
    let _ = std::fs::create_dir_all(&profile_dir);

    let builder = WebviewBuilder::new(BOTGUARD_WEBVIEW_LABEL, WebviewUrl::External(parsed_url))
        .data_directory(profile_dir)
        .incognito(true);

    // Place completely off-screen at 1x1 logical px so it never visually flickers over the app.
    let pos = LogicalPosition::new(-10_000.0, -10_000.0);
    let size = LogicalSize::new(1.0, 1.0);

    main_window
        .add_child(builder, pos, size)
        .map_err(|e| format!("Failed to mount hidden BotGuard WebView: {e}"))?;
    Ok(())
}

pub fn close_hidden_botguard_webview(app: &AppHandle) {
    if let Some(wv) = app.get_webview(BOTGUARD_WEBVIEW_LABEL) {
        let _ = wv.close();
    }
}

/// Generates a minimal, self-contained HTML harness that loads YouTube's BotGuard interpreter,
/// executes the WebPo challenge bytecode, and POSTs the output to `result_url`.
pub fn build_botguard_harness_html(challenge: &WebPoChallenge, result_url: &str) -> String {
    let interp_json = serde_json::to_string(&challenge.interpreter_url).unwrap_or_else(|_| "\"\"".into());
    let program_json = serde_json::to_string(&challenge.program).unwrap_or_else(|_| "\"\"".into());
    let global_json = serde_json::to_string(&challenge.global_name).unwrap_or_else(|_| "\"\"".into());
    let visitor_json = serde_json::to_string(&challenge.visitor_data).unwrap_or_else(|_| "\"\"".into());
    let result_json = serde_json::to_string(result_url).unwrap_or_else(|_| "\"\"".into());

    format!(
        r#"<!DOCTYPE html>
<html>
<head><meta charset="utf-8"><title>OpenTube BotGuard</title></head>
<body>
<script>
(async function () {{
  const INTERP_URL = {interp_json};
  const PROGRAM = {program_json};
  const GLOBAL_NAME = {global_json};
  const VISITOR_DATA = {visitor_json};
  const RESULT_URL = {result_json};

  async function report(payload) {{
    try {{
      await fetch(RESULT_URL, {{
        method: 'POST',
        headers: {{ 'Content-Type': 'application/json' }},
        body: JSON.stringify(payload),
      }});
    }} catch (_) {{}}
  }}

  try {{
    await new Promise((resolve, reject) => {{
      const s = document.createElement('script');
      s.src = INTERP_URL;
      s.async = true;
      s.onload = resolve;
      s.onerror = () => reject(new Error('Failed to load BotGuard interpreter'));
      document.head.appendChild(s);
    }});

    const vm = window[GLOBAL_NAME];
    if (!vm || typeof vm.a !== 'function') {{
      throw new Error('BotGuard VM global not initialized');
    }}

    const webPoSignalOutput = [];
    const bgResponse = await new Promise((resolve, reject) => {{
      const timer = setTimeout(() => reject(new Error('BotGuard VM timeout')), 6000);
      try {{
        vm.a(
          PROGRAM,
          (snapshot) => {{
            clearTimeout(timer);
            resolve(typeof snapshot === 'string' ? snapshot : String(snapshot || ''));
          }},
          true,
          undefined,
          () => {{}},
          [[], webPoSignalOutput]
        );
      }} catch (err) {{
        clearTimeout(timer);
        reject(err);
      }}
    }});

    let poToken = null;
    if (webPoSignalOutput.length > 0 && typeof webPoSignalOutput[0] === 'function' && VISITOR_DATA) {{
      try {{
        const mintFn = await webPoSignalOutput[0](new TextEncoder().encode(bgResponse));
        if (typeof mintFn === 'function') {{
          const raw = await mintFn(new TextEncoder().encode(VISITOR_DATA));
          if (raw instanceof Uint8Array) {{
            let bin = '';
            for (let i = 0; i < raw.length; i++) bin += String.fromCharCode(raw[i]);
            poToken = btoa(bin).replace(/\+/g, '-').replace(/\//g, '_');
          }}
        }}
      }} catch (_) {{}}
    }}

    await report({{ ok: true, botguardResponse: bgResponse, poToken }});
  }} catch (err) {{
    await report({{ ok: false, error: String(err && err.message ? err.message : err) }});
  }}
}})();
</script>
</body>
</html>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn botguard_cache_returns_valid_token() {
        let minter = BotGuardMinter::new();
        assert!(minter.cached().is_none());
        minter.store_cached(MintedPoToken {
            po_token: "test-po-token".into(),
            visitor_data: "test-visitor".into(),
        });
        let hit = minter.cached().expect("cached token");
        assert_eq!(hit.po_token, "test-po-token");
        assert_eq!(hit.visitor_data, "test-visitor");
    }

    #[test]
    fn botguard_harness_safely_embeds_challenge_json() {
        let ch = WebPoChallenge {
            visitor_data: "Cgt123".into(),
            challenge: "ch".into(),
            interpreter_url: "https://www.google.com/js/th/test.js".into(),
            program: "ABC\"123".into(),
            global_name: "trayride".into(),
            client_experiments_state_blob: None,
        };
        let html = build_botguard_harness_html(&ch, "http://127.0.0.1:9999/botguard/result/1?token=t");
        assert!(html.contains("https://www.google.com/js/th/test.js"));
        assert!(html.contains("ABC\\\"123"));
        assert!(html.contains("http://127.0.0.1:9999/botguard/result/1?token=t"));
    }
}
