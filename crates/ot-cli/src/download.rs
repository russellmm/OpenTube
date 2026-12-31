//! Headless end-to-end YouTube video/audio download & clip subcommands for `ot-cli`.
//!
//! Exercises the exact same WEB SABR UMP + BotGuard PO-token + `player_es6` `n`-sig +
//! lossless FFmpeg muxing/clipping pipeline used by OpenTube desktop, using a temporary
//! headless Chromium/Edge `--remote-debugging-pipe` session for attestation.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use ot_account::cdp_pipe::CdpPageSession;
use ot_account::find_browser;
use ot_domain::{ClipRange, DownloadAudioOption, DownloadTarget, DownloadVideoOption};
use ot_download::{
    build_download_options, detect_ffmpeg, execute_download, resolve_unique_path,
    suggested_filename, ExecuteDownloadParams,
};
use ot_innertube::{
    prepare_player_es6_nsig, AccountCredentials, InnerTubeClient, WatchPageBootstrap,
};
use ot_sabr::{decode_base64_flex, RegisteredSession, SabrSessionConfig};

use crate::{default_data_dir, load_creds, parse_flag_value};

const ROBOTS_ORIGIN_URL: &str = "https://www.youtube.com/robots.txt";
const MINT_TIMEOUT: Duration = Duration::from_secs(18);
const DECIPHER_TIMEOUT: Duration = Duration::from_secs(10);

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

/// Extracts an 11-character YouTube video ID from a bare ID or full YouTube URL.
pub fn extract_video_id(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.len() == 11
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Ok(trimmed.to_string());
    }

    if let Some(pos) = trimmed.find("v=") {
        let candidate: String = trimmed[pos + 2..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if candidate.len() == 11 {
            return Ok(candidate);
        }
    }

    for marker in ["youtu.be/", "/shorts/", "/embed/", "/live/"] {
        if let Some(pos) = trimmed.find(marker) {
            let candidate: String = trimmed[pos + marker.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if candidate.len() == 11 {
                return Ok(candidate);
            }
        }
    }

    Err(format!(
        "Could not parse YouTube video ID from '{trimmed}'. Pass an 11-char video ID or YouTube URL."
    ))
}

/// Parses a timestamp like `138`, `2:18`, or `1:02:18` into whole seconds.
pub fn parse_timestamp_seconds(raw: &str) -> Result<u64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("Empty timestamp".into());
    }
    if !s.contains(':') {
        let secs = s
            .parse::<f64>()
            .map_err(|_| format!("Invalid timestamp '{s}' (expected seconds or MM:SS / HH:MM:SS)"))?;
        if !secs.is_finite() || secs < 0.0 {
            return Err(format!("Timestamp '{s}' must be non-negative"));
        }
        return Ok(secs.floor() as u64);
    }

    let parts: Vec<&str> = s.split(':').collect();
    match parts.as_slice() {
        [m, sec] => {
            let mv: u64 = m
                .parse()
                .map_err(|_| format!("Invalid minutes in timestamp '{s}'"))?;
            let sv: u64 = sec
                .parse()
                .map_err(|_| format!("Invalid seconds in timestamp '{s}'"))?;
            Ok(mv.saturating_mul(60).saturating_add(sv))
        }
        [h, m, sec] => {
            let hv: u64 = h
                .parse()
                .map_err(|_| format!("Invalid hours in timestamp '{s}'"))?;
            let mv: u64 = m
                .parse()
                .map_err(|_| format!("Invalid minutes in timestamp '{s}'"))?;
            let sv: u64 = sec
                .parse()
                .map_err(|_| format!("Invalid seconds in timestamp '{s}'"))?;
            Ok(hv
                .saturating_mul(3600)
                .saturating_add(mv.saturating_mul(60))
                .saturating_add(sv))
        }
        _ => Err(format!(
            "Invalid timestamp '{s}' (expected seconds, MM:SS, or HH:MM:SS)"
        )),
    }
}

