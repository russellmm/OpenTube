//! Isolated, off-main-thread BotGuard WebPo PO-Token minter & `player_es6` `n`-parameter decipher.
//!
//! Runs inside a temporary hidden `.incognito(true)` child WebView (`otbotguard`) navigated to
//! `https://www.youtube.com/robots.txt` (real `youtube.com` origin, zero CSP) with ZERO Tauri IPC
//! capability grants.
//!
//! Security & stability properties:
//! - Mounted and closed strictly via `tokio::task::spawn_blocking` (never synchronously on the
//!   main UI thread) so it can never deadlock the Win32/GTK event loop.
//! - Communicates results strictly via cancelled `https://opentube.invalid/...` navigations
//!   intercepted by `on_navigation` (never touches the network, never needs CORS/PNA/IPC).
//! - Serialized via an async mutex so only one hidden WebView runs at a time, and always closed
//!   on both success and error/timeout.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use tauri::webview::WebviewBuilder;
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, WebviewUrl};
use tokio::sync::oneshot;
use url::Url;

use ot_innertube::{
    prepare_player_es6_nsig, AccountCredentials, InnerTubeClient, WatchPageBootstrap, WatchPayload,
};

pub const BOTGUARD_WEBVIEW_LABEL: &str = "otbotguard";
const ROBOTS_ORIGIN_URL: &str = "https://www.youtube.com/robots.txt";
const RESULT_HOST: &str = "opentube.invalid";
const MINT_TIMEOUT: Duration = Duration::from_secs(12);
const DECIPHER_TIMEOUT: Duration = Duration::from_secs(8);

/// Outcome of resolving a `WEB` SABR playback session.
#[derive(Debug, Clone)]
pub enum WebSabrOutcome {
    Playable(WebSabrResolved),
    /// Video returned a definitive non-OK playability status (e.g. `LIVE_STREAM_OFFLINE` for an
    /// upcoming premiere, or `UNPLAYABLE`/`LOGIN_REQUIRED`).
    NonPlayable(WatchPayload),
}

