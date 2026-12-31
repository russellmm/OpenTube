//! FFmpeg discovery, one-click installation into OpenTube's tools directory,
//! lossless video+audio muxing (`-c copy`), and MP3 encoding with ID3 + album art.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use ot_domain::{ClipRange, FfmpegStatus};

use crate::error::{DownloadError, Result};

#[cfg(windows)]
const FFMPEG_BIN_NAME: &str = "ffmpeg.exe";
#[cfg(not(windows))]
const FFMPEG_BIN_NAME: &str = "ffmpeg";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn apply_no_window_std(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

fn apply_no_window_tokio(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// Canonical OpenTube-managed FFmpeg binary path inside `data_dir/tools/`.
pub fn app_ffmpeg_path(data_dir: &Path) -> PathBuf {
    data_dir.join("tools").join(FFMPEG_BIN_NAME)
}

/// Probes `bin -version` and returns the first line (e.g. `ffmpeg version 7.1 ...`) on success.
pub fn probe_ffmpeg_version(bin: &Path) -> Option<String> {
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    apply_no_window_std(&mut cmd);

    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next()?.trim();
    if first.is_empty() {
        None
    } else {
        Some(first.to_string())
    }
}

fn find_in_system_path() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(FFMPEG_BIN_NAME);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Checks for FFmpeg in priority order:
/// 1. Custom path from Settings
/// 2. Next to the OpenTube executable (`<exe_dir>/ffmpeg` or `<exe_dir>/tools/ffmpeg`)
/// 3. OpenTube app data tools folder (`<data_dir>/tools/ffmpeg`)
/// 4. System `PATH`
pub fn detect_ffmpeg(custom_path: &str, data_dir: &Path) -> FfmpegStatus {
    let custom = custom_path.trim();
    if !custom.is_empty() {
        let p = PathBuf::from(custom);
        if let Some(ver) = probe_ffmpeg_version(&p) {
            return FfmpegStatus {
                available: true,
                path: Some(p.to_string_lossy().into_owned()),
                source: "custom".to_string(),
                version: Some(ver),
                installing: false,
                install_progress: None,
            };
        }
    }

    // Check beside the running executable (portable bundle support)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            for candidate in [
                exe_dir.join(FFMPEG_BIN_NAME),
                exe_dir.join("tools").join(FFMPEG_BIN_NAME),
            ] {
                if candidate.is_file() {
                    if let Some(ver) = probe_ffmpeg_version(&candidate) {
                        return FfmpegStatus {
                            available: true,
                            path: Some(candidate.to_string_lossy().into_owned()),
                            source: "app".to_string(),
                            version: Some(ver),
                            installing: false,
                            install_progress: None,
                        };
                    }
                }
            }
        }
    }

    // Check OpenTube's managed tools directory (<data_dir>/tools/ffmpeg)
    let app_bin = app_ffmpeg_path(data_dir);
    if app_bin.is_file() {
        if let Some(ver) = probe_ffmpeg_version(&app_bin) {
            return FfmpegStatus {
                available: true,
                path: Some(app_bin.to_string_lossy().into_owned()),
                source: "app".to_string(),
                version: Some(ver),
                installing: false,
                install_progress: None,
            };
        }
    }

    // Check system PATH
    if let Some(sys_bin) = find_in_system_path() {
        if let Some(ver) = probe_ffmpeg_version(&sys_bin) {
            return FfmpegStatus {
                available: true,
                path: Some(sys_bin.to_string_lossy().into_owned()),
                source: "system".to_string(),
                version: Some(ver),
                installing: false,
                install_progress: None,
            };
        }
    }

    FfmpegStatus {
        available: false,
        path: None,
        source: "missing".to_string(),
        version: None,
        installing: false,
        install_progress: None,
    }
}

fn find_file_recursive(dir: &Path, filename: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(filename))
            {
                return Some(path);
            }
        } else if path.is_dir() {
            if let Some(found) = find_file_recursive(&path, filename) {
                return Some(found);
            }
        }
    }
    None
}

