//! Video and MP3 audio download engine for OpenTube.
//!
//! Combines OpenTube's native streaming SABR downloader (`ot-sabr`) with external FFmpeg
//! for zero-reencode MP4/MKV muxing (`-c copy`) and high-quality MP3 encoding with
//! embedded ID3 metadata and album art.

pub mod error;
pub mod ffmpeg;
pub mod filename;
pub mod formats;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use ot_domain::{ClipRange, DownloadStatus, DownloadTarget};
use ot_sabr::{download_direct_url_to_file, download_sabr_tracks, RegisteredSession, SabrDownloadSpec};

pub use error::{DownloadError, Result};
pub use ffmpeg::{app_ffmpeg_path, detect_ffmpeg, install_ffmpeg_into_app, probe_ffmpeg_version};
pub use filename::{default_downloads_dir, resolve_unique_path, sanitize_filename_stem, suggested_filename};
pub use formats::build_download_options;

/// Live progress update emitted during [`execute_download`].
#[derive(Debug, Clone)]
pub struct DownloadUpdate {
    pub status: DownloadStatus,
    pub phase_text: String,
    pub bytes_downloaded: u64,
    pub total_bytes: Option<u64>,
    pub percent: f32,
    pub speed_bps: u64,
}

/// Parameters for executing a single download job end-to-end.
pub struct ExecuteDownloadParams<'a> {
    pub session: &'a RegisteredSession,
    pub target: &'a DownloadTarget,
    pub clip: Option<ClipRange>,
    pub title: &'a str,
    pub author: &'a str,
    pub thumbnail_url: Option<&'a str>,
    pub output_path: &'a Path,
    pub ffmpeg_bin: &'a Path,
}