/// Complete resolved `WEB` SABR playback bundle ready to register with `MediaProxyServer`.
#[derive(Debug, Clone)]
pub struct WebSabrResolved {
    pub payload: WatchPayload,
    pub deciphered_sabr_url: String,
    pub po_token: String,
    pub client_version: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsCallbackPayload {
    ok: bool,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// Serialized BotGuard PO-token minter & `player_es6` `n`-sig decipherer stored in `AppState`.
pub struct BotGuardMinter {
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
            mint_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Resolves a full-length, ad-free `WEB` SABR playback session for `video_id`:
    /// 1. Fetches watch-page `ytcfg` + `window.ytAtN(...)` bootstrap.
    /// 2. Loads (or downloads & caches) `player_es6` `base.js` and patches `window.__ot_nsig`.
    /// 3. Mounts an isolated hidden `.incognito(true)` WebView on `youtube.com/robots.txt` to run
    ///    BotGuard VM -> `GenerateIT` -> content-bound `WebPoMinter.mint(video_id)`.
    /// 4. Calls `WEB` `/youtubei/v1/player` with matching `context`, `signatureTimestamp`, and `poToken`.
    /// 5. Deciphers `serverAbrStreamingUrl`'s `n` parameter in the same hidden WebView and closes it.
    pub async fn prepare_web_sabr_session(
        &self,
        app: &AppHandle,
        data_dir: PathBuf,
        innertube: &InnerTubeClient,
        video_id: &str,
        creds: &AccountCredentials,
    ) -> Result<WebSabrOutcome, String> {
        let _guard = self.mint_lock.lock().await;

        let bootstrap = innertube
            .fetch_watch_page_bootstrap(video_id, creds)
            .await
            .map_err(|e| format!("Watch page bootstrap failed: {e}"))?;

        let player_js = load_or_fetch_player_es6(&data_dir, innertube, &bootstrap.player_id).await?;
        let (sts, patched_pjs) = prepare_player_es6_nsig(&player_js)
            .ok_or_else(|| "Could not locate n-sig transform in player_es6 base.js".to_string())?;

        let mint_script = build_ytatn_mint_script(&bootstrap, video_id);

        let (mint_tx, mint_rx) = oneshot::channel::<Result<String, String>>();
        let (dec_tx, dec_rx) = oneshot::channel::<Result<String, String>>();
        let mint_slot = Arc::new(Mutex::new(Some(mint_tx)));
        let dec_slot = Arc::new(Mutex::new(Some(dec_tx)));

        let app_spawn = app.clone();
        let data_spawn = data_dir.clone();
        let mint_slot_cb = Arc::clone(&mint_slot);
        let dec_slot_cb = Arc::clone(&dec_slot);
        tokio::task::spawn_blocking(move || {
            mount_hidden_botguard_webview(
                &app_spawn,
                &data_spawn,
                &mint_script,
                mint_slot_cb,
                dec_slot_cb,
            )
        })
        .await
        .map_err(|e| format!("BotGuard worker panicked: {e}"))??;

        let res = self
            .run_mounted_session(
                app,
                innertube,
                video_id,
                creds,
                &bootstrap,
                sts,
                &patched_pjs,
                mint_rx,
                dec_rx,
            )
            .await;

        // Always close the temporary hidden WebView before returning (success or error).
        let app_close = app.clone();
        let _ = tokio::task::spawn_blocking(move || close_hidden_botguard_webview(&app_close)).await;

        res
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_mounted_session(
        &self,
        app: &AppHandle,
        innertube: &InnerTubeClient,
        video_id: &str,
        creds: &AccountCredentials,
        bootstrap: &WatchPageBootstrap,
        sts: u64,
        patched_pjs: &str,
        mint_rx: oneshot::Receiver<Result<String, String>>,
        dec_rx: oneshot::Receiver<Result<String, String>>,
    ) -> Result<WebSabrOutcome, String> {
        let pot_video = match tokio::time::timeout(MINT_TIMEOUT, mint_rx).await {
            Ok(Ok(Ok(tok))) if !tok.trim().is_empty() => tok,
            Ok(Ok(Ok(_))) => return Err("BotGuard returned an empty poToken".into()),
            Ok(Ok(Err(err))) => return Err(format!("BotGuard mint failed: {err}")),
            Ok(Err(_)) => return Err("BotGuard mint channel closed unexpectedly".into()),
            Err(_) => return Err("BotGuard attestation timed out".into()),
        };

        let payload = innertube
            .watch_web_with_bootstrap(video_id, bootstrap, sts, &pot_video, creds)
            .await
            .map_err(|e| format!("WEB player bootstrap call failed: {e}"))?;

        if payload.playability_status != "OK" {
            return Ok(WebSabrOutcome::NonPlayable(payload));
        }

        let sabr_url = payload
            .sabr
            .as_ref()
            .map(|s| s.server_abr_streaming_url.clone())
            .filter(|u| !u.is_empty())
            .ok_or_else(|| "WEB player response missing serverAbrStreamingUrl".to_string())?;

        if payload.details.formats.is_empty() {
            return Err("WEB player response contained no adaptive formats".into());
        }

        let decipher_js =
            build_nsig_decipher_script(patched_pjs, &sabr_url, &bootstrap.client_version);

        let app_eval = app.clone();
        tokio::task::spawn_blocking(move || {
            let wv = app_eval
                .get_webview(BOTGUARD_WEBVIEW_LABEL)
                .ok_or_else(|| "BotGuard WebView closed before n-sig decipher".to_string())?;
            wv.eval(&decipher_js)
                .map_err(|e| format!("Failed to evaluate n-sig decipher script: {e}"))
        })
        .await
        .map_err(|e| format!("Decipher worker panicked: {e}"))??;

        let deciphered_sabr_url = match tokio::time::timeout(DECIPHER_TIMEOUT, dec_rx).await {
            Ok(Ok(Ok(u))) if !u.trim().is_empty() => u,
            Ok(Ok(Ok(_))) => return Err("n-sig decipher returned an empty URL".into()),
            Ok(Ok(Err(err))) => return Err(format!("n-sig decipher failed: {err}")),
            Ok(Err(_)) => return Err("n-sig decipher channel closed unexpectedly".into()),
            Err(_) => return Err("n-sig decipher timed out".into()),
        };

        Ok(WebSabrOutcome::Playable(WebSabrResolved {
            payload,
            deciphered_sabr_url,
            po_token: pot_video,
            client_version: bootstrap.client_version.clone(),
        }))
    }
}

async fn load_or_fetch_player_es6(
    data_dir: &Path,
    innertube: &InnerTubeClient,
    player_id: &str,
) -> Result<String, String> {
    let safe_id: String = player_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe_id.is_empty() {
        return Err("Invalid player revision ID".into());
    }

    let cache_dir = data_dir.join("player-cache");
    let cache_path = cache_dir.join(format!("{safe_id}-es6.js"));

    if let Ok(cached) = tokio::fs::read_to_string(&cache_path).await {
        if cached.len() > 100_000 {
            return Ok(cached);
        }
    }

    let fetched = innertube
        .fetch_player_es6_js(&safe_id)
        .await
        .map_err(|e| format!("Failed to download player_es6 base.js: {e}"))?;

    if tokio::fs::create_dir_all(&cache_dir).await.is_ok() {
        let _ = tokio::fs::write(&cache_path, &fetched).await;
    }

    Ok(fetched)
}

type CallbackSlot = Arc<Mutex<Option<oneshot::Sender<Result<String, String>>>>>;

fn mount_hidden_botguard_webview(
    app: &AppHandle,
    data_dir: &Path,
    mint_init_script: &str,
    mint_slot: CallbackSlot,
    dec_slot: CallbackSlot,
) -> Result<(), String> {
    close_hidden_botguard_webview(app);

    let main_window = app
        .get_window("main")
        .ok_or_else(|| "Main window not found".to_string())?;
    let parsed_url = Url::parse(ROBOTS_ORIGIN_URL).map_err(|e| e.to_string())?;
    let profile_dir = data_dir.join("botguard-profile");
    let _ = std::fs::create_dir_all(&profile_dir);

    let builder = WebviewBuilder::new(BOTGUARD_WEBVIEW_LABEL, WebviewUrl::External(parsed_url))
        .data_directory(profile_dir)
        .incognito(true)
        .initialization_script(mint_init_script)
        .on_navigation(move |nav_url| {
            if nav_url.host_str() == Some(RESULT_HOST) {
                let parsed = parse_callback_url(nav_url);
                match nav_url.path() {
                    "/mint" => {
                        if let Ok(mut slot) = mint_slot.lock() {
                            if let Some(tx) = slot.take() {
                                let _ = tx.send(parsed);
                            }
                        }
                    }
                    "/decipher" => {
                        if let Ok(mut slot) = dec_slot.lock() {
                            if let Some(tx) = slot.take() {
                                let _ = tx.send(parsed);
                            }
                        }
                    }
                    _ => {}
                }
                return false;
            }

            // Allow only YouTube's `/robots.txt` origin document (and blank initial frame).
            nav_url.as_str() == "about:blank"
                || (nav_url.scheme() == "https"
                    && nav_url.host_str() == Some("www.youtube.com")
                    && nav_url.path() == "/robots.txt")
        });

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

/// Parses `https://opentube.invalid/{mint|decipher}?data=<json>` into `Result<String, String>`.
pub fn parse_callback_url(url: &Url) -> Result<String, String> {
    let raw = url
        .query_pairs()
        .find(|(k, _)| k == "data")
        .map(|(_, v)| v.into_owned())
        .ok_or_else(|| "Missing callback data parameter".to_string())?;
    let payload: JsCallbackPayload =
        serde_json::from_str(&raw).map_err(|e| format!("Invalid callback JSON: {e}"))?;
    if payload.ok {
        payload
            .value
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| "Callback reported ok with empty value".to_string())
    } else {
        Err(payload
            .error
            .unwrap_or_else(|| "Unknown JS callback error".to_string()))
    }
}

/// Generates the `initialization_script` executed inside `https://www.youtube.com/robots.txt`
/// to run `ytAtN` + `att/get` + BotGuard VM + `GenerateIT` + `WebPoMinter.mint(video_id)`.
pub fn build_ytatn_mint_script(bootstrap: &WatchPageBootstrap, video_id: &str) -> String {
    let atn_raw = &bootstrap.initial_attestation_raw;
    let ytcfg_json =
        serde_json::to_string(&bootstrap.ytcfg).unwrap_or_else(|_| "{}".to_string());
    let ctx_json =
        serde_json::to_string(&bootstrap.innertube_context).unwrap_or_else(|_| "{}".to_string());
    let vid_json = serde_json::to_string(video_id).unwrap_or_else(|_| "\"\"".to_string());

    format!(
        r#"(function () {{
  if (location.hostname !== 'www.youtube.com' || location.pathname !== '/robots.txt') return;
  if (window.__otMintStarted) return;
  window.__otMintStarted = true;

  function report(path, payload) {{
    try {{
      window.location.href = 'https://{RESULT_HOST}' + path + '?data=' + encodeURIComponent(JSON.stringify(payload));
    }} catch (_) {{}}
  }}
  window.__otReport = report;

  async function runMint() {{
    try {{
      const initialAttestationData = ({atn_raw});
      const ytConfig = {ytcfg_json};
      const context = {ctx_json};
      const videoId = {vid_json};

      window.yt = {{ config_: ytConfig }};
      window.ytcfg = {{
        data_: ytConfig,
        get: (k, d) => (Object.prototype.hasOwnProperty.call(ytConfig, k) ? ytConfig[k] : d),
      }};

      let challengeData = initialAttestationData && initialAttestationData.R;
      if (typeof challengeData === 'string') {{
        try {{ challengeData = JSON.parse(challengeData); }} catch (_) {{}}
      }}
      let interpreterUrl =
        challengeData &&
        challengeData.bgChallenge &&
        challengeData.bgChallenge.interpreterUrl &&
        (challengeData.bgChallenge.interpreterUrl.privateDoNotAccessOrElseTrustedResourceUrlWrappedValue ||
          (typeof challengeData.bgChallenge.interpreterUrl === 'string'
            ? challengeData.bgChallenge.interpreterUrl
            : null));

      if (!interpreterUrl) {{
        const cr = await fetch('https://www.youtube.com/youtubei/v1/att/get?prettyPrint=false&alt=json', {{
          method: 'POST',
          headers: {{
            'Content-Type': 'application/json',
            'X-Goog-Visitor-Id': (context.client && context.client.visitorData) || '',
            'X-Youtube-Client-Version': (context.client && context.client.clientVersion) || '',
            'X-Youtube-Client-Name': '1',
          }},
          body: JSON.stringify({{
            engagementType: 'ENGAGEMENT_TYPE_UNBOUND',
            eacrToken: initialAttestationData && initialAttestationData.T,
            context,
          }}),
        }});
        challengeData = await cr.json();
        interpreterUrl =
          challengeData &&
          challengeData.bgChallenge &&
          challengeData.bgChallenge.interpreterUrl &&
          (challengeData.bgChallenge.interpreterUrl.privateDoNotAccessOrElseTrustedResourceUrlWrappedValue ||
            challengeData.bgChallenge.interpreterUrl);
      }}

      if (!interpreterUrl || typeof interpreterUrl !== 'string') {{
        throw new Error('Missing BotGuard interpreterUrl');
      }}
      if (interpreterUrl.startsWith('//')) {{
        interpreterUrl = 'https:' + interpreterUrl;
      }}

      await new Promise((resolve, reject) => {{
        const sc = document.createElement('script');
        sc.src = interpreterUrl;
        sc.async = true;
        sc.onload = resolve;
        sc.onerror = () => reject(new Error('Failed to load BotGuard interpreter script'));
        (document.head || document.documentElement).appendChild(sc);
      }});

      const vm = window[challengeData.bgChallenge.globalName];
      if (!vm || typeof vm.a !== 'function') {{
        throw new Error('BotGuard VM global not initialized');
      }}

      const asyncSnapshotFn = await new Promise((resolve, reject) => {{
        const t = setTimeout(() => reject(new Error('BotGuard load timeout')), 8000);
        try {{
          vm.a(
            challengeData.bgChallenge.program,
            (snapFn) => {{
              clearTimeout(t);
              resolve(snapFn);
            }},
            true,
            undefined,
            () => {{}},
            [[], []]
          );
        }} catch (err) {{
          clearTimeout(t);
          reject(err);
        }}
      }});

      const webPoSignalOutput = [];
      const bgResp = await new Promise((resolve, reject) => {{
        const t = setTimeout(() => reject(new Error('BotGuard snapshot timeout')), 8000);
        try {{
          asyncSnapshotFn(
            (resp) => {{
              clearTimeout(t);
              resolve(resp);
            }},
            [undefined, undefined, webPoSignalOutput, undefined]
          );
        }} catch (err) {{
          clearTimeout(t);
          reject(err);
        }}
      }});

      const itRes = await fetch('https://www.youtube.com/api/jnn/v1/GenerateIT', {{
        method: 'POST',
        headers: {{
          'content-type': 'application/json+protobuf',
          'x-goog-api-key': 'AIzaSyDyT5W0Jh49F30Pqqtyfdf7pDLFKLJoAnw',
          'x-user-agent': 'grpc-web-javascript/0.1',
        }},
        body: JSON.stringify(['O43z0dpjhgX20SCx4KAo', bgResp]),
      }});
      const itJson = await itRes.json();
      const integrityToken = Array.isArray(itJson) ? itJson[0] : null;
      if (!integrityToken || typeof integrityToken !== 'string') {{
        throw new Error('GenerateIT returned empty integrityToken');
      }}

      function b64ToU8(b64) {{
        const norm = b64.replace(/-/g, '+').replace(/_/g, '/');
        const pad = norm + '='.repeat((4 - (norm.length % 4)) % 4);
        const bin = atob(pad);
        const u8 = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) u8[i] = bin.charCodeAt(i);
        return u8;
      }}
      function u8ToWebSafeB64(u8) {{
        let bin = '';
        for (let i = 0; i < u8.length; i++) bin += String.fromCharCode(u8[i]);
        return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_');
      }}

      if (typeof webPoSignalOutput[0] !== 'function') {{
        throw new Error('WebPo minter function missing');
      }}
      const mintFn = await webPoSignalOutput[0](b64ToU8(integrityToken));
      const rawPot = await mintFn(new TextEncoder().encode(videoId));
      const potVideo = u8ToWebSafeB64(rawPot);
      report('/mint', {{ ok: true, value: potVideo }});
    }} catch (err) {{
      report('/mint', {{ ok: false, error: String(err && err.message ? err.message : err) }});
    }}
  }}

  if (document.readyState === 'loading') {{
    document.addEventListener('DOMContentLoaded', () => {{ void runMint(); }}, {{ once: true }});
  }} else {{
    void runMint();
  }}
}})();"#
    )
}