pub async fn handle_download_or_clip(args: &[String], require_clip: bool) -> Result<(), String> {
    let raw_target = args
        .first()
        .ok_or_else(|| "Missing <video-id-or-url> argument".to_string())?;
    let video_id = extract_video_id(raw_target)?;

    let list_formats = has_flag(args, "--list-formats");
    let quality = parse_flag_value(args, "--quality").unwrap_or_else(|| "1080p".to_string());
    let bitrate_kbps: u16 = parse_flag_value(args, "--bitrate")
        .map(|v| {
            v.parse::<u16>()
                .map_err(|_| format!("Invalid --bitrate value '{v}'"))
        })
        .transpose()?
        .unwrap_or(192);
    let embed_metadata = !has_flag(args, "--no-metadata");
    let exact_cut = has_flag(args, "--exact-cut") || has_flag(args, "--exact");
    let custom_ffmpeg = parse_flag_value(args, "--ffmpeg").unwrap_or_default();
    let data_dir = parse_flag_value(args, "--data-dir")
        .map(PathBuf::from)
        .unwrap_or_else(default_data_dir);

    let clip_in_raw = parse_flag_value(args, "--in")
        .or_else(|| parse_flag_value(args, "--start"))
        .or_else(|| parse_flag_value(args, "--from"));
    let clip_out_raw = parse_flag_value(args, "--out-time")
        .or_else(|| parse_flag_value(args, "--end"))
        .or_else(|| parse_flag_value(args, "--to"));

    let clip: Option<ClipRange> = match (clip_in_raw, clip_out_raw) {
        (Some(s), Some(e)) => {
            let start_seconds = parse_timestamp_seconds(&s)?;
            let end_seconds = parse_timestamp_seconds(&e)?;
            if end_seconds <= start_seconds {
                return Err(format!(
                    "Clip end ({end_seconds}s) must be greater than clip start ({start_seconds}s)"
                ));
            }
            Some(ClipRange {
                start_seconds,
                end_seconds,
                exact_cut,
            })
        }
        (None, None) if !require_clip => None,
        _ => {
            return Err(
                "Clip requires both --in <time> (or --start) and --out-time <time> (or --end), e.g. --in 2:18 --out-time 2:35"
                    .to_string(),
            );
        }
    };

    let ffmpeg_status = detect_ffmpeg(&custom_ffmpeg, &data_dir);
    let ffmpeg_bin = if !list_formats {
        let Some(p) = ffmpeg_status.path else {
            return Err(
                "FFmpeg not found (checked --ffmpeg, exe dir, OpenTube tools dir, and PATH)."
                    .to_string(),
            );
        };
        println!(
            "FFmpeg: {} ({})",
            p,
            ffmpeg_status.version.as_deref().unwrap_or("detected")
        );
        Some(PathBuf::from(p))
    } else {
        None
    };

    let creds = load_creds(args);
    let client = InnerTubeClient::new().map_err(|e| e.to_string())?;

    println!("Resolving WEB SABR session for {video_id} via headless browser...");
    let session = resolve_headless_sabr_session(&client, &data_dir, &video_id, &creds).await?;

    println!(
        "Video: {} — {} ({}s, {} adaptive formats, SABR={})",
        session.title,
        session.author,
        session.duration_seconds,
        session.formats.len(),
        session.sabr.is_some()
    );

    if let Some(c) = clip {
        if session.duration_seconds > 0 && c.start_seconds as i64 >= session.duration_seconds {
            return Err(format!(
                "Clip start ({}s) is at or beyond video duration ({}s)",
                c.start_seconds, session.duration_seconds
            ));
        }
    }

    let (video_options, best_audio) =
        build_download_options(&session.formats, session.duration_seconds);
    if list_formats {
        println!("Available lossless video options:");
        for opt in &video_options {
            let size_mb = opt
                .estimated_bytes
                .map(|b| format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)))
                .unwrap_or_else(|| "unknown".into());
            let codecs = format!("{} + {}", opt.video_codec, opt.audio_codec);
            println!(
                "  {:<12} {:<4} {:<16} (v_itag={}, a_itag={}, ~{})",
                opt.label,
                opt.container.to_ascii_uppercase(),
                codecs,
                opt.video_itag,
                opt.audio_itag,
                size_mb
            );
        }
        if let Some(ref a) = best_audio {
            println!(
                "Audio-only MP3 option: source audio itag={} ({}, {}kbps)",
                a.audio_itag, a.audio_codec, a.bitrate_kbps
            );
        }
        return Ok(());
    }

    let (target, quality_tag, ext) = select_target(
        &video_options,
        best_audio.as_ref(),
        &quality,
        bitrate_kbps,
        embed_metadata,
    )?;

    let out_path = if let Some(explicit) = parse_flag_value(args, "--out") {
        PathBuf::from(explicit)
    } else {
        let dir = parse_flag_value(args, "--dir")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let suffix = match clip {
            Some(c) => format!("{quality_tag}_{}", format_clip_tag(c)),
            None => quality_tag.clone(),
        };
        let fname = suggested_filename(&session.title, Some(&suffix), &ext);
        resolve_unique_path(&dir, &fname)
    };

    if let Some(c) = clip {
        let mode_str = if c.exact_cut && matches!(target, DownloadTarget::Video { .. }) {
            "exact cut (re-encode)"
        } else {
            "lossless keyframe copy"
        };
        println!(
            "Clipping {} -> {} ({}s requested, {}) as {} -> {}",
            format_secs(c.start_seconds),
            format_secs(c.end_seconds),
            c.duration_seconds(),
            mode_str,
            quality_tag,
            out_path.display()
        );
    } else {
        println!("Downloading {} -> {}", quality_tag, out_path.display());
    }

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let mut last_print = Instant::now() - Duration::from_secs(5);
    let mut last_phase = String::new();

    let params = ExecuteDownloadParams {
        session: &session,
        target: &target,
        clip,
        title: &session.title,
        author: &session.author,
        thumbnail_url: session.thumbnail_url.as_deref(),
        output_path: &out_path,
        ffmpeg_bin: ffmpeg_bin.as_deref().unwrap_or_else(|| Path::new("ffmpeg")),
    };

    execute_download(&http, params, &cancel, |upd| {
        let now = Instant::now();
        if upd.phase_text != last_phase || now.duration_since(last_print) >= Duration::from_millis(750)
        {
            last_phase = upd.phase_text.clone();
            last_print = now;
            let got_mb = upd.bytes_downloaded as f64 / (1024.0 * 1024.0);
            let spd_mb = upd.speed_bps as f64 / (1024.0 * 1024.0);
            println!(
                "  [{:5.1}%] {} ({:.2} MB, {:.2} MB/s)",
                upd.percent, upd.phase_text, got_mb, spd_mb
            );
        }
    })
    .await
    .map_err(|e| e.to_string())?;

    let elapsed = started.elapsed().as_secs_f64();
    let file_size = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    println!(
        "Done in {:.1}s: {} ({:.2} MB)",
        elapsed,
        out_path.display(),
        file_size as f64 / (1024.0 * 1024.0)
    );

    if let Some(ff) = ffmpeg_bin.as_deref() {
        print_ffprobe_summary(ff, &out_path);
    }

    Ok(())
}