/// Downloads and installs a static FFmpeg build into `<data_dir>/tools/` so OpenTube
/// can mux MP4/MKV and convert MP3 without requiring a separate system install.
pub async fn install_ffmpeg_into_app<F>(
    http: &reqwest::Client,
    data_dir: &Path,
    mut on_status: F,
) -> Result<FfmpegStatus>
where
    F: FnMut(String),
{
    #[cfg(windows)]
    let urls: &[(&str, &str)] = &[
        (
            "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip",
            "ffmpeg.zip",
        ),
        (
            "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip",
            "ffmpeg.zip",
        ),
    ];

    #[cfg(not(windows))]
    let urls: &[(&str, &str)] = &[
        (
            "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-linux64-gpl.tar.xz",
            "ffmpeg.tar.xz",
        ),
        (
            "https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-amd64-static.tar.xz",
            "ffmpeg.tar.xz",
        ),
    ];

    let work_dir = tempfile::tempdir()?;
    let mut downloaded_archive: Option<PathBuf> = None;
    let mut last_err: Option<String> = None;

    for (url, fname) in urls {
        on_status("Downloading FFmpeg...".to_string());
        let archive_path = work_dir.path().join(fname);
        match download_archive_with_progress(http, url, &archive_path, &mut on_status).await {
            Ok(()) => {
                downloaded_archive = Some(archive_path);
                break;
            }
            Err(e) => {
                last_err = Some(e.to_string());
            }
        }
    }

    let Some(archive_path) = downloaded_archive else {
        return Err(DownloadError::FfmpegFailed(format!(
            "Could not download FFmpeg archive: {}",
            last_err.unwrap_or_else(|| "unknown error".into())
        )));
    };

    on_status("Extracting FFmpeg...".to_string());
    let extract_dir = work_dir.path().join("extracted");
    std::fs::create_dir_all(&extract_dir)?;

    extract_archive(&archive_path, &extract_dir).await?;

    let extracted_bin = find_file_recursive(&extract_dir, FFMPEG_BIN_NAME).ok_or_else(|| {
        DownloadError::FfmpegFailed(format!(
            "Downloaded archive did not contain {FFMPEG_BIN_NAME}"
        ))
    })?;

    on_status("Installing FFmpeg into OpenTube...".to_string());
    let dest = app_ffmpeg_path(data_dir);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let tmp_dest = dest.with_extension("installing");
    std::fs::copy(&extracted_bin, &tmp_dest)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&tmp_dest, perms)?;
    }

    if dest.exists() {
        let _ = std::fs::remove_file(&dest);
    }
    std::fs::rename(&tmp_dest, &dest)?;

    on_status("Verifying FFmpeg...".to_string());
    let ver = probe_ffmpeg_version(&dest).ok_or_else(|| {
        DownloadError::FfmpegFailed("Installed FFmpeg binary failed verification".into())
    })?;

    Ok(FfmpegStatus {
        available: true,
        path: Some(dest.to_string_lossy().into_owned()),
        source: "app".to_string(),
        version: Some(ver),
        installing: false,
        install_progress: None,
    })
}

async fn download_archive_with_progress<F>(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    on_status: &mut F,
) -> Result<()>
where
    F: FnMut(String),
{
    let mut resp = http
        .get(url)
        .header(reqwest::header::USER_AGENT, "OpenTube/0.1")
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(DownloadError::FfmpegFailed(format!(
            "FFmpeg download returned HTTP {}",
            resp.status()
        )));
    }
    let total = resp.content_length();
    let mut file = std::fs::File::create(dest)?;
    let mut received = 0u64;
    let mut last_pct = 999u32;

    while let Some(chunk) = resp.chunk().await? {
        file.write_all(&chunk)?;
        received = received.saturating_add(chunk.len() as u64);
        if let Some(tot) = total.filter(|&t| t > 0) {
            let pct = ((received as f64 / tot as f64) * 100.0).round() as u32;
            if pct != last_pct && (pct.is_multiple_of(2) || pct >= 100) {
                last_pct = pct;
                let got_mb = received as f64 / (1024.0 * 1024.0);
                let tot_mb = tot as f64 / (1024.0 * 1024.0);
                on_status(format!(
                    "Downloading FFmpeg... {pct}% ({got_mb:.1} / {tot_mb:.1} MB)"
                ));
            }
        }
    }
    file.flush()?;
    Ok(())
}