/// Downloads the selected stream(s) from `session`, muxes or converts via FFmpeg, and writes
/// the final file atomically to `output_path`. Temporary `.part` files are always cleaned up.
pub async fn execute_download<F>(
    http: &reqwest::Client,
    params: ExecuteDownloadParams<'_>,
    cancel: &AtomicBool,
    mut on_update: F,
) -> Result<()>
where
    F: FnMut(DownloadUpdate),
{
    let work_dir = tempfile::tempdir()?;
    let started = Instant::now();
    let clip_ms = params
        .clip
        .map(|c| (c.start_seconds as i64 * 1000, c.end_seconds as i64 * 1000));

    match params.target {
        DownloadTarget::Video {
            video_itag,
            audio_itag,
            container,
            ..
        } => {
            let vfmt = params
                .session
                .formats
                .iter()
                .find(|f| f.itag == *video_itag)
                .ok_or_else(|| DownloadError::FormatNotFound(format!("video itag {video_itag}")))?;

            let exact_cut = params.clip.is_some_and(|c| c.exact_cut);
            let dl_max_pct: f64 = if exact_cut { 60.0 } else { 96.0 };
            let is_already_muxed = *video_itag == *audio_itag && vfmt.has_video && vfmt.has_audio;
            if is_already_muxed {
                let raw_path = work_dir.path().join("muxed.part");
                let mut last_bytes = 0u64;
                let mut last_total = vfmt.content_length;
                let muxed_max_pct: f64 = if exact_cut { 60.0 } else { 99.0 };
                if let Some(sabr) = &params.session.sabr {
                    let spec = SabrDownloadSpec {
                        video: None,
                        audio: (vfmt, &raw_path),
                        clip_ms,
                        user_agent: &params.session.user_agent,
                        cookie_header: params.session.cookie_header.as_deref(),
                    };
                    download_sabr_tracks(http, sabr, spec, cancel, |tick| {
                        last_bytes = tick.bytes_downloaded;
                        last_total = tick.total_bytes;
                        let elapsed = started.elapsed().as_secs_f64().max(0.1);
                        let speed = (tick.bytes_downloaded as f64 / elapsed) as u64;
                        let pct = tick
                            .total_bytes
                            .filter(|&t| t > 0)
                            .map(|t| {
                                ((tick.bytes_downloaded as f64 / t as f64) * muxed_max_pct)
                                    .clamp(0.0, muxed_max_pct) as f32
                            })
                            .unwrap_or(0.0);
                        on_update(DownloadUpdate {
                            status: DownloadStatus::Downloading,
                            phase_text: "Downloading video...".to_string(),
                            bytes_downloaded: tick.bytes_downloaded,
                            total_bytes: tick.total_bytes,
                            percent: pct,
                            speed_bps: speed,
                        });
                    })
                    .await
                    .map_err(|e| map_cancel(e, cancel))?;
                } else {
                    last_bytes = download_direct_url_to_file(
                        http,
                        &vfmt.url,
                        &raw_path,
                        &params.session.user_agent,
                        params.session.cookie_header.as_deref(),
                        cancel,
                        |got, tot| {
                            last_total = tot;
                            let elapsed = started.elapsed().as_secs_f64().max(0.1);
                            let speed = (got as f64 / elapsed) as u64;
                            let pct = tot
                                .filter(|&t| t > 0)
                                .map(|t| {
                                    ((got as f64 / t as f64) * muxed_max_pct)
                                        .clamp(0.0, muxed_max_pct) as f32
                                })
                                .unwrap_or(0.0);
                            on_update(DownloadUpdate {
                                status: DownloadStatus::Downloading,
                                phase_text: "Downloading video...".to_string(),
                                bytes_downloaded: got,
                                total_bytes: tot,
                                percent: pct,
                                speed_bps: speed,
                            });
                        },
                    )
                    .await
                    .map_err(|e| map_cancel(e, cancel))?;
                }
                if let Some(c) = params.clip {
                    if c.exact_cut {
                        on_update(DownloadUpdate {
                            status: DownloadStatus::Reencoding,
                            phase_text: "Re-encoding exact clip (0%)...".to_string(),
                            bytes_downloaded: last_bytes,
                            total_bytes: last_total,
                            percent: 60.0,
                            speed_bps: 0,
                        });
                    } else {
                        on_update(DownloadUpdate {
                            status: DownloadStatus::Muxing,
                            phase_text: format!(
                                "Trimming {} (lossless)...",
                                container.to_ascii_uppercase()
                            ),
                            bytes_downloaded: last_bytes,
                            total_bytes: last_total,
                            percent: 97.0,
                            speed_bps: 0,
                        });
                    }
                    ffmpeg::clip_single_stream(
                        params.ffmpeg_bin,
                        &raw_path,
                        params.output_path,
                        container,
                        params.title,
                        params.author,
                        c,
                        cancel,
                        |enc_pct| {
                            if c.exact_cut {
                                let overall = (60.0 + enc_pct * 0.39).clamp(60.0, 99.0);
                                on_update(DownloadUpdate {
                                    status: DownloadStatus::Reencoding,
                                    phase_text: format!(
                                        "Re-encoding exact clip ({:.0}%)...",
                                        enc_pct
                                    ),
                                    bytes_downloaded: last_bytes,
                                    total_bytes: last_total,
                                    percent: overall,
                                    speed_bps: 0,
                                });
                            }
                        },
                    )
                    .await?;
                } else {
                    if let Some(parent) = params.output_path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::copy(&raw_path, params.output_path)?;
                }
                return Ok(());
            }

            let afmt = params
                .session
                .formats
                .iter()
                .find(|f| f.itag == *audio_itag)
                .ok_or_else(|| DownloadError::FormatNotFound(format!("audio itag {audio_itag}")))?;

            let video_part = work_dir.path().join("video.part");
            let audio_part = work_dir.path().join("audio.part");
            let mut last_bytes = 0u64;
            let mut last_total = None;

            if let Some(sabr) = &params.session.sabr {
                let spec = SabrDownloadSpec {
                    video: Some((vfmt, &video_part)),
                    audio: (afmt, &audio_part),
                    clip_ms,
                    user_agent: &params.session.user_agent,
                    cookie_header: params.session.cookie_header.as_deref(),
                };
                download_sabr_tracks(http, sabr, spec, cancel, |tick| {
                    last_bytes = tick.bytes_downloaded;
                    last_total = tick.total_bytes;
                    let elapsed = started.elapsed().as_secs_f64().max(0.1);
                    let speed = (tick.bytes_downloaded as f64 / elapsed) as u64;
                    let pct = tick
                        .total_bytes
                        .filter(|&t| t > 0)
                        .map(|t| {
                            ((tick.bytes_downloaded as f64 / t as f64) * dl_max_pct)
                                .clamp(0.0, dl_max_pct) as f32
                        })
                        .unwrap_or(0.0);
                    on_update(DownloadUpdate {
                        status: DownloadStatus::Downloading,
                        phase_text: "Downloading streams...".to_string(),
                        bytes_downloaded: tick.bytes_downloaded,
                        total_bytes: tick.total_bytes,
                        percent: pct,
                        speed_bps: speed,
                    });
                })
                .await
                .map_err(|e| map_cancel(e, cancel))?;
            } else {
                let est_total = vfmt
                    .content_length
                    .and_then(|v| afmt.content_length.map(|a| v + a));
                let v_got = download_direct_url_to_file(
                    http,
                    &vfmt.url,
                    &video_part,
                    &params.session.user_agent,
                    params.session.cookie_header.as_deref(),
                    cancel,
                    |got, _| {
                        let elapsed = started.elapsed().as_secs_f64().max(0.1);
                        let speed = (got as f64 / elapsed) as u64;
                        let cap = (dl_max_pct * 0.94).min(dl_max_pct);
                        let pct = est_total
                            .filter(|&t| t > 0)
                            .map(|t| ((got as f64 / t as f64) * dl_max_pct).clamp(0.0, cap) as f32)
                            .unwrap_or(0.0);
                        on_update(DownloadUpdate {
                            status: DownloadStatus::Downloading,
                            phase_text: "Downloading video stream...".to_string(),
                            bytes_downloaded: got,
                            total_bytes: est_total,
                            percent: pct,
                            speed_bps: speed,
                        });
                    },
                )
                .await
                .map_err(|e| map_cancel(e, cancel))?;

                let a_got = download_direct_url_to_file(
                    http,
                    &afmt.url,
                    &audio_part,
                    &params.session.user_agent,
                    params.session.cookie_header.as_deref(),
                    cancel,
                    |got, _| {
                        let sum = v_got + got;
                        let elapsed = started.elapsed().as_secs_f64().max(0.1);
                        let speed = (sum as f64 / elapsed) as u64;
                        let pct = est_total
                            .filter(|&t| t > 0)
                            .map(|t| {
                                ((sum as f64 / t as f64) * dl_max_pct).clamp(0.0, dl_max_pct) as f32
                            })
                            .unwrap_or((dl_max_pct * 0.95) as f32);
                        on_update(DownloadUpdate {
                            status: DownloadStatus::Downloading,
                            phase_text: "Downloading audio stream...".to_string(),
                            bytes_downloaded: sum,
                            total_bytes: est_total,
                            percent: pct,
                            speed_bps: speed,
                        });
                    },
                )
                .await
                .map_err(|e| map_cancel(e, cancel))?;
                last_bytes = v_got + a_got;
                last_total = est_total.or(Some(last_bytes));
            }

            if exact_cut {
                on_update(DownloadUpdate {
                    status: DownloadStatus::Reencoding,
                    phase_text: "Re-encoding exact clip (0%)...".to_string(),
                    bytes_downloaded: last_bytes,
                    total_bytes: last_total,
                    percent: 60.0,
                    speed_bps: 0,
                });
            } else {
                on_update(DownloadUpdate {
                    status: DownloadStatus::Muxing,
                    phase_text: if params.clip.is_some() {
                        format!(
                            "Trimming & muxing {} (lossless)...",
                            container.to_ascii_uppercase()
                        )
                    } else {
                        format!("Muxing {} (lossless)...", container.to_ascii_uppercase())
                    },
                    bytes_downloaded: last_bytes,
                    total_bytes: last_total,
                    percent: 97.0,
                    speed_bps: 0,
                });
            }

            ffmpeg::mux_video_and_audio(
                params.ffmpeg_bin,
                &video_part,
                &audio_part,
                params.output_path,
                container,
                params.title,
                params.author,
                params.clip,
                cancel,
                |enc_pct| {
                    if exact_cut {
                        let overall = (60.0 + enc_pct * 0.39).clamp(60.0, 99.0);
                        on_update(DownloadUpdate {
                            status: DownloadStatus::Reencoding,
                            phase_text: format!("Re-encoding exact clip ({:.0}%)...", enc_pct),
                            bytes_downloaded: last_bytes,
                            total_bytes: last_total,
                            percent: overall,
                            speed_bps: 0,
                        });
                    }
                },
            )
            .await?;

            Ok(())
        }

        DownloadTarget::AudioMp3 {
            audio_itag,
            bitrate_kbps,
            embed_metadata,
        } => {
            let afmt = params
                .session
                .formats
                .iter()
                .find(|f| f.itag == *audio_itag)
                .ok_or_else(|| DownloadError::FormatNotFound(format!("audio itag {audio_itag}")))?;

            let audio_part = work_dir.path().join("audio.part");
            let mut last_bytes = 0u64;
            let mut last_total = afmt.content_length;

            if let Some(sabr) = &params.session.sabr {
                let spec = SabrDownloadSpec {
                    video: None,
                    audio: (afmt, &audio_part),
                    clip_ms,
                    user_agent: &params.session.user_agent,
                    cookie_header: params.session.cookie_header.as_deref(),
                };
                download_sabr_tracks(http, sabr, spec, cancel, |tick| {
                    last_bytes = tick.bytes_downloaded;
                    last_total = tick.total_bytes;
                    let elapsed = started.elapsed().as_secs_f64().max(0.1);
                    let speed = (tick.bytes_downloaded as f64 / elapsed) as u64;
                    // Allocate 0%..70% to stream download, 70%..100% to MP3 encoding
                    let pct = tick
                        .total_bytes
                        .filter(|&t| t > 0)
                        .map(|t| ((tick.bytes_downloaded as f64 / t as f64) * 70.0).clamp(0.0, 70.0) as f32)
                        .unwrap_or(0.0);
                    on_update(DownloadUpdate {
                        status: DownloadStatus::Downloading,
                        phase_text: "Downloading audio stream...".to_string(),
                        bytes_downloaded: tick.bytes_downloaded,
                        total_bytes: tick.total_bytes,
                        percent: pct,
                        speed_bps: speed,
                    });
                })
                .await
                .map_err(|e| map_cancel(e, cancel))?;
            } else {
                last_bytes = download_direct_url_to_file(
                    http,
                    &afmt.url,
                    &audio_part,
                    &params.session.user_agent,
                    params.session.cookie_header.as_deref(),
                    cancel,
                    |got, tot| {
                        let elapsed = started.elapsed().as_secs_f64().max(0.1);
                        let speed = (got as f64 / elapsed) as u64;
                        let pct = tot
                            .filter(|&t| t > 0)
                            .map(|t| ((got as f64 / t as f64) * 70.0).clamp(0.0, 70.0) as f32)
                            .unwrap_or(0.0);
                        on_update(DownloadUpdate {
                            status: DownloadStatus::Downloading,
                            phase_text: "Downloading audio stream...".to_string(),
                            bytes_downloaded: got,
                            total_bytes: tot,
                            percent: pct,
                            speed_bps: speed,
                        });
                    },
                )
                .await
                .map_err(|e| map_cancel(e, cancel))?;
            }

            let cover_path = work_dir.path().join("cover.jpg");
            let cover_opt = if *embed_metadata {
                on_update(DownloadUpdate {
                    status: DownloadStatus::ConvertingMp3,
                    phase_text: "Fetching album art...".to_string(),
                    bytes_downloaded: last_bytes,
                    total_bytes: last_total,
                    percent: 72.0,
                    speed_bps: 0,
                });
                if ffmpeg::fetch_cover_art(
                    http,
                    &params.session.video_id,
                    params.thumbnail_url,
                    &cover_path,
                )
                .await
                {
                    Some(cover_path.as_path())
                } else {
                    None
                }
            } else {
                None
            };

            ffmpeg::convert_audio_to_mp3(
                params.ffmpeg_bin,
                &audio_part,
                cover_opt,
                params.output_path,
                *bitrate_kbps,
                *embed_metadata,
                params.title,
                params.author,
                params.session.duration_seconds,
                params.clip,
                cancel,
                |enc_pct| {
                    let overall = (72.0 + enc_pct * 0.28).clamp(72.0, 99.0);
                    on_update(DownloadUpdate {
                        status: DownloadStatus::ConvertingMp3,
                        phase_text: format!("Converting to MP3 ({:.0}%)...", enc_pct),
                        bytes_downloaded: last_bytes,
                        total_bytes: last_total,
                        percent: overall,
                        speed_bps: 0,
                    });
                },
            )
            .await?;

            Ok(())
        }
    }
}

fn map_cancel(err: ot_sabr::SabrError, cancel: &AtomicBool) -> DownloadError {
    if cancel.load(Ordering::Relaxed) {
        DownloadError::Cancelled
    } else {
        DownloadError::Sabr(err)
    }
}
