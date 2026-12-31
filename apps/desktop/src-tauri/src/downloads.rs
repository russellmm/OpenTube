//! In-session desktop download manager (concurrent queue, cancellation, wake lock,
//! live Tauri event updates, and FFmpeg auto-install coordination).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter};
use tokio::sync::Semaphore;

use ot_domain::{ClipRange, DownloadJob, DownloadStatus, DownloadTarget, FfmpegStatus};
use ot_download::{
    detect_ffmpeg, execute_download, install_ffmpeg_into_app, DownloadError, ExecuteDownloadParams,
};
use ot_sabr::RegisteredSession;

use crate::power;

struct ManagedJob {
    job: DownloadJob,
    cancel: Arc<AtomicBool>,
}

pub struct DownloadManager {
    http: reqwest::Client,
    jobs: Mutex<Vec<ManagedJob>>,
    semaphore: Arc<Semaphore>,
    ffmpeg_install_state: Mutex<Option<String>>,
}

impl DownloadManager {
    pub fn new() -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .build()
            .map_err(|e| format!("Failed to initialize download HTTP client: {e}"))?;
        Ok(Self {
            http,
            jobs: Mutex::new(Vec::new()),
            semaphore: Arc::new(Semaphore::new(2)),
            ffmpeg_install_state: Mutex::new(None),
        })
    }

    pub fn ffmpeg_status(&self, custom_path: &str, data_dir: &Path) -> FfmpegStatus {
        let install_progress = self
            .ffmpeg_install_state
            .lock()
            .ok()
            .and_then(|g| g.clone());
        if let Some(msg) = install_progress {
            return FfmpegStatus {
                available: false,
                path: None,
                source: "missing".to_string(),
                version: None,
                installing: true,
                install_progress: Some(msg),
            };
        }
        detect_ffmpeg(custom_path, data_dir)
    }

    pub async fn install_ffmpeg(
        self: &Arc<Self>,
        app: AppHandle,
        data_dir: PathBuf,
    ) -> Result<FfmpegStatus, String> {
        {
            let mut guard = self
                .ffmpeg_install_state
                .lock()
                .map_err(|e| e.to_string())?;
            if guard.is_some() {
                return Err("FFmpeg installation is already in progress.".to_string());
            }
            *guard = Some("Starting FFmpeg download...".to_string());
        }

        let emit_progress = |msg: &str| {
            let status = FfmpegStatus {
                available: false,
                path: None,
                source: "missing".to_string(),
                version: None,
                installing: true,
                install_progress: Some(msg.to_string()),
            };
            let _ = app.emit("ffmpeg-status", &status);
        };
        emit_progress("Starting FFmpeg download...");

        let mgr = Arc::clone(self);
        let result = install_ffmpeg_into_app(&self.http, &data_dir, |msg| {
            if let Ok(mut g) = mgr.ffmpeg_install_state.lock() {
                *g = Some(msg.clone());
            }
            emit_progress(&msg);
        })
        .await;

        if let Ok(mut guard) = self.ffmpeg_install_state.lock() {
            *guard = None;
        }

        match result {
            Ok(status) => {
                let _ = app.emit("ffmpeg-status", &status);
                Ok(status)
            }
            Err(e) => {
                let fail_status = FfmpegStatus {
                    available: false,
                    path: None,
                    source: "missing".to_string(),
                    version: None,
                    installing: false,
                    install_progress: None,
                };
                let _ = app.emit("ffmpeg-status", &fail_status);
                Err(e.to_string())
            }
        }
    }

    pub fn list_jobs(&self) -> Vec<DownloadJob> {
        let Ok(guard) = self.jobs.lock() else {
            return Vec::new();
        };
        guard.iter().map(|m| m.job.clone()).collect()
    }

    pub fn clear_finished(&self) -> Vec<DownloadJob> {
        let Ok(mut guard) = self.jobs.lock() else {
            return Vec::new();
        };
        guard.retain(|m| m.job.status.is_active());
        guard.iter().map(|m| m.job.clone()).collect()
    }

    pub fn cancel_job(&self, app: &AppHandle, job_id: &str) -> Vec<DownloadJob> {
        let mut updated: Option<DownloadJob> = None;
        let list = {
            let Ok(mut guard) = self.jobs.lock() else {
                return Vec::new();
            };
            if let Some(entry) = guard.iter_mut().find(|m| m.job.id == job_id) {
                entry.cancel.store(true, Ordering::Relaxed);
                if entry.job.status == DownloadStatus::Queued {
                    entry.job.status = DownloadStatus::Cancelled;
                    entry.job.phase_text = "Cancelled".to_string();
                    entry.job.speed_bps = 0;
                    updated = Some(entry.job.clone());
                } else if entry.job.status.is_active() {
                    entry.job.phase_text = "Cancelling...".to_string();
                    updated = Some(entry.job.clone());
                }
            }
            guard.iter().map(|m| m.job.clone()).collect()
        };
        if let Some(job) = updated {
            let _ = app.emit("download-updated", &job);
        }
        list
    }

    #[allow(clippy::too_many_arguments)]
    pub fn enqueue(
        self: &Arc<Self>,
        app: AppHandle,
        session: RegisteredSession,
        title: String,
        author: String,
        thumbnail_url: Option<String>,
        target: DownloadTarget,
        clip: Option<ClipRange>,
        output_path: PathBuf,
        ffmpeg_bin: PathBuf,
    ) -> DownloadJob {
        let id = uuid::Uuid::new_v4().to_string();
        let base_label = match &target {
            DownloadTarget::Video {
                label, container, ..
            } => format!("{label} · {}", container.to_ascii_uppercase()),
            DownloadTarget::AudioMp3 { bitrate_kbps, .. } => {
                if *bitrate_kbps == 0 {
                    "MP3 · VBR Best".to_string()
                } else {
                    format!("MP3 · {bitrate_kbps} kbps")
                }
            }
        };
        let format_label = match clip {
            Some(c) if c.exact_cut && matches!(target, DownloadTarget::Video { .. }) => format!(
                "{base_label} · Clip {}–{} (Exact)",
                format_clock(c.start_seconds),
                format_clock(c.end_seconds)
            ),
            Some(c) => format!(
                "{base_label} · Clip {}–{}",
                format_clock(c.start_seconds),
                format_clock(c.end_seconds)
            ),
            None => base_label,
        };

        let job = DownloadJob {
            id: id.clone(),
            video_id: session.video_id.clone(),
            title: title.clone(),
            author: author.clone(),
            format_label,
            status: DownloadStatus::Queued,
            phase_text: "Queued...".to_string(),
            bytes_downloaded: 0,
            total_bytes: None,
            percent: 0.0,
            speed_bps: 0,
            output_path: Some(output_path.to_string_lossy().into_owned()),
            error: None,
            created_at_ms: now_millis(),
        };

        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.jobs.lock() {
            // Insert newest downloads at the top for immediate visibility.
            guard.insert(
                0,
                ManagedJob {
                    job: job.clone(),
                    cancel: Arc::clone(&cancel),
                },
            );
        }
        let _ = app.emit("download-updated", &job);

        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let Ok(_permit) = mgr.semaphore.clone().acquire_owned().await else {
                return;
            };

            if cancel.load(Ordering::Relaxed) {
                mgr.finish_job(
                    &app,
                    &id,
                    DownloadStatus::Cancelled,
                    "Cancelled".to_string(),
                    None,
                );
                return;
            }

            power::set_prevent_sleep(true);
            mgr.update_job_state(&app, &id, |j| {
                j.status = DownloadStatus::Preparing;
                j.phase_text = "Starting download...".to_string();
            });

            let mut last_emit = Instant::now() - Duration::from_secs(1);
            let mut last_status = DownloadStatus::Preparing;

            let exec_res = execute_download(
                &mgr.http,
                ExecuteDownloadParams {
                    session: &session,
                    target: &target,
                    clip,
                    title: &title,
                    author: &author,
                    thumbnail_url: thumbnail_url.as_deref(),
                    output_path: &output_path,
                    ffmpeg_bin: &ffmpeg_bin,
                },
                &cancel,
                |upd| {
                    let status_changed = upd.status != last_status;
                    let should_emit =
                        status_changed || last_emit.elapsed() >= Duration::from_millis(120);
                    if should_emit {
                        last_emit = Instant::now();
                        last_status = upd.status;
                        mgr.update_job_state(&app, &id, |j| {
                            j.status = upd.status;
                            j.phase_text = upd.phase_text.clone();
                            j.bytes_downloaded = upd.bytes_downloaded;
                            j.total_bytes = upd.total_bytes;
                            j.percent = upd.percent;
                            j.speed_bps = upd.speed_bps;
                        });
                    }
                },
            )
            .await;

            match exec_res {
                Ok(()) => {
                    mgr.finish_job(
                        &app,
                        &id,
                        DownloadStatus::Completed,
                        "Completed".to_string(),
                        None,
                    );
                }
                Err(DownloadError::Cancelled) => {
                    let _ = std::fs::remove_file(&output_path);
                    mgr.finish_job(
                        &app,
                        &id,
                        DownloadStatus::Cancelled,
                        "Cancelled".to_string(),
                        None,
                    );
                }
                Err(e) => {
                    mgr.finish_job(
                        &app,
                        &id,
                        DownloadStatus::Failed,
                        "Failed".to_string(),
                        Some(e.to_string()),
                    );
                }
            }

            // Release wake lock only if no other downloads are still active.
            if !mgr.has_active_jobs() {
                power::set_prevent_sleep(false);
            }
        });

        job
    }

    fn has_active_jobs(&self) -> bool {
        self.jobs
            .lock()
            .ok()
            .is_some_and(|g| g.iter().any(|m| m.job.status.is_active()))
    }

    fn update_job_state<F>(&self, app: &AppHandle, id: &str, mutate: F)
    where
        F: FnOnce(&mut DownloadJob),
    {
        let snapshot = {
            let Ok(mut guard) = self.jobs.lock() else {
                return;
            };
            let Some(entry) = guard.iter_mut().find(|m| m.job.id == id) else {
                return;
            };
            mutate(&mut entry.job);
            entry.job.clone()
        };
        let _ = app.emit("download-updated", &snapshot);
    }

    fn finish_job(
        &self,
        app: &AppHandle,
        id: &str,
        status: DownloadStatus,
        phase_text: String,
        error: Option<String>,
    ) {
        self.update_job_state(app, id, |j| {
            j.status = status;
            j.phase_text = phase_text;
            j.speed_bps = 0;
            if status == DownloadStatus::Completed {
                j.percent = 100.0;
            }
            j.error = error;
        });
    }
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn format_clock(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}