async fn extract_archive(archive: &Path, dest: &Path) -> Result<()> {
    let mut cmd = Command::new("tar");
    cmd.arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    apply_no_window_tokio(&mut cmd);

    let out = cmd.output().await;
    if let Ok(o) = &out {
        if o.status.success() {
            return Ok(());
        }
    }

    #[cfg(windows)]
    {
        let mut ps = Command::new("powershell");
        ps.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                archive.to_string_lossy().replace('\'', "''"),
                dest.to_string_lossy().replace('\'', "''"),
            ),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        apply_no_window_tokio(&mut ps);
        let ps_out = ps.output().await?;
        if ps_out.status.success() {
            return Ok(());
        }
        Err(DownloadError::FfmpegFailed(
            String::from_utf8_lossy(&ps_out.stderr).trim().to_string(),
        ))
    }

    #[cfg(not(windows))]
    {
        let msg = match out {
            Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
            Err(e) => e.to_string(),
        };
        Err(DownloadError::FfmpegFailed(format!(
            "Failed to extract FFmpeg archive: {msg}"
        )))
    }
}

/// Muxes a video stream and audio stream into `.mp4` or `.mkv`.
///
/// By default (full downloads and clips with `exact_cut == false`), uses lossless stream copy
/// (`-c copy`, zero video or audio re-encoding).
///
/// When `clip` is provided, uses a 2-step pipeline:
/// 1. Muxes the downloaded SABR clip window into a temp `.mp4`/`.mkv` preserving original
///    timestamps (`-copyts -c copy`), which builds a clean keyframe seek index and preserves
///    exact sub-millisecond timebases.
/// 2. Cuts using `-seek_timestamp 1 -ss <start>` before `-i <window>`:
///    - If `clip.exact_cut == false` (default): `-to <end> -c copy -avoid_negative_ts make_zero`
///      (lossless StreamCut-style keyframe seek, frame 0 is the IDR keyframe at/before Mark In).
///    - If `clip.exact_cut == true` (opt-in override): decodes from the preceding keyframe and
///      re-encodes with `libx264` (CRF 18, `fast`) + `aac` (192k) for `-t <duration>` so the clip
///      begins and ends at the exact Mark In / Mark Out points, emitting live progress via `on_percent`.
#[allow(clippy::too_many_arguments)]
pub async fn mux_video_and_audio<F>(
    ffmpeg_bin: &Path,
    video_path: &Path,
    audio_path: &Path,
    output_path: &Path,
    container: &str,
    title: &str,
    author: &str,
    clip: Option<ClipRange>,
    cancel: &AtomicBool,
    mut on_percent: F,
) -> Result<()>
where
    F: FnMut(f32),
{
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }

    let ext = if container.eq_ignore_ascii_case("mkv") {
        "mkv"
    } else {
        "mp4"
    };
    let parent = output_path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let tmp_output = parent.join(format!(".opentube_mux_{}.{ext}", uuid::Uuid::new_v4()));

    if let Some(c) = clip {
        // Step A: Losslessly mux the clipped SABR window into a seekable temp file preserving PTS.
        let win_dir = video_path.parent().unwrap_or(parent);
        let tmp_window = win_dir.join(format!(".opentube_win_{}.{ext}", uuid::Uuid::new_v4()));

        let mut win_cmd = Command::new(ffmpeg_bin);
        win_cmd
            .args(["-y", "-hide_banner", "-loglevel", "error", "-copyts"])
            .arg("-i")
            .arg(video_path)
            .arg("-i")
            .arg(audio_path)
            .args(["-map", "0:v:0", "-map", "1:a:0", "-c", "copy"]);
        if ext == "mp4" {
            win_cmd.args(["-movflags", "+faststart"]);
        }
        win_cmd
            .arg(&tmp_window)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        apply_no_window_tokio(&mut win_cmd);

        let mut win_child = win_cmd.spawn()?;
        match wait_child_cancellable(&mut win_child, cancel).await {
            Ok(Ok(())) => {}
            Ok(Err(stderr_msg)) => {
                let _ = std::fs::remove_file(&tmp_window);
                return Err(DownloadError::FfmpegFailed(stderr_msg));
            }
            Err(cancel_err) => {
                let _ = std::fs::remove_file(&tmp_window);
                return Err(cancel_err);
            }
        }

        // Step B: Cut from the preserved original timeline (`-seek_timestamp 1` ensures `-ss` is
        // interpreted against `tmp_window`'s absolute timestamps rather than adding `start_time`).
        let mut cut_cmd = Command::new(ffmpeg_bin);
        cut_cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
        if c.exact_cut {
            cut_cmd
                .args(["-progress", "pipe:1", "-seek_timestamp", "1"])
                .arg("-ss")
                .arg(c.start_seconds.to_string())
                .arg("-i")
                .arg(&tmp_window)
                .arg("-t")
                .arg(c.duration_seconds().max(1).to_string())
                .args([
                    "-map",
                    "0:v:0",
                    "-map",
                    "0:a:0",
                    "-vf",
                    "scale=trunc(iw/2)*2:trunc(ih/2)*2",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "fast",
                    "-crf",
                    "18",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "192k",
                ]);
        } else {
            cut_cmd
                .args(["-seek_timestamp", "1"])
                .arg("-ss")
                .arg(c.start_seconds.to_string())
                .arg("-to")
                .arg(c.end_seconds.to_string())
                .arg("-i")
                .arg(&tmp_window)
                .args([
                    "-map",
                    "0:v:0",
                    "-map",
                    "0:a:0",
                    "-c",
                    "copy",
                    "-avoid_negative_ts",
                    "make_zero",
                ]);
        }
        if !title.trim().is_empty() {
            cut_cmd
                .arg("-metadata")
                .arg(format!("title={}", title.trim()));
        }
        if !author.trim().is_empty() {
            cut_cmd
                .arg("-metadata")
                .arg(format!("artist={}", author.trim()));
        }
        if ext == "mp4" {
            cut_cmd.args(["-movflags", "+faststart"]);
        }
        cut_cmd
            .arg(&tmp_output)
            .stdin(Stdio::null())
            .stdout(if c.exact_cut {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::piped());
        apply_no_window_tokio(&mut cut_cmd);

        let cut_res = if c.exact_cut {
            let cut_child = cut_cmd.spawn()?;
            wait_child_with_progress(
                cut_child,
                c.duration_seconds().max(1) as f64,
                cancel,
                &mut on_percent,
            )
            .await
        } else {
            let mut cut_child = cut_cmd.spawn()?;
            wait_child_cancellable(&mut cut_child, cancel).await
        };
        let _ = std::fs::remove_file(&tmp_window);
        return match cut_res {
            Ok(Ok(())) => {
                if output_path.exists() {
                    let _ = std::fs::remove_file(output_path);
                }
                std::fs::rename(&tmp_output, output_path)?;
                if c.exact_cut {
                    on_percent(100.0);
                }
                Ok(())
            }
            Ok(Err(stderr_msg)) => {
                let _ = std::fs::remove_file(&tmp_output);
                Err(DownloadError::FfmpegFailed(stderr_msg))
            }
            Err(cancel_err) => {
                let _ = std::fs::remove_file(&tmp_output);
                Err(cancel_err)
            }
        };
    }

    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"])
        .arg("-i")
        .arg(video_path)
        .arg("-i")
        .arg(audio_path)
        .args(["-map", "0:v:0", "-map", "1:a:0", "-c", "copy"]);

    if !title.trim().is_empty() {
        cmd.arg("-metadata").arg(format!("title={}", title.trim()));
    }
    if !author.trim().is_empty() {
        cmd.arg("-metadata")
            .arg(format!("artist={}", author.trim()));
    }
    if ext == "mp4" {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(&tmp_output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    apply_no_window_tokio(&mut cmd);

    let mut child = cmd.spawn()?;
    let res = wait_child_cancellable(&mut child, cancel).await;
    match res {
        Ok(Ok(())) => {
            if output_path.exists() {
                let _ = std::fs::remove_file(output_path);
            }
            std::fs::rename(&tmp_output, output_path)?;
            Ok(())
        }
        Ok(Err(stderr_msg)) => {
            let _ = std::fs::remove_file(&tmp_output);
            Err(DownloadError::FfmpegFailed(stderr_msg))
        }
        Err(cancel_err) => {
            let _ = std::fs::remove_file(&tmp_output);
            Err(cancel_err)
        }
    }
}

/// Clips a single pre-muxed input stream.
///
/// Uses lossless keyframe stream copy (`-c copy`) by default, or re-encodes with H.264/AAC
/// for frame-accurate start/end boundaries when `clip.exact_cut` is enabled.
#[allow(clippy::too_many_arguments)]
pub async fn clip_single_stream<F>(
    ffmpeg_bin: &Path,
    input_path: &Path,
    output_path: &Path,
    container: &str,
    title: &str,
    author: &str,
    clip: ClipRange,
    cancel: &AtomicBool,
    mut on_percent: F,
) -> Result<()>
where
    F: FnMut(f32),
{
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }

    let ext = if container.eq_ignore_ascii_case("mkv") {
        "mkv"
    } else {
        "mp4"
    };
    let parent = output_path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let tmp_output = parent.join(format!(".opentube_clip_{}.{ext}", uuid::Uuid::new_v4()));

    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
    if clip.exact_cut {
        cmd.args(["-progress", "pipe:1", "-seek_timestamp", "1"])
            .arg("-ss")
            .arg(clip.start_seconds.to_string())
            .arg("-i")
            .arg(input_path)
            .arg("-t")
            .arg(clip.duration_seconds().max(1).to_string())
            .args([
                "-vf",
                "scale=trunc(iw/2)*2:trunc(ih/2)*2",
                "-c:v",
                "libx264",
                "-preset",
                "fast",
                "-crf",
                "18",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-b:a",
                "192k",
            ]);
    } else {
        cmd.args(["-seek_timestamp", "1"])
            .arg("-ss")
            .arg(clip.start_seconds.to_string())
            .arg("-to")
            .arg(clip.end_seconds.to_string())
            .arg("-i")
            .arg(input_path)
            .args(["-c", "copy", "-avoid_negative_ts", "make_zero"]);
    }

    if !title.trim().is_empty() {
        cmd.arg("-metadata").arg(format!("title={}", title.trim()));
    }
    if !author.trim().is_empty() {
        cmd.arg("-metadata")
            .arg(format!("artist={}", author.trim()));
    }
    if ext == "mp4" {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(&tmp_output)
        .stdin(Stdio::null())
        .stdout(if clip.exact_cut {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped());
    apply_no_window_tokio(&mut cmd);

    let res = if clip.exact_cut {
        let child = cmd.spawn()?;
        wait_child_with_progress(
            child,
            clip.duration_seconds().max(1) as f64,
            cancel,
            &mut on_percent,
        )
        .await
    } else {
        let mut child = cmd.spawn()?;
        wait_child_cancellable(&mut child, cancel).await
    };
    match res {
        Ok(Ok(())) => {
            if output_path.exists() {
                let _ = std::fs::remove_file(output_path);
            }
            std::fs::rename(&tmp_output, output_path)?;
            if clip.exact_cut {
                on_percent(100.0);
            }
            Ok(())
        }
        Ok(Err(stderr_msg)) => {
            let _ = std::fs::remove_file(&tmp_output);
            Err(DownloadError::FfmpegFailed(stderr_msg))
        }
        Err(cancel_err) => {
            let _ = std::fs::remove_file(&tmp_output);
            Err(cancel_err)
        }
    }
}

/// Converts an audio stream to `.mp3` with optional ID3 metadata, embedded cover art thumbnail,
/// and optional exact-second `clip` trimming via `atrim` (preserving attached cover art).
#[allow(clippy::too_many_arguments)]
pub async fn convert_audio_to_mp3<F>(
    ffmpeg_bin: &Path,
    audio_path: &Path,
    cover_art_path: Option<&Path>,
    output_path: &Path,
    bitrate_kbps: u16,
    embed_metadata: bool,
    title: &str,
    author: &str,
    duration_seconds: i64,
    clip: Option<ClipRange>,
    cancel: &AtomicBool,
    mut on_percent: F,
) -> Result<()>
where
    F: FnMut(f32),
{
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }

    let parent = output_path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let tmp_output = parent.join(format!(".opentube_mp3_{}.mp3", uuid::Uuid::new_v4()));

    let mut cmd = Command::new(ffmpeg_bin);
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-progress",
        "pipe:1",
    ]);
    if clip.is_some() {
        cmd.arg("-copyts");
    }
    cmd.arg("-i").arg(audio_path);

    let has_cover = embed_metadata && cover_art_path.is_some_and(|p| p.is_file());
    if let Some(cover) = cover_art_path.filter(|_| has_cover) {
        cmd.arg("-i").arg(cover);
        cmd.args(["-map", "0:a:0", "-map", "1:v:0"]);
    } else {
        cmd.arg("-vn");
    }

    if let Some(c) = clip {
        cmd.arg("-af").arg(format!(
            "atrim=start={}:end={},asetpts=PTS-STARTPTS",
            c.start_seconds, c.end_seconds
        ));
    }

    cmd.args(["-c:a", "libmp3lame"]);
    if bitrate_kbps == 0 {
        cmd.args(["-q:a", "0"]);
    } else {
        let clamped = bitrate_kbps.clamp(64, 320);
        cmd.args(["-b:a", &format!("{clamped}k")]);
    }

    if has_cover {
        cmd.args([
            "-c:v",
            "mjpeg",
            "-id3v2_version",
            "3",
            "-metadata:s:v",
            "title=Album cover",
            "-metadata:s:v",
            "comment=Cover (front)",
            "-disposition:v:0",
            "attached_pic",
        ]);
    } else if embed_metadata {
        cmd.args(["-id3v2_version", "3"]);
    }

    if embed_metadata {
        if !title.trim().is_empty() {
            cmd.arg("-metadata").arg(format!("title={}", title.trim()));
        }
        if !author.trim().is_empty() {
            cmd.arg("-metadata")
                .arg(format!("artist={}", author.trim()));
        }
    }

    cmd.arg(&tmp_output)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window_tokio(&mut cmd);

    let child = cmd.spawn()?;
    let expected_secs = clip
        .map(|c| c.duration_seconds().max(1) as f64)
        .unwrap_or_else(|| duration_seconds.max(1) as f64);

    match wait_child_with_progress(child, expected_secs, cancel, &mut on_percent).await {
        Ok(Ok(())) => {
            if output_path.exists() {
                let _ = std::fs::remove_file(output_path);
            }
            std::fs::rename(&tmp_output, output_path)?;
            on_percent(100.0);
            Ok(())
        }
        Ok(Err(stderr_msg)) => {
            let _ = std::fs::remove_file(&tmp_output);
            Err(DownloadError::FfmpegFailed(stderr_msg))
        }
        Err(cancel_err) => {
            let _ = std::fs::remove_file(&tmp_output);
            Err(cancel_err)
        }
    }
}