fn select_target(
    video_options: &[DownloadVideoOption],
    best_audio: Option<&DownloadAudioOption>,
    quality: &str,
    bitrate_kbps: u16,
    embed_metadata: bool,
) -> Result<(DownloadTarget, String, String), String> {
    let q = quality.trim().to_ascii_lowercase();
    if q == "mp3" || q == "audio" {
        let audio_itag = best_audio
            .map(|a| a.audio_itag)
            .ok_or_else(|| "No audio stream available for MP3 download".to_string())?;
        let tag = if bitrate_kbps == 0 {
            "MP3_V0".to_string()
        } else {
            format!("MP3_{bitrate_kbps}k")
        };
        return Ok((
            DownloadTarget::AudioMp3 {
                audio_itag,
                bitrate_kbps,
                embed_metadata,
            },
            tag,
            "mp3".to_string(),
        ));
    }

    if video_options.is_empty() {
        return Err("No downloadable video streams found for this video".to_string());
    }

    let chosen = if q == "best" || q == "max" {
        &video_options[0]
    } else {
        let target_h: Option<u32> = match q.as_str() {
            "4k" | "2160p" | "2160" => Some(2160),
            "2k" | "1440p" | "1440" => Some(1440),
            "1080p" | "1080" => Some(1080),
            "720p" | "720" => Some(720),
            "480p" | "480" => Some(480),
            "360p" | "360" => Some(360),
            "240p" | "240" => Some(240),
            "144p" | "144" => Some(144),
            _ => q.trim_end_matches('p').parse::<u32>().ok(),
        };

        if let Some(h) = target_h {
            video_options
                .iter()
                .find(|o| o.height == h)
                .or_else(|| video_options.iter().find(|o| o.height <= h))
                .unwrap_or(&video_options[0])
        } else {
            video_options
                .iter()
                .find(|o| o.label.to_ascii_lowercase().contains(&q))
                .unwrap_or(&video_options[0])
        }
    };

    let tag = format!("{}p", chosen.height);
    Ok((
        DownloadTarget::Video {
            video_itag: chosen.video_itag,
            audio_itag: chosen.audio_itag,
            container: chosen.container.clone(),
            label: chosen.label.clone(),
        },
        tag,
        chosen.container.clone(),
    ))
}

