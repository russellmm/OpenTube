//! Downloads view (in-session queue & progress) and the Download Resolution / MP3 picker modal.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use wasm_bindgen_futures::spawn_local;

use ot_domain::{
    ClipRange, DownloadJob, DownloadOptionsResponse, DownloadStatus, DownloadTarget, FfmpegStatus,
    StartDownloadRequest,
};

use crate::components::close_modal;
use crate::dom;
use crate::fmt::{escape_html, format_bytes, format_duration, format_speed, format_time_clock};
use crate::state::{update_downloads_badge, upsert_download_job, AppStore, Route};
use crate::tauri_ipc;

/// Renders the Downloads page (active & finished in-session downloads + FFmpeg status).
pub async fn render(store: &AppStore) {
    if let Ok(jobs) = tauri_ipc::list_downloads().await {
        update_downloads_badge(&jobs);
        store.borrow_mut().downloads = jobs;
    }
    if let Ok(ff) = tauri_ipc::check_ffmpeg().await {
        store.borrow_mut().ffmpeg = ff;
    }
    paint_downloads_view(store);
}

/// Re-renders the Downloads view in place if the user is currently viewing it.
pub fn refresh_if_visible(store: &AppStore) {
    if store.borrow().route == Route::Downloads {
        paint_downloads_view(store);
    }
}

/// Updates any open FFmpeg status banner inside the Download modal or Downloads page.
pub fn handle_ffmpeg_status_update(store: &AppStore, status: FfmpegStatus) {
    store.borrow_mut().ffmpeg = status.clone();
    refresh_if_visible(store);

    // If a Download Modal is open, update its FFmpeg banner and enable/disable Start buttons.
    if let Some(banner) = dom::by_id("dl-modal-ffmpeg-banner") {
        banner.set_inner_html(&render_ffmpeg_banner_inner(&status, "btn-modal-install-ffmpeg"));
        wire_modal_ffmpeg_install(store);
    }
    for btn_id in ["btn-dl-start", "btn-dl-save-as"] {
        if let Some(btn) = dom::by_id(btn_id) {
            if status.available {
                let _ = btn.remove_attribute("disabled");
            } else {
                let _ = btn.set_attribute("disabled", "true");
            }
        }
    }
}

fn render_ffmpeg_banner_inner(ff: &FfmpegStatus, install_btn_id: &str) -> String {
    if ff.available {
        let src_label = match ff.source.as_str() {
            "system" => "system PATH",
            "app" => "included with OpenTube",
            "custom" => "custom path",
            _ => "ready",
        };
        format!(
            r#"<div class="ffmpeg-pill ffmpeg-ok">✓ FFmpeg ready ({src_label})</div>"#
        )
    } else if ff.installing {
        let msg = ff
            .install_progress
            .as_deref()
            .unwrap_or("Downloading FFmpeg...");
        format!(
            r#"<div class="ffmpeg-banner ffmpeg-installing">
  <span>⏳ {}</span>
</div>"#,
            escape_html(msg)
        )
    } else {
        format!(
            r#"<div class="ffmpeg-banner ffmpeg-missing">
  <div>
    <strong>FFmpeg not detected on this system.</strong>
    <div class="video-meta">Needed for lossless HD MP4/MKV muxing (no re-encoding) and MP3 conversion with album art.</div>
  </div>
  <button type="button" id="{install_btn_id}" class="btn-primary">⬇ Download &amp; Include FFmpeg</button>
</div>"#
        )
    }
}

fn wire_modal_ffmpeg_install(store: &AppStore) {
    let st = store.clone();
    dom::on_click_id("btn-modal-install-ffmpeg", move |_| {
        let st_in = st.clone();
        spawn_local(async move {
            dom::toast("Downloading FFmpeg for OpenTube...");
            match tauri_ipc::install_ffmpeg().await {
                Ok(status) => {
                    handle_ffmpeg_status_update(&st_in, status);
                    dom::toast("FFmpeg installed and ready!");
                }
                Err(e) => {
                    dom::toast(&format!("FFmpeg install failed: {e}"));
                }
            }
        });
    });
}