async fn wait_child_with_progress<F>(
    mut child: tokio::process::Child,
    expected_secs: f64,
    cancel: &AtomicBool,
    on_percent: &mut F,
) -> Result<std::result::Result<(), String>>
where
    F: FnMut(f32),
{
    let stdout = child.stdout.take();
    let total_us = expected_secs.max(1.0) * 1_000_000.0;

    if let Some(out_stream) = stdout {
        let mut lines = BufReader::new(out_stream).lines();
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(DownloadError::Cancelled);
            }
            match tokio::time::timeout(Duration::from_millis(150), lines.next_line()).await {
                Ok(Ok(Some(line))) => {
                    if let Some(val) = line
                        .strip_prefix("out_time_us=")
                        .or_else(|| line.strip_prefix("out_time_ms="))
                    {
                        if let Ok(us) = val.trim().parse::<f64>() {
                            let pct = ((us / total_us) * 100.0).clamp(0.0, 99.0) as f32;
                            on_percent(pct);
                        }
                    } else if line.trim() == "progress=end" {
                        on_percent(100.0);
                    }
                }
                Ok(Ok(None)) => break,
                Ok(Err(_)) => break,
                Err(_) => continue,
            }
        }
    }

    let output = child.wait_with_output().await?;
    if !output.status.success() {
        let err_msg = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Ok(Err(if err_msg.is_empty() {
            format!("FFmpeg exited with status {}", output.status)
        } else {
            err_msg
        }));
    }
    Ok(Ok(()))
}