async fn resolve_headless_sabr_session(
    innertube: &InnerTubeClient,
    data_dir: &Path,
    video_id: &str,
    creds: &AccountCredentials,
) -> Result<RegisteredSession, String> {
    let browser = find_browser().ok_or_else(|| {
        "No Chromium-based browser (Edge, Chrome, Brave, Chromium) found for headless BotGuard attestation."
            .to_string()
    })?;

    let bootstrap = innertube
        .fetch_watch_page_bootstrap(video_id, creds)
        .await
        .map_err(|e| format!("Watch page bootstrap failed: {e}"))?;

    let player_js = load_or_fetch_player_es6(data_dir, innertube, &bootstrap.player_id).await?;
    let (sts, patched_pjs) = prepare_player_es6_nsig(&player_js)
        .ok_or_else(|| "Could not locate n-sig transform in player_es6 base.js".to_string())?;

    let temp_profile = tempfile::tempdir().map_err(|e| e.to_string())?;
    let profile_path = temp_profile.path().to_path_buf();
    let browser_exe = browser.clone();
    let mint_expr = build_cdp_mint_expr(&bootstrap, video_id);

    // Phase 1: launch headless browser on youtube.com/robots.txt (using native browser UA so
    // Sec-CH-UA and BotGuard fingerprints match) and mint BotGuard PO token.
    let (mut page, po_token) = tokio::task::spawn_blocking(move || -> Result<(CdpPageSession, String), String> {
        let mut page =
            CdpPageSession::open(&browser_exe, &profile_path, ROBOTS_ORIGIN_URL, None)
                .map_err(|e| format!("Headless browser open failed: {e}"))?;
        let token = page
            .eval_string(&mint_expr, MINT_TIMEOUT)
            .map_err(|e| format!("Headless BotGuard PO-token mint failed: {e}"))?;
        if token.trim().is_empty() {
            return Err("Headless BotGuard returned empty PO token".into());
        }
        Ok((page, token))
    })
    .await
    .map_err(|e| format!("Headless BotGuard task panicked: {e}"))??;

    // Phase 2: call WEB /youtubei/v1/player with matching bootstrap, sts, and po_token.
    let payload = innertube
        .watch_web_with_bootstrap(video_id, &bootstrap, sts, &po_token, creds)
        .await
        .map_err(|e| format!("WEB player call failed: {e}"))?;

    if payload.playability_status != "OK" {
        return Err(format!(
            "Video is not playable: {} ({:?})",
            payload.playability_status, payload.playability_reason
        ));
    }

    let sabr_url = payload
        .sabr
        .as_ref()
        .map(|s| s.server_abr_streaming_url.clone())
        .filter(|u| !u.is_empty())
        .ok_or_else(|| "WEB player response missing serverAbrStreamingUrl".to_string())?;

    // Phase 3: decipher the SABR URL's `n` parameter inside the same headless browser, then close it.
    let decipher_expr = build_cdp_nsig_expr(&patched_pjs, &sabr_url, &bootstrap.client_version);
    let deciphered_sabr_url = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let res = page
            .eval_string(&decipher_expr, DECIPHER_TIMEOUT)
            .map_err(|e| format!("Headless n-sig decipher failed: {e}"));
        drop(page);
        res
    })
    .await
    .map_err(|e| format!("Headless decipher task panicked: {e}"))??;

    let ust_bytes = payload
        .sabr
        .as_ref()
        .and_then(|s| s.ustreamer_config.as_deref())
        .and_then(decode_base64_flex);

    let sabr_config = SabrSessionConfig {
        server_abr_streaming_url: deciphered_sabr_url,
        ustreamer_config: ust_bytes,
        po_token: decode_base64_flex(&po_token),
        client_version: bootstrap.client_version,
        duration_seconds: payload.details.length_seconds,
        formats: payload.details.formats.clone(),
    };

    Ok(RegisteredSession {
        video_id: payload.details.video_id,
        title: payload.details.title,
        author: payload.details.author,
        thumbnail_url: payload.details.thumbnail_url,
        is_live: payload.details.is_live,
        is_upcoming: payload.details.is_upcoming,
        duration_seconds: payload.details.length_seconds,
        formats: payload.details.formats,
        captions: payload.details.captions,
        user_agent: if payload.stream_user_agent.is_empty() {
            innertube.user_agent().to_string()
        } else {
            payload.stream_user_agent
        },
        send_browser_headers: payload.send_browser_headers,
        cookie_header: creds.cookie_header.clone(),
        po_token: Some(po_token),
        sabr: Some(sabr_config),
    })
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