/// Generates the JS evaluated on the still-open `robots.txt` hidden WebView to run the patched
/// `player_es6` `window.__ot_nsig` transform and update `n` & `cver` on `sabr_url`.
pub fn build_nsig_decipher_script(
    patched_player_js: &str,
    sabr_url: &str,
    client_version: &str,
) -> String {
    let pjs_json = serde_json::to_string(patched_player_js).unwrap_or_else(|_| "\"\"".to_string());
    let url_json = serde_json::to_string(sabr_url).unwrap_or_else(|_| "\"\"".to_string());
    let cver_json = serde_json::to_string(client_version).unwrap_or_else(|_| "\"\"".to_string());

    format!(
        r#"(function () {{
  const report = window.__otReport || function (path, payload) {{
    window.location.href = 'https://{RESULT_HOST}' + path + '?data=' + encodeURIComponent(JSON.stringify(payload));
  }};
  try {{
    window._yt_player = window._yt_player || {{}};
    if (typeof window.__ot_nsig !== 'function') {{
      new Function({pjs_json})();
    }}
    if (typeof window.__ot_nsig !== 'function') {{
      throw new Error('window.__ot_nsig was not registered by player_es6');
    }}
    const rawUrl = {url_json};
    const obj = window.__ot_nsig(rawUrl);
    const proto = Object.getPrototypeOf(obj);
    for (const prop of Object.getOwnPropertyNames(proto)) {{
      if (prop === 'constructor' || prop === 'clone' || prop === 'set' || prop === 'get') continue;
      if (typeof obj[prop] === 'function') {{
        try {{ obj[prop](); }} catch (_) {{}}
      }}
    }}
    const u = new URL(rawUrl);
    const newN = typeof obj.get === 'function' ? obj.get('n') : null;
    if (newN) {{
      u.searchParams.set('n', decodeURIComponent(newN));
    }}
    const cver = {cver_json};
    if (cver) {{
      u.searchParams.set('cver', cver);
    }}
    report('/decipher', {{ ok: true, value: u.toString() }});
  }} catch (err) {{
    report('/decipher', {{ ok: false, error: String(err && err.message ? err.message : err) }});
  }}
}})();"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_ok_and_err_callback_urls() {
        let ok_url = Url::parse(
            "https://opentube.invalid/mint?data=%7B%22ok%22%3Atrue%2C%22value%22%3A%22pot_abc%22%7D",
        )
        .unwrap();
        assert_eq!(parse_callback_url(&ok_url).unwrap(), "pot_abc");

        let err_url = Url::parse(
            "https://opentube.invalid/decipher?data=%7B%22ok%22%3Afalse%2C%22error%22%3A%22boom%22%7D",
        )
        .unwrap();
        assert_eq!(parse_callback_url(&err_url).unwrap_err(), "boom");
    }

    #[test]
    fn mint_and_decipher_scripts_embed_inputs_safely() {
        let boot = WatchPageBootstrap {
            visitor_data: "Cgt123".into(),
            client_version: "2.20261216.00.00".into(),
            player_id: "0004de42".into(),
            ytcfg: json!({"EVENT_ID": "abc"}),
            innertube_context: json!({"client": {"visitorData": "Cgt123"}}),
            initial_attestation_raw: "{T:\"tok\",R:{}}".into(),
            storyboard: None,
        };
        let mint_js = build_ytatn_mint_script(&boot, "hvOp8MFwaik");
        assert!(mint_js.contains("hvOp8MFwaik"));
        assert!(mint_js.contains("GenerateIT"));
        assert!(mint_js.contains("https://opentube.invalid"));

        let dec_js = build_nsig_decipher_script(
            "window.__ot_nsig=()=>({get:()=>'xyz'});",
            "https://rr1.googlevideo.com/videoplayback?n=orig",
            "2.20261216.00.00",
        );
        assert!(dec_js.contains("window.__ot_nsig"));
        assert!(dec_js.contains("2.20261216.00.00"));
        assert!(dec_js.contains("/decipher"));
    }
}