async fn wait_child_cancellable(
    child: &mut tokio::process::Child,
    cancel: &AtomicBool,
) -> Result<std::result::Result<(), String>> {
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(DownloadError::Cancelled);
        }
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(Ok(()));
            }
            let mut err_buf = Vec::new();
            if let Some(mut stderr) = child.stderr.take() {
                use tokio::io::AsyncReadExt;
                let _ = stderr.read_to_end(&mut err_buf).await;
            }
            let msg = String::from_utf8_lossy(&err_buf).trim().to_string();
            return Ok(Err(if msg.is_empty() {
                format!("FFmpeg exited with status {status}")
            } else {
                msg
            }));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Fetches a YouTube video thumbnail for MP3 album art embedding (best-effort).
pub async fn fetch_cover_art(
    http: &reqwest::Client,
    video_id: &str,
    thumbnail_url: Option<&str>,
    dest: &Path,
) -> bool {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(url) = thumbnail_url.filter(|u| !u.trim().is_empty()) {
        candidates.push(url.trim().to_string());
    }
    candidates.push(format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg"));
    candidates.push(format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg"));

    for url in candidates {
        let Ok(resp) = http.get(&url).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(bytes) = resp.bytes().await else {
            continue;
        };
        if bytes.len() > 256 && std::fs::write(dest, &bytes).is_ok() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_range_defaults_to_lossless_keyframe_copy() {
        let parsed: ClipRange =
            serde_json::from_str(r#"{"startSeconds":10,"endSeconds":25}"#).expect("parse clip");
        assert_eq!(parsed.start_seconds, 10);
        assert_eq!(parsed.end_seconds, 25);
        assert!(!parsed.exact_cut);

        let exact: ClipRange = serde_json::from_str(
            r#"{"startSeconds":10,"endSeconds":25,"exactCut":true}"#,
        )
        .expect("parse exact clip");
        assert!(exact.exact_cut);
    }

    #[tokio::test]
    async fn lossless_vs_exact_cut_clip_behavior() {
        let Some(ffmpeg_bin) = find_in_system_path() else {
            return;
        };
        #[cfg(windows)]
        let ffprobe_name = "ffprobe.exe";
        #[cfg(not(windows))]
        let ffprobe_name = "ffprobe";
        let Some(ffprobe_bin) = ffmpeg_bin
            .parent()
            .map(|d| d.join(ffprobe_name))
            .filter(|p| p.is_file())
        else {
            return;
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let vid_in = dir.path().join("video_win.mp4");
        let aud_in = dir.path().join("audio_win.m4a");
        let muxed_in = dir.path().join("muxed_win.mp4");

        // Build synthetic 20s video (keyframes every 5s: 100, 105, 110, 115) & audio shifted to +100s PTS.
        let mut gen_v = std::process::Command::new(&ffmpeg_bin);
        gen_v
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=20:size=160x90:rate=30,setpts=PTS+100/TB",
                "-c:v",
                "libx264",
                "-g",
                "150",
                "-keyint_min",
                "150",
                "-sc_threshold",
                "0",
                "-copyts",
            ])
            .arg(&vid_in);
        apply_no_window_std(&mut gen_v);
        if !gen_v.status().map(|s| s.success()).unwrap_or(false) {
            return;
        }

        let mut gen_a = std::process::Command::new(&ffmpeg_bin);
        gen_a
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=20,asetpts=PTS+100/TB",
                "-c:a",
                "aac",
                "-copyts",
            ])
            .arg(&aud_in);
        apply_no_window_std(&mut gen_a);
        assert!(gen_a.status().expect("gen audio").success());

        let cancel = AtomicBool::new(false);

        // 1. Default lossless clip 107..113 snaps back to keyframe at 105 (~8s).
        let out_lossless = dir.path().join("lossless.mp4");
        mux_video_and_audio(
            &ffmpeg_bin,
            &vid_in,
            &aud_in,
            &out_lossless,
            "mp4",
            "Test",
            "OpenTube",
            Some(ClipRange {
                start_seconds: 107,
                end_seconds: 113,
                exact_cut: false,
            }),
            &cancel,
            |_| {},
        )
        .await
        .expect("lossless clip");

        let lossless_dur = probe_duration(&ffprobe_bin, &out_lossless);
        assert!(
            lossless_dur >= 7.5,
            "expected keyframe-snapped lossless clip >= 7.5s, got {lossless_dur}"
        );

        // 2. Exact-cut override 107..113 re-encodes to exact 6.00s and emits progress.
        let out_exact = dir.path().join("exact.mp4");
        let mut saw_progress = false;
        mux_video_and_audio(
            &ffmpeg_bin,
            &vid_in,
            &aud_in,
            &out_exact,
            "mp4",
            "Test",
            "OpenTube",
            Some(ClipRange {
                start_seconds: 107,
                end_seconds: 113,
                exact_cut: true,
            }),
            &cancel,
            |p| {
                if p > 0.0 {
                    saw_progress = true;
                }
            },
        )
        .await
        .expect("exact clip");

        let exact_dur = probe_duration(&ffprobe_bin, &out_exact);
        assert!(
            (exact_dur - 6.0).abs() <= 0.1,
            "expected exact-cut clip ~6.0s, got {exact_dur}"
        );
        assert!(saw_progress, "expected exact-cut progress callback");

        // 3. Single-stream exact cut also produces exact 6.00s.
        let mut gen_m = std::process::Command::new(&ffmpeg_bin);
        gen_m
            .args(["-y", "-hide_banner", "-loglevel", "error", "-copyts"])
            .arg("-i")
            .arg(&vid_in)
            .arg("-i")
            .arg(&aud_in)
            .args(["-c", "copy"])
            .arg(&muxed_in);
        apply_no_window_std(&mut gen_m);
        assert!(gen_m.status().expect("gen muxed").success());

        let out_single = dir.path().join("exact_single.mp4");
        clip_single_stream(
            &ffmpeg_bin,
            &muxed_in,
            &out_single,
            "mp4",
            "Test",
            "OpenTube",
            ClipRange {
                start_seconds: 107,
                end_seconds: 113,
                exact_cut: true,
            },
            &cancel,
            |_| {},
        )
        .await
        .expect("single-stream exact clip");

        let single_dur = probe_duration(&ffprobe_bin, &out_single);
        assert!(
            (single_dur - 6.0).abs() <= 0.1,
            "expected single-stream exact-cut clip ~6.0s, got {single_dur}"
        );
    }

    fn probe_duration(ffprobe_bin: &Path, media_path: &Path) -> f64 {
        let mut cmd = std::process::Command::new(ffprobe_bin);
        cmd.args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(media_path);
        apply_no_window_std(&mut cmd);
        let out = cmd.output().expect("ffprobe");
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<f64>()
            .expect("parse duration")
    }
}