fn build_cdp_mint_expr(bootstrap: &WatchPageBootstrap, video_id: &str) -> String {
    let atn_raw = &bootstrap.initial_attestation_raw;
    let ytcfg_json = serde_json::to_string(&bootstrap.ytcfg).unwrap_or_else(|_| "{}".to_string());
    let ctx_json =
        serde_json::to_string(&bootstrap.innertube_context).unwrap_or_else(|_| "{}".to_string());
    let vid_json = serde_json::to_string(video_id).unwrap_or_else(|_| "\"\"".to_string());

    format!(
        r#"(async function () {{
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
  return u8ToWebSafeB64(rawPot);
}})()"#
    )
}

fn build_cdp_nsig_expr(patched_player_js: &str, sabr_url: &str, client_version: &str) -> String {
    let pjs_json = serde_json::to_string(patched_player_js).unwrap_or_else(|_| "\"\"".to_string());
    let url_json = serde_json::to_string(sabr_url).unwrap_or_else(|_| "\"\"".to_string());
    let cver_json = serde_json::to_string(client_version).unwrap_or_else(|_| "\"\"".to_string());

    format!(
        r#"(function () {{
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
  return u.toString();
}})()"#
    )
}

fn find_ffprobe_for(ffmpeg_bin: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let name = "ffprobe.exe";
    #[cfg(not(windows))]
    let name = "ffprobe";

    if let Some(dir) = ffmpeg_bin.parent() {
        let sibling = dir.join(name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn print_ffprobe_summary(ffmpeg_bin: &Path, media_path: &Path) {
    let Some(ffprobe) = find_ffprobe_for(ffmpeg_bin) else {
        return;
    };

    let out = Command::new(&ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=start_time,duration:stream=index,codec_type,codec_name,width,height,sample_rate,start_time,duration,nb_frames",
            "-of",
            "json",
        ])
        .arg(media_path)
        .output();

    let Ok(out) = out else { return };
    if !out.status.success() {
        return;
    }
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return;
    };

    println!("FFprobe verification:");
    if let Some(fmt) = json.get("format") {
        println!(
            "  Container: start_time={}s | duration={}s",
            fmt.get("start_time").and_then(|v| v.as_str()).unwrap_or("?"),
            fmt.get("duration").and_then(|v| v.as_str()).unwrap_or("?")
        );
    }

    let mut has_video = false;
    let mut video_dur: Option<f64> = None;
    let mut audio_dur: Option<f64> = None;

    if let Some(streams) = json.get("streams").and_then(|v| v.as_array()) {
        for s in streams {
            let stype = s.get("codec_type").and_then(|v| v.as_str()).unwrap_or("?");
            let codec = s.get("codec_name").and_then(|v| v.as_str()).unwrap_or("?");
            let st = s.get("start_time").and_then(|v| v.as_str()).unwrap_or("?");
            let dur = s.get("duration").and_then(|v| v.as_str()).unwrap_or("?");
            let frames = s.get("nb_frames").and_then(|v| v.as_str()).unwrap_or("N/A");
            if stype == "video" {
                has_video = true;
                video_dur = dur.parse::<f64>().ok();
                let w = s.get("width").and_then(|v| v.as_u64()).unwrap_or(0);
                let h = s.get("height").and_then(|v| v.as_u64()).unwrap_or(0);
                println!(
                    "  Video:     {codec} {w}x{h} | start={st}s | duration={dur}s | frames={frames}"
                );
            } else if stype == "audio" {
                audio_dur = dur.parse::<f64>().ok();
                let sr = s.get("sample_rate").and_then(|v| v.as_str()).unwrap_or("?");
                println!("  Audio:     {codec} {sr}Hz | start={st}s | duration={dur}s");
            }
        }
    }

    if let (Some(vd), Some(ad)) = (video_dur, audio_dur) {
        println!("  A/V delta: {:.1} ms", (ad - vd) * 1000.0);
    }

    if has_video {
        if let Ok(pkt) = Command::new(&ffprobe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-read_intervals",
                "%+#1",
                "-show_entries",
                "packet=pts_time,dts_time,flags",
                "-of",
                "csv=p=0",
            ])
            .arg(media_path)
            .output()
        {
            if pkt.status.success() {
                if let Some(first_line) = String::from_utf8_lossy(&pkt.stdout).lines().next() {
                    let is_kf = first_line.contains('K');
                    println!(
                        "  Packet 0:  {} (IDR keyframe={})",
                        first_line.trim(),
                        is_kf
                    );
                }
            }
        }
    }
}