fn paint_downloads_view(store: &AppStore) {
    let (jobs, ff) = {
        let st = store.borrow();
        (st.downloads.clone(), st.ffmpeg.clone())
    };

    let has_finished = jobs.iter().any(|j| !j.status.is_active());
    let clear_btn = if has_finished {
        r#"<button type="button" id="btn-clear-finished-dl" class="btn">Clear Finished</button>"#
    } else {
        ""
    };

    let ffmpeg_bar = render_ffmpeg_banner_inner(&ff, "btn-view-install-ffmpeg");

    let list_html = if jobs.is_empty() {
        r#"<div class="empty-state">No downloads in this session yet.<br/><span class="video-meta">Click <strong>⬇ Download</strong> on any video page or right-click a video card to download MP4/MKV or MP3.</span></div>"#.to_string()
    } else {
        let cards: String = jobs.iter().map(render_download_card).collect();
        format!("<div class=\"downloads-list\">{cards}</div>")
    };

    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div class="view-header">
  <h1>Downloads</h1>
  <div class="btn-row">
    {clear_btn}
  </div>
</div>
<div style="margin-bottom:14px">{ffmpeg_bar}</div>
{list_html}
<p class="video-meta" style="margin-top:16px">Downloads are tracked for the current session only. Full downloads and default clips are muxed losslessly (MP4/MKV, no re-encoding); clips with Exact Cut enabled are re-encoded for exact start/end points.</p>"#
    ));

    let st_ff = store.clone();
    dom::on_click_id("btn-view-install-ffmpeg", move |_| {
        let st_in = st_ff.clone();
        spawn_local(async move {
            dom::toast("Downloading FFmpeg for OpenTube...");
            match tauri_ipc::install_ffmpeg().await {
                Ok(status) => {
                    handle_ffmpeg_status_update(&st_in, status);
                    dom::toast("FFmpeg installed and ready!");
                }
                Err(e) => dom::toast(&format!("FFmpeg install failed: {e}")),
            }
        });
    });

    let st_clr = store.clone();
    dom::on_click_id("btn-clear-finished-dl", move |_| {
        let st_in = st_clr.clone();
        spawn_local(async move {
            if let Ok(updated) = tauri_ipc::clear_finished_downloads().await {
                update_downloads_badge(&updated);
                st_in.borrow_mut().downloads = updated;
                paint_downloads_view(&st_in);
            }
        });
    });

    // Bind Cancel / Open File / Show in Folder buttons
    for btn in dom::query_all(&main, "[data-dl-cancel]") {
        let st_c = store.clone();
        let btn_c = btn.clone();
        dom::on_click(&btn, move |_| {
            if let Some(id) = btn_c.get_attribute("data-dl-cancel") {
                let st_in = st_c.clone();
                spawn_local(async move {
                    if let Ok(updated) = tauri_ipc::cancel_download(&id).await {
                        update_downloads_badge(&updated);
                        st_in.borrow_mut().downloads = updated;
                        paint_downloads_view(&st_in);
                    }
                });
            }
        });
    }

    for btn in dom::query_all(&main, "[data-dl-open]") {
        let btn_c = btn.clone();
        dom::on_click(&btn, move |_| {
            if let Some(path) = btn_c.get_attribute("data-dl-open") {
                spawn_local(async move {
                    if let Err(e) = tauri_ipc::open_downloaded_path(&path, false).await {
                        dom::toast(&format!("Could not open file: {e}"));
                    }
                });
            }
        });
    }

    for btn in dom::query_all(&main, "[data-dl-reveal]") {
        let btn_c = btn.clone();
        dom::on_click(&btn, move |_| {
            if let Some(path) = btn_c.get_attribute("data-dl-reveal") {
                spawn_local(async move {
                    if let Err(e) = tauri_ipc::open_downloaded_path(&path, true).await {
                        dom::toast(&format!("Could not open folder: {e}"));
                    }
                });
            }
        });
    }
}