fn format_clip_tag(c: ClipRange) -> String {
    fn part(total: u64) -> String {
        let h = total / 3600;
        let m = (total % 3600) / 60;
        let s = total % 60;
        if h > 0 {
            format!("{h:02}h{m:02}m{s:02}s")
        } else {
            format!("{m:02}m{s:02}s")
        }
    }
    format!("{}-{}", part(c.start_seconds), part(c.end_seconds))
}

fn format_secs(total: u64) -> String {
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_video_ids_from_raw_and_urls() {
        assert_eq!(extract_video_id("dQw4w9WgXcQ").unwrap(), "dQw4w9WgXcQ");
        assert_eq!(
            extract_video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s").unwrap(),
            "dQw4w9WgXcQ"
        );
        assert_eq!(
            extract_video_id("https://youtu.be/dQw4w9WgXcQ?si=abc").unwrap(),
            "dQw4w9WgXcQ"
        );
        assert_eq!(
            extract_video_id("https://www.youtube.com/shorts/dQw4w9WgXcQ").unwrap(),
            "dQw4w9WgXcQ"
        );
        assert!(extract_video_id("not-valid").is_err());
    }

    #[test]
    fn parses_timestamps_in_seconds_mmss_and_hhmmss() {
        assert_eq!(parse_timestamp_seconds("138").unwrap(), 138);
        assert_eq!(parse_timestamp_seconds("2:18").unwrap(), 138);
        assert_eq!(parse_timestamp_seconds("02:35").unwrap(), 155);
        assert_eq!(parse_timestamp_seconds("1:02:18").unwrap(), 3738);
        assert!(parse_timestamp_seconds("-5").is_err());
        assert!(parse_timestamp_seconds("bad").is_err());
    }
}