fn render_download_card(job: &DownloadJob) -> String {
    let (status_cls, status_label) = match job.status {
        DownloadStatus::Queued => ("dl-badge-queued", "Queued"),
        DownloadStatus::Preparing => ("dl-badge-active", "Preparing"),
        DownloadStatus::Downloading => ("dl-badge-active", "Downloading"),
        DownloadStatus::Muxing => ("dl-badge-active", "Muxing"),
        DownloadStatus::Reencoding => ("dl-badge-active", "Re-encoding"),
        DownloadStatus::ConvertingMp3 => ("dl-badge-active", "Converting MP3"),
        DownloadStatus::Completed => ("dl-badge-done", "Completed"),
        DownloadStatus::Failed => ("dl-badge-failed", "Failed"),
        DownloadStatus::Cancelled => ("dl-badge-cancelled", "Cancelled"),
    };

    let pct = job.percent.clamp(0.0, 100.0);
    let mut stats = vec![escape_html(&job.phase_text)];
    if job.bytes_downloaded > 0 {
        let size_txt = match job.total_bytes.filter(|&t| t > 0) {
            Some(tot) => format!("{} / {}", format_bytes(job.bytes_downloaded), format_bytes(tot)),
            None => format_bytes(job.bytes_downloaded),
        };
        stats.push(size_txt);
    }
    let speed = format_speed(job.speed_bps);
    if !speed.is_empty() && job.status == DownloadStatus::Downloading {
        stats.push(speed);
    }
    if job.status.is_active() && pct > 0.0 {
        stats.push(format!("{pct:.0}%"));
    }

    let actions = if job.status.is_active() {
        format!(
            "<button type=\"button\" class=\"btn-danger\" data-dl-cancel=\"{}\">Cancel</button>",
            escape_html(&job.id)
        )
    } else if job.status == DownloadStatus::Completed {
        if let Some(ref p) = job.output_path {
            format!(
                r#"<button type="button" class="btn-primary" data-dl-open="{p}">Open File</button>
<button type="button" class="btn" data-dl-reveal="{p}">Show in Folder</button>"#,
                p = escape_html(p)
            )
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let err_html = job
        .error
        .as_deref()
        .map(|e| format!("<div class=\"dl-error-text\">{}</div>", escape_html(e)))
        .unwrap_or_default();

    let path_html = job
        .output_path
        .as_deref()
        .filter(|_| job.status == DownloadStatus::Completed)
        .map(|p| format!("<div class=\"video-meta dl-path-text\">{}</div>", escape_html(p)))
        .unwrap_or_default();

    format!(
        r#"<div class="card dl-card">
  <div class="dl-card-top">
    <div class="dl-card-title-group">
      <div class="dl-card-title">{title}</div>
      <div class="video-meta">{author} <span class="meta-dot">•</span> <span class="tag-pill">{fmt}</span></div>
    </div>
    <div class="dl-card-right">
      <span class="dl-status-badge {status_cls}">{status_label}</span>
      <div class="btn-row">{actions}</div>
    </div>
  </div>
  <div class="dl-progress-track">
    <div class="dl-progress-fill {status_cls}" style="width:{pct:.1}%"></div>
  </div>
  <div class="video-meta dl-stats-row">{stats}</div>
  {path_html}
  {err_html}
</div>"#,
        title = escape_html(&job.title),
        author = escape_html(&job.author),
        fmt = escape_html(&job.format_label),
        stats = stats.join(" • "),
    )
}

/// Opens the Download Resolution / MP3 modal for any video.
/// Pass `session_id = Some(...)` when opened from the Watch page for instant format listing.
pub fn show_download_modal(
    store: &AppStore,
    video_id: String,
    session_id: Option<String>,
    title_hint: String,
) {
    let Some(modal) = dom::by_id("modal-overlay") else {
        return;
    };
    let subtitle = if title_hint.is_empty() {
        video_id.clone()
    } else {
        title_hint
    };
    modal.set_inner_html(&format!(
        r#"<div class="modal-card dl-modal-card">
  <div class="modal-header">
    <h2>Download Video / Audio</h2>
    <button type="button" id="btn-close-modal" class="icon-btn">✕</button>
  </div>
  <p class="video-meta" style="margin:0 0 12px">{}</p>
  <div class="status-banner">Fetching available resolutions &amp; checking FFmpeg...</div>
</div>"#,
        escape_html(&subtitle)
    ));
    let _ = modal.class_list().remove_1("hidden");
    dom::on_click_id("btn-close-modal", |_| close_modal());

    let st = store.clone();
    spawn_local(async move {
        match tauri_ipc::get_download_options(&video_id, session_id.as_deref()).await {
            Ok(opts) => {
                st.borrow_mut().ffmpeg = opts.ffmpeg.clone();
                paint_download_modal(&st, opts);
            }
            Err(e) => {
                if let Some(m) = dom::by_id("modal-overlay") {
                    m.set_inner_html(&format!(
                        r#"<div class="modal-card dl-modal-card">
  <div class="modal-header">
    <h2>Download Failed to Load</h2>
    <button type="button" id="btn-close-modal" class="icon-btn">✕</button>
  </div>
  <div class="status-banner">{}</div>
</div>"#,
                        escape_html(&e)
                    ));
                    dom::on_click_id("btn-close-modal", |_| close_modal());
                }
            }
        }
    });
}

fn paint_download_modal(store: &AppStore, opts: DownloadOptionsResponse) {
    let Some(modal) = dom::by_id("modal-overlay") else {
        return;
    };
    // Guard in case user closed the modal while formats were loading.
    if modal.class_list().contains("hidden") {
        return;
    }

    if opts.is_live || opts.is_upcoming {
        modal.set_inner_html(
            r#"<div class="modal-card dl-modal-card">
  <div class="modal-header">
    <h2>Download Unavailable</h2>
    <button type="button" id="btn-close-modal" class="icon-btn">✕</button>
  </div>
  <div class="status-banner">Live streams and upcoming premieres cannot be downloaded until they finish airing.</div>
</div>"#,
        );
        dom::on_click_id("btn-close-modal", |_| close_modal());
        return;
    }

    let settings = store.borrow().settings.clone();
    let default_video_idx = opts
        .video_options
        .iter()
        .position(|v| v.height <= 1080)
        .unwrap_or(0);

    let video_rows: String = opts
        .video_options
        .iter()
        .enumerate()
        .map(|(idx, v)| {
            let size_str = v
                .estimated_bytes
                .map(|b| format!("~{}", format_bytes(b)))
                .unwrap_or_else(|| "Size varies".to_string());
            let checked = if idx == default_video_idx { "checked" } else { "" };
            let sel_cls = if idx == default_video_idx { " selected" } else { "" };
            format!(
                r#"<label class="dl-opt-row{sel_cls}" data-dl-vidx="{idx}">
  <input type="radio" name="dl-video-opt" value="{idx}" {checked} />
  <span class="dl-opt-main">
    <strong>{label}</strong>
    <span class="tag-pill">{container}</span>
    <span class="video-meta">{vc} + {ac}</span>
  </span>
  <span class="video-meta dl-opt-size">{size_str}</span>
</label>"#,
                label = escape_html(&v.label),
                container = escape_html(&v.container.to_ascii_uppercase()),
                vc = escape_html(&v.video_codec),
                ac = escape_html(&v.audio_codec),
            )
        })
        .collect();

    let bitrate_options: String = [
        (0u16, "Best VBR (~245 kbps)"),
        (320, "320 kbps (CBR)"),
        (256, "256 kbps (CBR)"),
        (192, "192 kbps (Recommended)"),
        (128, "128 kbps (Compact)"),
    ]
    .iter()
    .map(|(kbps, lbl)| {
        let sel = if settings.download_mp3_bitrate == *kbps {
            "selected"
        } else {
            ""
        };
        format!("<option value=\"{kbps}\" {sel}>{lbl}</option>")
    })
    .collect();

    let audio_source_summary = match &opts.best_audio {
        Some(a) => {
            let size = a
                .estimated_bytes
                .map(|b| format!(" · ~{} source", format_bytes(b)))
                .unwrap_or_default();
            format!("Source audio: {} ({} kbps){size}", a.audio_codec, a.bitrate_kbps)
        }
        None => "No audio stream available for this video.".to_string(),
    };

    let dur_str = format_duration(opts.length_seconds);
    let dur_suffix = if dur_str.is_empty() {
        String::new()
    } else {
        format!(" • {dur_str}")
    };

    let ff_banner = render_ffmpeg_banner_inner(&opts.ffmpeg, "btn-modal-install-ffmpeg");
    let start_disabled = if opts.ffmpeg.available { "" } else { "disabled" };
    let embed_checked = if settings.download_embed_metadata {
        "checked"
    } else {
        ""
    };

    let has_video_opts = !opts.video_options.is_empty();
    let has_audio_opt = opts.best_audio.is_some();

    let total_secs = opts.length_seconds.max(0) as u64;
    let current_player_secs = current_watch_seconds_for(store, &opts.video_id);
    let saved_marks = store.borrow().clip_marks.get(&opts.video_id).copied();
    let clip_initially_open = saved_marks.is_some_and(|(a, b)| a.is_some() || b.is_some());
    let init_in = saved_marks.and_then(|(a, _)| a).unwrap_or(0);
    let init_out = saved_marks.and_then(|(_, b)| b).unwrap_or(total_secs);

    let set_cur_btns = match current_player_secs {
        Some(cur) => {
            let lbl = format_time_clock(cur as f64);
            (
                format!(
                    r#"<button type="button" id="btn-dl-set-in" class="btn dl-clip-set-btn" title="Set Mark In to current playback time">Use {lbl}</button>"#
                ),
                format!(
                    r#"<button type="button" id="btn-dl-set-out" class="btn dl-clip-set-btn" title="Set Mark Out to current playback time">Use {lbl}</button>"#
                ),
            )
        }
        None => (String::new(), String::new()),
    };

    modal.set_inner_html(&format!(
        r#"<div class="modal-card dl-modal-card">
  <div class="modal-header">
    <h2>Download / Clip Video &amp; Audio</h2>
    <button type="button" id="btn-close-modal" class="icon-btn">✕</button>
  </div>
  <div class="dl-modal-video-meta">
    <div class="dl-modal-title">{title}</div>
    <div class="video-meta">{author}{dur_suffix}</div>
  </div>

  <div id="dl-modal-ffmpeg-banner" style="margin:10px 0 12px">{ff_banner}</div>

  <div class="dl-mode-tabs">
    <button type="button" id="tab-dl-video" class="settings-tab active">🎬 Video (MP4 / MKV)</button>
    <button type="button" id="tab-dl-mp3" class="settings-tab"{mp3_dis}>🎵 Audio Only (MP3)</button>
  </div>

  <div id="panel-dl-video" class="dl-mode-panel">
    <div id="dl-video-list" class="dl-opt-list">{video_panel_body}</div>
    <div id="dl-video-mode-note" class="video-meta" style="margin-top:8px">Stream copy (<code>-c copy</code>) — zero video re-encoding.</div>
  </div>

  <div id="panel-dl-mp3" class="dl-mode-panel hidden">
    <div class="setting-row">
      <label for="sel-dl-mp3-bitrate">MP3 Quality</label>
      <select id="sel-dl-mp3-bitrate">{bitrate_options}</select>
    </div>
    <div class="setting-row">
      <label for="chk-dl-mp3-meta">Embed Title, Artist &amp; Album Art Thumbnail</label>
      <input id="chk-dl-mp3-meta" type="checkbox" {embed_checked} />
    </div>
    <div class="video-meta" style="margin-top:8px">{audio_src}</div>
  </div>

  <div class="dl-clip-section">
    <label class="dl-clip-toggle">
      <input id="chk-dl-clip" type="checkbox" {clip_chk} />
      <span>✂ Clip — Download Portion Only (Mark In → Mark Out)</span>
    </label>
    <div id="dl-clip-box" class="dl-clip-box{clip_hid}">
      <div class="dl-clip-grid">
        <div class="dl-clip-field">
          <label for="inp-dl-clip-in">Mark In (start)</label>
          <div class="dl-clip-input-row">
            <input id="inp-dl-clip-in" type="text" value="{in_val}" placeholder="0:00" />
            {set_in_btn}
          </div>
        </div>
        <div class="dl-clip-field">
          <label for="inp-dl-clip-out">Mark Out (end)</label>
          <div class="dl-clip-input-row">
            <input id="inp-dl-clip-out" type="text" value="{out_val}" placeholder="{max_val}" />
            {set_out_btn}
          </div>
        </div>
      </div>
      <label id="dl-clip-exact-row" class="dl-clip-exact-toggle" title="By default clips snap to the nearest keyframe losslessly. Enable this override to re-encode the clip so it starts and ends at your exact Mark In and Mark Out points.">
        <input id="chk-dl-clip-exact" type="checkbox" />
        <span>Exact cut points (allow re-encoding — slower, frame-accurate)</span>
      </label>
      <div id="dl-clip-summary" class="dl-clip-summary"></div>
      <div id="dl-clip-note" class="video-meta"></div>
    </div>
  </div>

  <div class="btn-row dl-modal-footer">
    <button type="button" id="btn-dl-save-as" class="btn" {start_disabled}>Save As...</button>
    <button type="button" id="btn-dl-start" class="btn-primary" {start_disabled}>⬇ Download</button>
  </div>
</div>"#,
        title = escape_html(&opts.title),
        author = escape_html(&opts.author),
        mp3_dis = if has_audio_opt { "" } else { " disabled" },
        video_panel_body = if has_video_opts {
            video_rows
        } else {
            r#"<div class="video-meta">No adaptive video resolutions found.</div>"#.to_string()
        },
        audio_src = escape_html(&audio_source_summary),
        clip_chk = if clip_initially_open { "checked" } else { "" },
        clip_hid = if clip_initially_open { "" } else { " hidden" },
        in_val = format_time_clock(init_in as f64),
        out_val = format_time_clock(init_out as f64),
        max_val = format_time_clock(total_secs as f64),
        set_in_btn = set_cur_btns.0,
        set_out_btn = set_cur_btns.1,
    ));

    dom::on_click_id("btn-close-modal", |_| close_modal());
    wire_modal_ffmpeg_install(store);

    let mode_is_mp3 = Rc::new(Cell::new(!has_video_opts && has_audio_opt));
    let selected_vidx = Rc::new(Cell::new(default_video_idx));
    let opts_rc = Rc::new(opts);

    if mode_is_mp3.get() {
        switch_modal_mode(true);
    }
    update_clip_feedback(store, &opts_rc.video_id, total_secs, mode_is_mp3.get());

    let m_v = mode_is_mp3.clone();
    let st_mv = store.clone();
    let vid_mv = opts_rc.video_id.clone();
    dom::on_click_id("tab-dl-video", move |_| {
        m_v.set(false);
        switch_modal_mode(false);
        update_clip_feedback(&st_mv, &vid_mv, total_secs, false);
    });

    let m_a = mode_is_mp3.clone();
    let st_ma = store.clone();
    let vid_ma = opts_rc.video_id.clone();
    dom::on_click_id("tab-dl-mp3", move |_| {
        m_a.set(true);
        switch_modal_mode(true);
        update_clip_feedback(&st_ma, &vid_ma, total_secs, true);
    });

    // Clip toggle & Mark In / Mark Out live handlers
    let st_ct = store.clone();
    let vid_ct = opts_rc.video_id.clone();
    let m_ct = mode_is_mp3.clone();
    dom::on_change_id("chk-dl-clip", move |_| {
        let enabled = dom::by_id_input("chk-dl-clip")
            .map(|i| i.checked())
            .unwrap_or(false);
        if let Some(box_el) = dom::by_id("dl-clip-box") {
            let _ = box_el.class_list().toggle_with_force("hidden", !enabled);
        }
        update_clip_feedback(&st_ct, &vid_ct, total_secs, m_ct.get());
    });

    let st_in = store.clone();
    let vid_in = opts_rc.video_id.clone();
    let m_in = mode_is_mp3.clone();
    dom::on_input_id("inp-dl-clip-in", move |_| {
        update_clip_feedback(&st_in, &vid_in, total_secs, m_in.get());
    });

    let st_out = store.clone();
    let vid_out = opts_rc.video_id.clone();
    let m_out = mode_is_mp3.clone();
    dom::on_input_id("inp-dl-clip-out", move |_| {
        update_clip_feedback(&st_out, &vid_out, total_secs, m_out.get());
    });

    let st_ex = store.clone();
    let vid_ex = opts_rc.video_id.clone();
    let m_ex = mode_is_mp3.clone();
    dom::on_change_id("chk-dl-clip-exact", move |_| {
        update_clip_feedback(&st_ex, &vid_ex, total_secs, m_ex.get());
    });

    if let Some(cur) = current_player_secs {
        let st_si = store.clone();
        let vid_si = opts_rc.video_id.clone();
        let m_si = mode_is_mp3.clone();
        dom::on_click_id("btn-dl-set-in", move |_| {
            let live = current_watch_seconds_for(&st_si, &vid_si).unwrap_or(cur);
            if let Some(inp) = dom::by_id_input("inp-dl-clip-in") {
                inp.set_value(&format_time_clock(live as f64));
            }
            update_clip_feedback(&st_si, &vid_si, total_secs, m_si.get());
        });

        let st_so = store.clone();
        let vid_so = opts_rc.video_id.clone();
        let m_so = mode_is_mp3.clone();
        dom::on_click_id("btn-dl-set-out", move |_| {
            let live = current_watch_seconds_for(&st_so, &vid_so).unwrap_or(cur);
            if let Some(inp) = dom::by_id_input("inp-dl-clip-out") {
                inp.set_value(&format_time_clock(live as f64));
            }
            update_clip_feedback(&st_so, &vid_so, total_secs, m_so.get());
        });
    }

    if let Some(list_el) = dom::by_id("dl-video-list") {
        for row in dom::query_all(&list_el, "[data-dl-vidx]") {
            let sel_c = selected_vidx.clone();
            let row_c = row.clone();
            let list_c = list_el.clone();
            dom::on_click(&row, move |_| {
                if let Some(idx) = row_c
                    .get_attribute("data-dl-vidx")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    sel_c.set(idx);
                    for r in dom::query_all(&list_c, "[data-dl-vidx]") {
                        let active = r.get_attribute("data-dl-vidx").and_then(|s| s.parse::<usize>().ok()) == Some(idx);
                        let _ = r.class_list().toggle_with_force("selected", active);
                    }
                }
            });
        }
    }

    let start_fn = Rc::new(RefCell::new({
        let st_s = store.clone();
        let opts_s = opts_rc.clone();
        let m_s = mode_is_mp3.clone();
        let vidx_s = selected_vidx.clone();
        move |prompt_location: bool| {
            let target = if m_s.get() {
                let Some(ref audio) = opts_s.best_audio else {
                    dom::toast("No audio stream available.");
                    return;
                };
                let bitrate_kbps = dom::by_id_select("sel-dl-mp3-bitrate")
                    .and_then(|s| s.value().parse::<u16>().ok())
                    .unwrap_or(192);
                let embed_metadata = dom::by_id_input("chk-dl-mp3-meta")
                    .map(|i| i.checked())
                    .unwrap_or(true);
                DownloadTarget::AudioMp3 {
                    audio_itag: audio.audio_itag,
                    bitrate_kbps,
                    embed_metadata,
                }
            } else {
                let Some(vopt) = opts_s.video_options.get(vidx_s.get()) else {
                    dom::toast("Please select a video resolution.");
                    return;
                };
                DownloadTarget::Video {
                    video_itag: vopt.video_itag,
                    audio_itag: vopt.audio_itag,
                    container: vopt.container.clone(),
                    label: vopt.label.clone(),
                }
            };

            let clip_enabled = dom::by_id_input("chk-dl-clip")
                .map(|i| i.checked())
                .unwrap_or(false);
            let clip = if clip_enabled {
                let raw_in = dom::by_id_input("inp-dl-clip-in")
                    .map(|i| i.value())
                    .unwrap_or_default();
                let raw_out = dom::by_id_input("inp-dl-clip-out")
                    .map(|i| i.value())
                    .unwrap_or_default();
                let Some(start_s) = parse_time_input(&raw_in) else {
                    dom::toast("Invalid Mark In timestamp (use MM:SS or H:MM:SS).");
                    return;
                };
                let Some(end_s) = parse_time_input(&raw_out) else {
                    dom::toast("Invalid Mark Out timestamp (use MM:SS or H:MM:SS).");
                    return;
                };
                if end_s <= start_s {
                    dom::toast("Mark Out must be later than Mark In.");
                    return;
                }
                let exact_cut = !m_s.get()
                    && dom::by_id_input("chk-dl-clip-exact")
                        .map(|i| i.checked())
                        .unwrap_or(false);
                Some(ClipRange {
                    start_seconds: start_s,
                    end_seconds: end_s,
                    exact_cut,
                })
            } else {
                None
            };

            let req = StartDownloadRequest {
                video_id: opts_s.video_id.clone(),
                session_id: Some(opts_s.session_id.clone()),
                title: opts_s.title.clone(),
                author: opts_s.author.clone(),
                thumbnail_url: opts_s.thumbnail_url.clone(),
                target,
                clip,
                prompt_location,
            };

            let st_in = st_s.clone();
            spawn_local(async move {
                match tauri_ipc::start_download(&req).await {
                    Ok(Some(job)) => {
                        upsert_download_job(&st_in, job);
                        close_modal();
                        dom::toast("Download started! Check Downloads in the sidebar.");
                    }
                    Ok(None) => {
                        // User cancelled the Save As file dialog.
                    }
                    Err(e) => {
                        dom::toast(&format!("Download failed to start: {e}"));
                    }
                }
            });
        }
    }));

    let f_default = start_fn.clone();
    dom::on_click_id("btn-dl-start", move |_| {
        (f_default.borrow())(false);
    });

    let f_prompt = start_fn;
    dom::on_click_id("btn-dl-save-as", move |_| {
        (f_prompt.borrow())(true);
    });
}

fn switch_modal_mode(is_mp3: bool) {
    if let Some(tv) = dom::by_id("tab-dl-video") {
        let _ = tv.class_list().toggle_with_force("active", !is_mp3);
    }
    if let Some(tm) = dom::by_id("tab-dl-mp3") {
        let _ = tm.class_list().toggle_with_force("active", is_mp3);
    }
    if let Some(pv) = dom::by_id("panel-dl-video") {
        let _ = pv.class_list().toggle_with_force("hidden", is_mp3);
    }
    if let Some(pm) = dom::by_id("panel-dl-mp3") {
        let _ = pm.class_list().toggle_with_force("hidden", !is_mp3);
    }
}

fn current_watch_seconds_for(store: &AppStore, video_id: &str) -> Option<u64> {
    let matches_watch = {
        let st = store.borrow();
        st.watch
            .as_ref()
            .is_some_and(|w| w.details.video_id == video_id)
    };
    if !matches_watch {
        return None;
    }
    let v = dom::by_id_video("video-player")?;
    let t = v.current_time();
    if t.is_finite() && t >= 0.0 {
        Some(t.floor() as u64)
    } else {
        None
    }
}

/// Parses `SS`, `MM:SS`, or `H:MM:SS` into whole seconds.
fn parse_time_input(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.len() {
        1 => parts[0].trim().parse::<u64>().ok(),
        2 => {
            let m = parts[0].trim().parse::<u64>().ok()?;
            let s = parts[1].trim().parse::<u64>().ok()?;
            if s >= 60 {
                return None;
            }
            Some(m.saturating_mul(60).saturating_add(s))
        }
        3 => {
            let h = parts[0].trim().parse::<u64>().ok()?;
            let m = parts[1].trim().parse::<u64>().ok()?;
            let s = parts[2].trim().parse::<u64>().ok()?;
            if m >= 60 || s >= 60 {
                return None;
            }
            Some(
                h.saturating_mul(3600)
                    .saturating_add(m.saturating_mul(60))
                    .saturating_add(s),
            )
        }
        _ => None,
    }
}

fn update_clip_feedback(store: &AppStore, video_id: &str, total_secs: u64, is_mp3: bool) {
    let raw_in = dom::by_id_input("inp-dl-clip-in")
        .map(|i| i.value())
        .unwrap_or_default();
    let raw_out = dom::by_id_input("inp-dl-clip-out")
        .map(|i| i.value())
        .unwrap_or_default();
    let parsed_in = parse_time_input(&raw_in);
    let parsed_out = parse_time_input(&raw_out);

    let enabled = dom::by_id_input("chk-dl-clip")
        .map(|i| i.checked())
        .unwrap_or(false);
    if enabled {
        store
            .borrow_mut()
            .clip_marks
            .insert(video_id.to_string(), (parsed_in, parsed_out));
    }

    if let Some(summary) = dom::by_id("dl-clip-summary") {
        match (parsed_in, parsed_out) {
            (Some(s), Some(e)) if e > s => {
                let clamped_e = if total_secs > 0 { e.min(total_secs) } else { e };
                let dur = clamped_e.saturating_sub(s);
                let _ = summary.class_list().remove_1("dl-clip-invalid");
                summary.set_text_content(Some(&format!(
                    "Clip length: {} ({} → {}) • Downloads only the clipped segment.",
                    format_time_clock(dur as f64),
                    format_time_clock(s as f64),
                    format_time_clock(clamped_e as f64),
                )));
            }
            (Some(_), Some(_)) => {
                let _ = summary.class_list().add_1("dl-clip-invalid");
                summary.set_text_content(Some("Mark Out must be later than Mark In."));
            }
            _ => {
                let _ = summary.class_list().add_1("dl-clip-invalid");
                summary.set_text_content(Some("Enter timestamps as MM:SS or H:MM:SS (e.g. 1:15)."));
            }
        }
    }

    let exact_cut = !is_mp3
        && dom::by_id_input("chk-dl-clip-exact")
            .map(|i| i.checked())
            .unwrap_or(false);

    if let Some(exact_row) = dom::by_id("dl-clip-exact-row") {
        let _ = exact_row.class_list().toggle_with_force("hidden", is_mp3);
    }

    if let Some(vnote) = dom::by_id("dl-video-mode-note") {
        if enabled && exact_cut {
            vnote.set_text_content(Some(
                "Exact cut override active — clip will re-encode with H.264 + AAC for exact start/end points.",
            ));
        } else {
            vnote.set_inner_html("Stream copy (<code>-c copy</code>) — zero video re-encoding.");
        }
    }

    if let Some(note) = dom::by_id("dl-clip-note") {
        note.set_text_content(Some(if is_mp3 {
            "MP3 clips trim to the exact second and keep ID3 tags & album art."
        } else if exact_cut {
            "Exact cut override enabled — re-encodes with H.264 (CRF 18) + AAC 192 kbps so the clip starts and ends at your exact Mark In / Mark Out timestamps."
        } else {
            "Default: lossless stream copy (-c copy) with keyframe-aligned seek — instant, zero re-encoding (start snaps to nearest keyframe)."
        }));
    }
}
