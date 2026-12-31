//! Watch Page view: Shaka adaptive DASH up to 4K, Audio-Only toggle, Caption track selector,
//! 0.25x–2x playback rate, Theater (full-window) & Fullscreen modes, Screenshot capture,
//! per-category SponsorBlock color/skip support, clickable description timestamps,
//! Add-to-Playlist modal, and isolated YouTube Player Fallback.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use ot_domain::{
    ChannelVideoSort, DefaultViewingMode, HistoryEntry, PlaylistVideo, ScreenshotMode,
    SponsorAction, StoryboardSpec, VideoFormatPreference, WatchedProgressSavingMode,
};

use crate::components::show_playlist_picker_modal;
use crate::dom;
use crate::fmt::{
    chapter_for_time, escape_html, format_duration, format_screenshot_filename, format_time_clock,
    format_views, now_millis, parse_description_chapters, parse_timestamp_seconds,
    render_description_with_timestamps, sponsor_category_setting, sponsor_color_hex,
};
use crate::state::{confirm_unsubscribe_then, mark_video_watched, AppStore, Route};
use crate::tauri_ipc::{self, WatchSessionResponse};
use crate::views::{navigate, navigate_replace};

pub async fn render(store: &AppStore, video_id: String, start_time: f64) {
    ACTIVE_VIDEO_ID.with(|id| *id.borrow_mut() = video_id.clone());
    WATCH_OVERRIDES.with(|ov| {
        let mut guard = ov.borrow_mut();
        if guard.video_id != video_id {
            *guard = WatchOverrides {
                video_id: video_id.clone(),
                ..Default::default()
            };
        }
    });

    {
        let mut st = store.borrow_mut();
        st.skipped_segments.clear();
        st.last_progress_save = 0.0;
        let saved_ao = saved_manual_audio_only(&video_id);
        let saved_th = saved_manual_theater_mode(&video_id);
        st.audio_only = saved_ao
            .unwrap_or(st.settings.default_video_format == VideoFormatPreference::Audio);
        st.theater_mode = saved_th
            .unwrap_or(st.settings.default_viewing_mode == DefaultViewingMode::Fullwindow);
    }

    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div class="watch-container"><div class="status-banner">Loading video {}...</div></div>"#,
        escape_html(&video_id)
    ));

    let watch = match tauri_ipc::prepare_watch(&video_id).await {
        Ok(w) => w,
        Err(e) => {
            main.set_inner_html(&format!(
                r#"<div class="watch-container"><div class="status-banner">Failed to load video: {}</div></div>"#,
                escape_html(&e)
            ));
            return;
        }
    };

    if let Ok(subs) = tauri_ipc::list_subscriptions().await {
        store.borrow_mut().subscriptions = subs;
    }
    {
        let mut st = store.borrow_mut();
        if watch.is_age_restricted {
            st.age_restricted_videos
                .insert(watch.details.video_id.clone());
        }
        st.watch = Some(watch.clone());
    }

    // Automatically resume from saved watch progress if no explicit start_time was supplied.
    let effective_start_time = if start_time > 0.0 {
        start_time
    } else {
        let (save_mode, saved_pos) = {
            let st = store.borrow();
            (
                st.settings.watched_progress_saving_mode,
                st.watched_videos.get(&watch.details.video_id).copied(),
            )
        };
        if save_mode != WatchedProgressSavingMode::Never {
            match saved_pos {
                Some(p)
                    if p > 3.0
                        && (watch.details.length_seconds <= 15
                            || p < (watch.details.length_seconds as f64 - 5.0)) =>
                {
                    p
                }
                _ => 0.0,
            }
        } else {
            0.0
        }
    };

    paint_watch(store, &watch, effective_start_time).await;
}

/// Immediately persists the active Watch player's current playback timestamp to SQLite
/// (called on pause, seek, window unload, and before navigating away from the Watch view).
pub fn flush_current_watch_progress(store: &AppStore) {
    let (is_watch, using_fb, remember, save_mode, video_id) = {
        let st = store.borrow();
        let vid = st.watch.as_ref().map(|w| w.details.video_id.clone());
        (
            matches!(st.route, Route::Watch { .. }),
            st.using_fallback,
            st.settings.remember_history,
            st.settings.watched_progress_saving_mode,
            vid,
        )
    };
    if !is_watch || using_fb || !remember || save_mode == WatchedProgressSavingMode::Never {
        return;
    }
    let Some(vid) = video_id else {
        return;
    };
    let Some(video_el) = dom::by_id_video("video-player") else {
        return;
    };
    let t = video_el.current_time();
    if !t.is_finite() || t <= 1.0 {
        return;
    }
    mark_video_watched(store, &vid, t);
    spawn_local(async move {
        let _ = tauri_ipc::update_watch_progress(&vid, t).await;
    });
}

async fn paint_watch(store: &AppStore, watch: &WatchSessionResponse, start_time: f64) {
    let (s, is_subbed, theater, audio_only) = {
        let st = store.borrow();
        let subbed = st
            .subscriptions
            .iter()
            .any(|c| c.channel_id == watch.details.author_id);
        (st.settings.clone(), subbed, st.theater_mode, st.audio_only)
    };

    let initial_speed =
        saved_manual_speed(&watch.details.video_id).unwrap_or(s.default_playback);
    let speed_options: String = SPEED_RATES
        .iter()
        .map(|r| {
            let sel = if (initial_speed - r).abs() < 0.01 {
                "selected"
            } else {
                ""
            };
            format!("<option value=\"{r}\" {sel}>{r}x</option>")
        })
        .collect();

    let initial_caption_idx =
        resolve_initial_caption_index(watch, s.enable_subtitles_by_default);
    let mut caption_options = format!(
        r#"<option value="" {sel}>Off</option>"#,
        sel = if initial_caption_idx.is_none() {
            "selected"
        } else {
            ""
        }
    );
    for (idx, c) in watch.captions.iter().enumerate() {
        let is_selected = initial_caption_idx == Some(idx);
        caption_options.push_str(&format!(
            "<option value=\"{url}\" data-lang=\"{lang}\" data-auto=\"{is_auto}\" data-name=\"{name}\" {sel}>{name}</option>",
            url = escape_html(&c.proxy_url),
            lang = escape_html(&c.language_code),
            is_auto = if c.is_auto_generated { "1" } else { "0" },
            sel = if is_selected { "selected" } else { "" },
            name = escape_html(&c.name)
        ));
    }

    let (initial_audio_id, _, _) = selected_audio_track_info(watch);
    let audio_track_control = if watch.audio_tracks.len() > 1 {
        let mut opts = String::new();
        for at in &watch.audio_tracks {
            let sel = if at.id == initial_audio_id {
                "selected"
            } else {
                ""
            };
            opts.push_str(&format!(
                "<option value=\"{id}\" data-lang=\"{lang}\" data-role=\"{role}\" {sel}>{label}</option>",
                id = escape_html(&at.id),
                lang = escape_html(&at.language_code),
                role = escape_html(&at.role),
                label = escape_html(&at.label),
            ));
        }
        format!(r#"<label>Audio: <select id="sel-audio-track">{opts}</select></label>"#)
    } else {
        String::new()
    };

    let sb_segments_inner = if s.use_sponsor_block
        && watch.details.length_seconds > 0
        && !watch.sponsor_segments.is_empty()
    {
        let mut inner = String::new();
        for seg in &watch.sponsor_segments {
            let cat_cfg = sponsor_category_setting(&s, seg.category);
            if cat_cfg.skip == SponsorAction::DoNothing {
                continue;
            }
            let left = (seg.start_seconds / watch.details.length_seconds as f64) * 100.0;
            let width = ((seg.end_seconds - seg.start_seconds)
                / watch.details.length_seconds as f64
                * 100.0)
                .max(0.6);
            let color = sponsor_color_hex(&cat_cfg.color);
            inner.push_str(&format!(
                "<div class=\"sb-segment\" style=\"left:{left:.2}%;width:{width:.2}%;background:{color}\" title=\"{cat}: {st}-{en}\"></div>",
                cat = escape_html(seg.category.api_name()),
                st = escape_html(&format_duration(seg.start_seconds as i64)),
                en = escape_html(&format_duration(seg.end_seconds as i64)),
            ));
        }
        inner
    } else {
        String::new()
    };

    let mut info_meta = Vec::new();
    if !s.hide_channel_subscriptions {
        if let Some(ref subs) = watch.details.subscriber_count_text {
            info_meta.push(format!("<span>{}</span>", escape_html(subs)));
        }
    }
    if !s.hide_video_views {
        if let Some(views) = watch.details.view_count {
            info_meta.push(format!("<span>{}</span>", escape_html(&format_views(views))));
        }
    }
    info_meta.push(format!(
        "<span>{}</span>",
        if watch.uses_account {
            "Signed-in session"
        } else {
            "Anonymous session"
        }
    ));

    let desc_html = if s.hide_video_description {
        String::new()
    } else {
        let body = if watch.details.description_text.is_empty() {
            "No description.".to_string()
        } else {
            render_description_with_timestamps(&watch.details.description_text)
        };
        format!("<div id=\"watch-desc\" class=\"watch-description\">{body}</div>")
    };

    let screenshot_btn = if s.enable_screenshot {
        r#"<button type="button" id="btn-screenshot" class="btn" title="Save video frame screenshot">📷 Screenshot</button>"#
    } else {
        ""
    };

    let container_cls = if theater {
        "watch-container watch-theater"
    } else {
        "watch-container"
    };

    let is_upcoming_premiere =
        watch.details.is_upcoming || watch.playability_status == "LIVE_STREAM_OFFLINE";
    let is_age_restricted = watch.is_age_restricted;

    let initial_volume = saved_manual_volume(&watch.details.video_id)
        .unwrap_or(s.default_volume)
        .clamp(0.0, 1.0);
    let initial_muted = saved_manual_muted(&watch.details.video_id).unwrap_or(false);
    let initial_loop = saved_manual_loop(&watch.details.video_id).unwrap_or(false);
    let vol_pct = if initial_muted {
        0
    } else {
        (initial_volume * 100.0).round() as u32
    };
    let total_dur_str = format_time_clock(watch.details.length_seconds as f64);
    let preview_img_style = watch
        .details
        .storyboard
        .as_ref()
        .map(|sb| {
            let (dw, dh) = storyboard_display_dims(sb);
            let sheet0 = sb.sheet_url_template.replace("$M", "0");
            format!(
                "width:{dw}px;height:{dh}px;background-image:url('{}');background-size:{}px auto;background-position:0px 0px;",
                escape_html(&sheet0),
                sb.cols as f64 * dw
            )
        })
        .unwrap_or_else(|| "display:none".to_string());

    let thumb_url = watch
        .details
        .thumbnail_url
        .clone()
        .unwrap_or_else(|| {
            format!(
                "https://i.ytimg.com/vi/{}/hqdefault.jpg",
                watch.details.video_id
            )
        });

    let player_stage_html = if is_upcoming_premiere {
        let reason = watch
            .playability_reason
            .as_deref()
            .filter(|r| !r.is_empty())
            .unwrap_or("This premiere has not started yet.");
        format!(
            r#"<div class="premiere-slate">
      <img class="premiere-slate-bg" src="{thumb}" alt="" />
      <div class="premiere-slate-overlay">
        <span class="upcoming-badge premiere-slate-pill">Upcoming Premiere • Not Yet Viewable</span>
        <div class="premiere-slate-reason">{reason}</div>
        <button type="button" id="btn-premiere-open-yt" class="btn-primary">Open Premiere on YouTube</button>
      </div>
    </div>"#,
            thumb = escape_html(&thumb_url),
            reason = escape_html(reason),
        )
    } else if is_age_restricted {
        let reason = watch
            .playability_reason
            .as_deref()
            .filter(|r| !r.is_empty())
            .unwrap_or("Sign in to confirm your age.");
        format!(
            r#"<div class="premiere-slate">
      <img class="premiere-slate-bg" src="{thumb}" alt="" />
      <div class="premiere-slate-overlay">
        <span class="age-restricted-badge premiere-slate-pill">18+ Age-Restricted • Sign In Required</span>
        <div class="premiere-slate-reason">{reason}</div>
        <div class="age-restricted-slate-sub">YouTube blocks unauthenticated streams for age-restricted videos. Sign in under Settings → Account to play in OpenTube.</div>
        <div class="btn-row" style="justify-content:center">
          <button type="button" id="btn-age-sign-in" class="btn-primary">Sign In (Settings → Account)</button>
          <button type="button" id="btn-age-open-yt" class="btn">Open on YouTube</button>
        </div>
      </div>
    </div>"#,
            thumb = escape_html(&thumb_url),
            reason = escape_html(reason),
        )
    } else {
        let ao_backdrop_cls = if audio_only { "" } else { " hidden" };
        format!(
            r#"<video id="video-player" playsinline crossorigin="anonymous"></video>
    <div id="audio-only-backdrop" class="audio-only-backdrop{ao_backdrop_cls}">
      <img class="audio-only-bg" src="{thumb}" alt="" />
      <div class="audio-only-card">
        <img class="audio-only-thumb" src="{thumb}" alt="" />
        <span class="audio-only-pill">🎧 Audio-Only Mode</span>
        <div class="audio-only-title">{ao_title}</div>
        <div class="audio-only-author">{ao_author}</div>
      </div>
    </div>
    <div id="player-captions" class="player-captions hidden" aria-live="polite"></div>
    <div id="player-buffering-overlay" class="player-buffering-overlay hidden" role="status" aria-live="polite">
      <div class="player-buffering-spinner" aria-hidden="true"></div>
      <span id="player-buffering-label" class="player-buffering-label hidden"></span>
    </div>
    <div id="player-hud" class="player-hud"></div>
    <div id="sabr-backoff-pill" class="sabr-backoff-pill hidden" role="status" aria-live="polite"></div>
    <div id="player-controls" class="player-controls">
      <div id="player-settings-menu" class="player-settings-menu hidden" role="menu" aria-label="Player settings"></div>
      <div class="seek-bar-wrap">
        <div id="seek-preview" class="seek-preview">
          <div id="seek-preview-img" class="seek-preview-img" style="{preview_img_style}"></div>
          <div id="seek-preview-label" class="seek-preview-label">0:00</div>
        </div>
        <div id="seek-bar" class="seek-bar" role="slider" aria-label="Video timeline" tabindex="0">
          <div class="seek-track">
            <div id="seek-buffered" class="seek-buffered"></div>
            <div id="seek-sb-layer" class="seek-sb-layer">{sb_segments_inner}</div>
            <div id="seek-hover-bar" class="seek-hover-bar"></div>
            <div id="seek-played" class="seek-played"></div>
          </div>
          <div id="seek-thumb" class="seek-thumb"></div>
        </div>
      </div>
      <div class="controls-row">
        <div class="controls-left">
          <button type="button" id="ctrl-play" class="ctrl-btn" title="Play / Pause (K)">▶</button>
          <button type="button" id="ctrl-mute" class="ctrl-btn" title="Mute / Unmute (M)">🔊</button>
          <input id="ctrl-volume" class="ctrl-volume" type="range" min="0" max="100" value="{vol_pct}" title="Volume" />
          <span id="ctrl-time" class="ctrl-time">0:00 / {total_dur_str}</span>
        </div>
        <div class="controls-right">
          <button type="button" id="ctrl-rotate-left" class="ctrl-btn ctrl-rotate-btn" title="Rotate Left 90° (Shift+R)" aria-label="Rotate video left 90 degrees">
            <svg class="ctrl-rotate-icon" viewBox="0 0 24 24" width="17" height="17" fill="currentColor" aria-hidden="true"><path d="M7.11 8.53 5.7 7.11C4.8 8.27 4.24 9.61 4.07 11h2.02c.14-.87.49-1.72 1.02-2.47zM6.09 13H4.07c.17 1.39.72 2.73 1.62 3.89l1.41-1.42c-.52-.75-.87-1.59-1.01-2.47zm1.01 5.32c1.16.9 2.51 1.44 3.9 1.61V17.9c-.87-.15-1.71-.49-2.46-1.03L7.1 18.32zM13 4.07V1L8.45 5.55 13 10V6.09c2.84.48 5 2.94 5 5.91s-2.16 5.43-5 5.91v2.02c3.95-.49 7-3.85 7-7.93s-3.05-7.44-7-7.93z"/></svg>
          </button>
          <button type="button" id="ctrl-rotate-right" class="ctrl-btn ctrl-rotate-btn" title="Rotate Right 90° (R)" aria-label="Rotate video right 90 degrees">
            <svg class="ctrl-rotate-icon" viewBox="0 0 24 24" width="17" height="17" fill="currentColor" aria-hidden="true"><path d="M15.55 5.55 11 1v3.07C7.06 4.56 4 7.92 4 12s3.05 7.44 7 7.93v-2.02c-2.84-.48-5-2.94-5-5.91s2.16-5.43 5-5.91V10l4.55-4.45zM19.93 11c-.17-1.39-.72-2.73-1.62-3.89l-1.42 1.42c.54.75.88 1.6 1.02 2.47h2.02zM13 17.9v2.02c1.39-.17 2.74-.71 3.9-1.61l-1.44-1.44c-.75.54-1.59.89-2.46 1.03zm3.89-2.42 1.42 1.41c.9-1.16 1.45-2.5 1.62-3.89h-2.02c-.14.87-.48 1.72-1.02 2.48z"/></svg>
          </button>
          <button type="button" id="ctrl-settings" class="ctrl-btn ctrl-settings-btn" title="Settings" aria-label="Player settings" aria-haspopup="menu" aria-expanded="false">
            <svg class="ctrl-gear-icon" viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true"><path d="M19.14 12.94c.04-.31.06-.63.06-.94s-.02-.63-.06-.94l2.03-1.58a.49.49 0 0 0 .12-.61l-1.92-3.32a.49.49 0 0 0-.59-.22l-2.39.96a7.03 7.03 0 0 0-1.62-.94l-.36-2.54a.48.48 0 0 0-.48-.41h-3.84a.48.48 0 0 0-.48.41l-.36 2.54c-.59.24-1.13.57-1.62.94l-2.39-.96a.49.49 0 0 0-.59.22L2.74 8.87a.48.48 0 0 0 .12.61l2.03 1.58c-.04.31-.06.63-.06.94s.02.63.06.94l-2.03 1.58a.49.49 0 0 0-.12.61l1.92 3.32c.12.22.37.29.59.22l2.39-.96c.5.38 1.03.7 1.62.94l.36 2.54c.05.24.24.41.48.41h3.84c.24 0 .44-.17.48-.41l.36-2.54c.59-.24 1.13-.56 1.62-.94l2.39.96c.22.08.47 0 .59-.22l1.92-3.32c.12-.22.07-.47-.12-.61l-2.01-1.58zM12 15.6A3.6 3.6 0 1 1 12 8.4a3.6 3.6 0 0 1 0 7.2z"/></svg>
            <span id="ctrl-settings-badge" class="ctrl-quality-badge hidden"></span>
          </button>
          <button type="button" id="ctrl-theater" class="ctrl-btn" title="Theater Mode (T)">▭</button>
          <button type="button" id="ctrl-pip" class="ctrl-btn" title="Picture-in-Picture">⧉</button>
          <button type="button" id="ctrl-fullscreen" class="ctrl-btn" title="Fullscreen (F)">⛶</button>
        </div>
      </div>
    </div>"#,
            thumb = escape_html(&thumb_url),
            ao_title = escape_html(&watch.details.title),
            ao_author = escape_html(&watch.details.author),
        )
    };

    let download_disabled = if watch.details.is_live || is_upcoming_premiere {
        " disabled title=\"Live streams and upcoming premieres cannot be downloaded\""
    } else if is_age_restricted {
        " disabled title=\"Sign in via Settings → Account to download age-restricted videos\""
    } else {
        " title=\"Download full video (MP4/MKV) or audio only (MP3)\""
    };
    let clip_disabled = if watch.details.is_live || is_upcoming_premiere {
        " disabled title=\"Live streams and upcoming premieres cannot be clipped\""
    } else if is_age_restricted {
        " disabled title=\"Sign in via Settings → Account to clip age-restricted videos\""
    } else {
        " title=\"Open interactive Clip Scrubber (Mark In / Mark Out — keys I / O)\""
    };

    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div id="watch-container" class="{container_cls}">
  <div id="player-stage" class="player-stage controls-visible">
    {player_stage_html}
  </div>

  <div class="player-toolbar">
    <div class="toolbar-group toolbar-row-playback">
      <label>Quality: <select id="sel-format"><option value="auto">Auto (DASH)</option></select></label>
      <label>Speed: <select id="sel-speed">{speed_options}</select></label>
      <label>Captions: <select id="sel-captions">{caption_options}</select></label>
      {audio_track_control}
      <div class="toolbar-toggles">
        <button type="button" id="btn-rotate-left" class="btn" title="Rotate Left 90° (Shift+R)" aria-label="Rotate video left 90 degrees">↶</button>
        <button type="button" id="btn-rotate-right" class="btn" title="Rotate Right 90° (R)" aria-label="Rotate video right 90 degrees">↷</button>
        <button type="button" id="btn-audio-only" class="btn{ao_cls}" title="Switch between video+audio and audio-only">🎧 Audio</button>
        <button type="button" id="btn-theater" class="btn{th_cls}" title="Toggle Theater Mode (T)">▭ Theater</button>
        <button type="button" id="btn-pip" class="btn">PiP</button>
      </div>
    </div>
    <div class="toolbar-group toolbar-row-actions">
      <button type="button" id="btn-reload-watch" class="btn">↻ Reload</button>
      <button type="button" id="btn-yt-fallback" class="btn" title="Switch between OpenTube player and YouTube's own player">YouTube Player</button>
      {screenshot_btn}
      <button type="button" id="btn-download-video" class="btn"{download_disabled}>⬇ Download</button>
      <button type="button" id="btn-toggle-clip" class="btn"{clip_disabled}>✂ Clip</button>
      <button type="button" id="btn-add-playlist" class="btn">📑 Save</button>
      <button type="button" id="btn-fav" class="btn">★ Favorite</button>
      <button type="button" id="btn-copy-yt" class="btn">Copy Link</button>
      <button type="button" id="btn-open-yt" class="btn">Open in Browser</button>
      <div id="dvr-status-pill" class="dvr-status-pill hidden" role="status" aria-live="polite" title="OpenTube local DVR look-ahead buffer status">
        <span class="dvr-status-dot" aria-hidden="true"></span>
        <span id="dvr-status-text">DVR</span>
      </div>
    </div>
  </div>

  <div id="clip-bar" class="clip-bar hidden">
    <div class="clip-ruler">
      <span>0:00</span>
      <span id="clip-ruler-hint">Drag In/Out handles or click timeline to scrub • Keys: I = Set In, O = Set Out</span>
      <span id="clip-ruler-end">{total_dur_str}</span>
    </div>
    <div id="clip-track" class="clip-track" title="Drag In/Out handles or scrub playhead">
      <div id="clip-range-fill" class="clip-range-fill" style="left:0%;width:100%"></div>
      <div id="clip-handle-in" class="clip-handle" style="left:0%" title="Drag to adjust Mark In"></div>
      <div id="clip-handle-out" class="clip-handle" style="left:100%" title="Drag to adjust Mark Out"></div>
      <div id="clip-playhead" class="clip-playhead" style="left:0%"></div>
    </div>
    <div class="clip-controls-row">
      <div class="clip-marks-group">
        <span class="video-meta">In</span>
        <span id="clip-lbl-in" class="clip-tc-badge">0:00</span>
        <button type="button" id="btn-clip-set-in" class="btn clip-nudge-btn" title="Set Mark In to current playhead (I)">Set In (I)</button>
        <button type="button" id="btn-clip-in-minus" class="btn clip-nudge-btn" title="Move Mark In earlier 1s">−1s</button>
        <button type="button" id="btn-clip-in-plus" class="btn clip-nudge-btn" title="Move Mark In later 1s">+1s</button>

        <span class="video-meta" style="margin-left:8px">Out</span>
        <span id="clip-lbl-out" class="clip-tc-badge">{total_dur_str}</span>
        <button type="button" id="btn-clip-set-out" class="btn clip-nudge-btn" title="Set Mark Out to current playhead (O)">Set Out (O)</button>
        <button type="button" id="btn-clip-out-minus" class="btn clip-nudge-btn" title="Move Mark Out earlier 1s">−1s</button>
        <button type="button" id="btn-clip-out-plus" class="btn clip-nudge-btn" title="Move Mark Out later 1s">+1s</button>

        <span id="clip-lbl-len" class="clip-len-badge">Length: {total_dur_str}</span>
      </div>
      <div class="btn-row" style="margin:0">
        <button type="button" id="btn-clip-preview" class="btn" title="Play from Mark In and auto-pause at Mark Out">▶ Preview Clip</button>
        <button type="button" id="btn-clip-download" class="btn-primary">⬇ Download Clip...</button>
        <button type="button" id="btn-clip-close" class="icon-btn" title="Close Clip Scrubber">✕</button>
      </div>
    </div>
  </div>

  <div class="watch-header">
    <h1 class="watch-title">{title}</h1>
    <div class="watch-info-row">
      <div>
        <strong class="channel-link" id="watch-author">{author}</strong>
        <div class="video-meta">{meta}</div>
      </div>
      <button type="button" id="btn-watch-sub" class="{sub_cls}">{sub_lbl}</button>
    </div>
  </div>

  {desc_html}
</div>"#,
        ao_cls = if audio_only { " btn-active" } else { "" },
        th_cls = if theater { " btn-active" } else { "" },
        title = escape_html(&watch.details.title),
        author = escape_html(&watch.details.author),
        meta = info_meta.join(" <span class=\"meta-dot\">•</span> "),
        sub_cls = if is_subbed { "btn-danger" } else { "btn-primary" },
        sub_lbl = if is_subbed { "Unsubscribe" } else { "Subscribe" },
    ));

    if is_upcoming_premiere {
        let yt_url = format!("https://www.youtube.com/watch?v={}", watch.details.video_id);
        dom::on_click_id("btn-premiere-open-yt", move |_| {
            let u = yt_url.clone();
            spawn_local(async move {
                if let Err(e) = tauri_ipc::open_external_url(&u).await {
                    dom::toast(&format!("Could not open URL: {e}"));
                }
            });
        });
    } else if is_age_restricted {
        let st_acc = store.clone();
        dom::on_click_id("btn-age-sign-in", move |_| {
            st_acc.borrow_mut().settings_tab = "account".to_string();
            navigate(&st_acc, Route::Settings);
        });
        let yt_url = format!("https://www.youtube.com/watch?v={}", watch.details.video_id);
        dom::on_click_id("btn-age-open-yt", move |_| {
            let u = yt_url.clone();
            spawn_local(async move {
                if let Err(e) = tauri_ipc::open_external_url(&u).await {
                    dom::toast(&format!("Could not open URL: {e}"));
                }
            });
        });
    } else if let Some(video_el) = dom::by_id_video("video-player") {
        video_el.set_volume(initial_volume);
        video_el.set_muted(initial_muted);
        video_el.set_default_playback_rate(initial_speed);
        video_el.set_playback_rate(initial_speed);
        video_el.set_loop(initial_loop);

        // Description clickable timestamps
        if let Some(desc_el) = dom::by_id("watch-desc") {
            for btn in dom::query_all(&desc_el, "[data-ts]") {
                let st_ts = store.clone();
                let btn_c = btn.clone();
                dom::on_click(&btn, move |_| {
                    if st_ts.borrow().using_fallback {
                        return;
                    }
                    if let Some(ts) = btn_c.get_attribute("data-ts") {
                        if let Some(secs) = parse_timestamp_seconds(&ts) {
                            if let Some(v) = dom::by_id_video("video-player") {
                                v.set_current_time(secs);
                                let _ = v.play();
                            }
                        }
                    }
                });
            }
        }

        // Wire custom YouTube-style overlay controls & live storyboard seek preview
        let chapters = parse_description_chapters(&watch.details.description_text);
        wire_player_controls(store, watch, &video_el, chapters);
        wire_clip_scrubber(store, watch, &video_el);

        // Mount media stream (Audio-only, Shaka DASH, or legacy muxed)
        mount_selected_stream(store, watch, start_time, audio_only).await;
        if start_time > 3.0 {
            show_player_hud(&format!("Resumed at {}", format_time_clock(start_time)));
        }

        // Default fullscreen if configured
        if s.default_viewing_mode == DefaultViewingMode::Fullscreen {
            let target: web_sys::Element =
                dom::by_id("player-stage").unwrap_or_else(|| video_el.clone().into());
            let _ = tauri_ipc::toggle_fullscreen(&target).await;
        }

        // Record watch history & mark video as watched in live UI state
        if s.remember_history {
            mark_video_watched(store, &watch.details.video_id, start_time);
        }
        let entry = HistoryEntry {
            video_id: watch.details.video_id.clone(),
            title: watch.details.title.clone(),
            author: watch.details.author.clone(),
            author_id: watch.details.author_id.clone(),
            length_seconds: watch.details.length_seconds,
            published: watch.details.published,
            watch_progress: start_time,
            time_watched: now_millis(),
            last_viewed_playlist_id: None,
            last_viewed_playlist_type: None,
            last_viewed_playlist_item_id: None,
        };
        spawn_local(async move {
            let _ = tauri_ipc::record_watch_history(&entry).await;
        });

        // Wake lock + immediate progress save on pause, seeked, ended, and window unload
        dom::on_event(&video_el, "play", |_| {
            spawn_local(async { tauri_ipc::set_prevent_sleep(true).await });
        });
        let st_pause = store.clone();
        dom::on_event(&video_el, "pause", move |_| {
            flush_current_watch_progress(&st_pause);
            spawn_local(async { tauri_ipc::set_prevent_sleep(false).await });
        });
        let st_seeked = store.clone();
        dom::on_event(&video_el, "seeked", move |_| {
            flush_current_watch_progress(&st_seeked);
        });
        let st_ended = store.clone();
        dom::on_event(&video_el, "ended", move |_| {
            flush_current_watch_progress(&st_ended);
            spawn_local(async { tauri_ipc::set_prevent_sleep(false).await });
        });

        // SponsorBlock auto-skip + watch progress saving
        let st_tu = store.clone();
        let watch_tu = watch.clone();
        dom::on_event(&video_el, "timeupdate", move |_| {
            let Some(v) = dom::by_id_video("video-player") else {
                return;
            };
            let t = v.current_time();
            let (use_sb, show_toast, save_mode, settings_snap) = {
                let st = st_tu.borrow();
                (
                    st.settings.use_sponsor_block,
                    st.settings.sponsor_block_show_skipped_toast,
                    st.settings.watched_progress_saving_mode,
                    st.settings.clone(),
                )
            };

            if use_sb && !watch_tu.sponsor_segments.is_empty() {
                for seg in &watch_tu.sponsor_segments {
                    let cat_cfg = sponsor_category_setting(&settings_snap, seg.category);
                    if cat_cfg.skip != SponsorAction::AutoSkip {
                        continue;
                    }
                    let already = st_tu.borrow().skipped_segments.contains(&seg.uuid);
                    if !already && t >= seg.start_seconds && t < seg.end_seconds - 0.5 {
                        st_tu.borrow_mut().skipped_segments.insert(seg.uuid.clone());
                        v.set_current_time(seg.end_seconds);
                        if show_toast {
                            dom::toast(&format!("Skipped {} segment", seg.category.api_name()));
                        }
                        break;
                    }
                }
            }

            if save_mode != WatchedProgressSavingMode::Never && t > 2.0 {
                let now = js_sys::Date::now();
                let last = st_tu.borrow().last_progress_save;
                let interval = if save_mode == WatchedProgressSavingMode::SemiAuto {
                    15_000.0
                } else {
                    3_000.0
                };
                if now - last > interval {
                    st_tu.borrow_mut().last_progress_save = now;
                    if settings_snap.remember_history {
                        mark_video_watched(&st_tu, &watch_tu.details.video_id, t);
                    }
                    let vid = watch_tu.details.video_id.clone();
                    spawn_local(async move {
                        let _ = tauri_ipc::update_watch_progress(&vid, t).await;
                    });
                }
            }
        });

        // Auto fallback on video element error
        let st_err = store.clone();
        dom::on_event(&video_el, "error", move |_| {
            let st = st_err.clone();
            spawn_local(async move {
                let should =
                    st.borrow().settings.use_youtube_player_fallback && !st.borrow().using_fallback;
                if should {
                    let cur = dom::by_id_video("video-player")
                        .map(|v| v.current_time().max(0.0) as u32)
                        .unwrap_or(0);
                    dom::toast("OpenTube player failed — switching to YouTube's player.");
                    toggle_youtube_fallback(&st, true, cur).await;
                } else {
                    dom::toast("Video stream failed to load. Try another quality or enable YouTube Player Fallback.");
                }
            });
        });
    }

    // Toolbar controls
    dom::on_click_id("btn-rotate-left", |_| {
        rotate_video_by(-90, true);
    });

    dom::on_click_id("btn-rotate-right", |_| {
        rotate_video_by(90, true);
    });

    dom::on_change_id("sel-format", |_| {
        if let Some(sel) = dom::by_id_select("sel-format") {
            apply_format_selection(&sel.value(), false);
        }
    });

    dom::on_change_id("sel-speed", |_| {
        if let Some(sel) = dom::by_id_select("sel-speed") {
            if let Ok(rate) = sel.value().parse::<f64>() {
                apply_speed_selection(rate, false);
            }
        }
    });

    dom::on_change_id("sel-captions", |_| {
        if let Some(sel) = dom::by_id_select("sel-captions") {
            apply_caption_selection(&sel.value(), false);
        }
    });

    dom::on_change_id("sel-audio-track", |_| {
        if let Some(sel) = dom::by_id_select("sel-audio-track") {
            apply_audio_track_selection(&sel.value(), false);
        }
    });

    let st_ao = store.clone();
    let watch_ao = watch.clone();
    dom::on_click_id("btn-audio-only", move |_| {
        let (cur_time, was_playing) = dom::by_id_video("video-player")
            .map(|v| (v.current_time(), !v.paused()))
            .unwrap_or((0.0, false));
        let next_ao = {
            let mut st = st_ao.borrow_mut();
            st.audio_only = !st.audio_only;
            st.audio_only
        };
        remember_manual_audio_only(next_ao);
        if let Some(btn) = dom::by_id("btn-audio-only") {
            let _ = btn.class_list().toggle_with_force("btn-active", next_ao);
        }
        if let Some(bd) = dom::by_id("audio-only-backdrop") {
            let _ = bd.class_list().toggle_with_force("hidden", !next_ao);
        }
        let st = st_ao.clone();
        let w = watch_ao.clone();
        spawn_local(async move {
            mount_selected_stream(&st, &w, cur_time, next_ao).await;
            if was_playing {
                if let Some(v) = dom::by_id_video("video-player") {
                    let _ = v.play();
                }
            }
            dom::toast(if next_ao {
                "Switched to Audio-Only mode."
            } else {
                "Switched to Video + Audio."
            });
        });
    });

    let st_th = store.clone();
    dom::on_click_id("btn-theater", move |_| {
        toggle_theater_mode(&st_th);
    });

    dom::on_click_id("btn-pip", |_| {
        spawn_local(async move {
            if let Some(v) = dom::by_id_video("video-player") {
                if let Err(e) = tauri_ipc::toggle_pip(&v).await {
                    dom::toast(&format!("PiP unavailable: {e}"));
                }
            }
        });
    });

    if s.enable_screenshot {
        let st_ss = store.clone();
        let vid_ss = watch.details.video_id.clone();
        dom::on_click_id("btn-screenshot", move |_| {
            let st = st_ss.clone();
            let vid = vid_ss.clone();
            spawn_local(async move {
                let Some(v) = dom::by_id_video("video-player") else {
                    return;
                };
                let cfg = st.borrow().settings.clone();
                let to_clip = cfg.screenshot_mode == ScreenshotMode::Clipboard;
                match tauri_ipc::capture_screenshot(
                    &v,
                    &cfg.screenshot_format,
                    cfg.screenshot_quality,
                    to_clip,
                )
                .await
                {
                    Ok(res) if res.ok && res.copied_to_clipboard => {
                        dom::toast("Screenshot copied to clipboard.");
                    }
                    Ok(res) if res.ok => {
                        let name = format_screenshot_filename(
                            &cfg.screenshot_filename_pattern,
                            &vid,
                            v.current_time(),
                        );
                        match tauri_ipc::save_screenshot_data(
                            &name,
                            &cfg.screenshot_format,
                            res.bytes,
                        )
                        .await
                        {
                            Ok(Some(path)) => dom::toast(&format!("Saved screenshot: {path}")),
                            Ok(None) => {}
                            Err(e) => dom::toast(&format!("Could not save screenshot: {e}")),
                        }
                    }
                    Ok(res) => dom::toast(res.error.as_deref().unwrap_or("Screenshot failed.")),
                    Err(e) => dom::toast(&format!("Screenshot error: {e}")),
                }
            });
        });
    }

    let st_rel = store.clone();
    let vid_rel = watch.details.video_id.clone();
    dom::on_click_id("btn-reload-watch", move |_| {
        snapshot_watch_overrides_before_reload(&st_rel);
        let cur = dom::by_id_video("video-player")
            .map(|v| v.current_time().max(0.0))
            .unwrap_or(0.0);
        navigate_replace(
            &st_rel,
            Route::Watch {
                video_id: vid_rel.clone(),
                start_time: cur,
            },
        );
    });

    let st_fb = store.clone();
    dom::on_click_id("btn-yt-fallback", move |_| {
        let st = st_fb.clone();
        spawn_local(async move {
            let enable = !st.borrow().using_fallback;
            let cur = dom::by_id_video("video-player")
                .map(|v| v.current_time().max(0.0) as u32)
                .unwrap_or(0);
            toggle_youtube_fallback(&st, enable, cur).await;
        });
    });

    let st_dl = store.clone();
    let vid_dl = watch.details.video_id.clone();
    let sid_dl = watch.session_id.clone();
    let title_dl = watch.details.title.clone();
    dom::on_click_id("btn-download-video", move |_| {
        crate::views::downloads::show_download_modal(
            &st_dl,
            vid_dl.clone(),
            Some(sid_dl.clone()),
            title_dl.clone(),
        );
    });

    let st_pl = store.clone();
    let details_pl = watch.details.clone();
    dom::on_click_id("btn-add-playlist", move |_| {
        show_playlist_picker_modal(
            &st_pl,
            PlaylistVideo {
                playlist_item_id: format!("{}-{}", details_pl.video_id, now_millis()),
                video_id: details_pl.video_id.clone(),
                title: details_pl.title.clone(),
                author: details_pl.author.clone(),
                author_id: details_pl.author_id.clone(),
                length_seconds: details_pl.length_seconds,
                published: details_pl.published,
                time_added: now_millis(),
            },
        );
    });

    let st_fav = store.clone();
    let details_fav = watch.details.clone();
    dom::on_click_id("btn-fav", move |_| {
        let target_pl = st_fav
            .borrow()
            .settings
            .quick_bookmark_target_playlist_id
            .clone();
        let pid = if target_pl.is_empty() {
            "favorites".to_string()
        } else {
            target_pl
        };
        let pv = PlaylistVideo {
            playlist_item_id: format!("{}-{}", details_fav.video_id, now_millis()),
            video_id: details_fav.video_id.clone(),
            title: details_fav.title.clone(),
            author: details_fav.author.clone(),
            author_id: details_fav.author_id.clone(),
            length_seconds: details_fav.length_seconds,
            published: details_fav.published,
            time_added: now_millis(),
        };
        spawn_local(async move {
            match tauri_ipc::add_video_to_playlist(&pid, &pv).await {
                Ok(_) => dom::toast("Added to Favorites."),
                Err(e) => dom::toast(&format!("Failed to add to Favorites: {e}")),
            }
        });
    });

    let yt_url = format!("https://www.youtube.com/watch?v={}", watch.details.video_id);
    let url_copy = yt_url.clone();
    dom::on_click_id("btn-copy-yt", move |_| {
        let u = url_copy.clone();
        spawn_local(async move {
            match tauri_ipc::copy_text(&u).await {
                Ok(()) => dom::toast("Copied YouTube link."),
                Err(e) => dom::toast(&format!("Copy failed: {e}")),
            }
        });
    });

    dom::on_click_id("btn-open-yt", move |_| {
        let u = yt_url.clone();
        spawn_local(async move {
            let _ = tauri_ipc::open_external_url(&u).await;
        });
    });

    let st_auth = store.clone();
    let aid = watch.details.author_id.clone();
    dom::on_click_id("watch-author", move |_| {
        if !aid.is_empty() {
            navigate(
                &st_auth,
                Route::Channel {
                    id_or_handle: aid.clone(),
                    sort: ChannelVideoSort::Newest,
                },
            );
        }
    });

    let st_sub = store.clone();
    let d_sub = watch.details.clone();
    dom::on_click_id("btn-watch-sub", move |_| {
        let st = st_sub.clone();
        let d = d_sub.clone();
        let currently_subbed = st
            .borrow()
            .subscriptions
            .iter()
            .any(|c| c.channel_id == d.author_id);
        if currently_subbed {
            let st_unsub = st.clone();
            let author_id = d.author_id.clone();
            let author_name = d.author.clone();
            confirm_unsubscribe_then(&st, &d.author, move || {
                spawn_local(async move {
                    match tauri_ipc::unsubscribe_channel(&author_id).await {
                        Ok(subs) => {
                            st_unsub.borrow_mut().subscriptions = subs;
                            dom::toast(&format!("Unsubscribed from {author_name}"));
                            if let Some(btn) = dom::by_id("btn-watch-sub") {
                                btn.set_class_name("btn-primary");
                                btn.set_text_content(Some("Subscribe"));
                            }
                        }
                        Err(e) => dom::toast(&format!("Unsubscribe failed: {e}")),
                    }
                });
            });
        } else {
            spawn_local(async move {
                match tauri_ipc::subscribe_channel(
                    &d.author_id,
                    &d.author,
                    d.author_thumbnail_url.as_deref(),
                )
                .await
                {
                    Ok(subs) => {
                        st.borrow_mut().subscriptions = subs;
                        dom::toast(&format!("Subscribed to {}", d.author));
                        if let Some(btn) = dom::by_id("btn-watch-sub") {
                            btn.set_class_name("btn-danger");
                            btn.set_text_content(Some("Unsubscribe"));
                        }
                    }
                    Err(e) => dom::toast(&format!("Subscribe failed: {e}")),
                }
            });
        }
    });

    // Auto-switch immediately if InnerTube reported unplayable and fallback is enabled
    if !is_upcoming_premiere
        && !is_age_restricted
        && watch.should_fallback
        && s.use_youtube_player_fallback
    {
        dom::toast("Switching to YouTube's player (fallback).");
        toggle_youtube_fallback(store, true, start_time.max(0.0) as u32).await;
    }
}

async fn mount_selected_stream(
    store: &AppStore,
    watch: &WatchSessionResponse,
    start_time: f64,
    audio_only: bool,
) {
    let Some(video_el) = dom::by_id_video("video-player") else {
        return;
    };
    let Some(format_sel) = dom::by_id_select("sel-format") else {
        return;
    };
    let settings = store.borrow().settings.clone();
    let manual_override = saved_manual_quality(&watch.details.video_id);
    let (pref_audio_id, pref_audio_lang, pref_audio_role) = selected_audio_track_info(watch);

    if let Some(bd) = dom::by_id("audio-only-backdrop") {
        let _ = bd.class_list().toggle_with_force("hidden", !audio_only);
    }

    tauri_ipc::destroy_player().await;

    let prefer_dash = settings.default_video_format != VideoFormatPreference::Legacy;
    let has_adaptive_audio = watch.formats.iter().any(|f| f.has_audio && !f.has_video);
    let has_adaptive_video = watch.formats.iter().any(|f| f.has_video && !f.has_audio);

    if audio_only {
        if prefer_dash && has_adaptive_audio && !watch.audio_manifest_url.is_empty() {
            let st_err = store.clone();
            let on_err = Closure::<dyn FnMut(String)>::new(move |msg: String| {
                let st = st_err.clone();
                spawn_local(async move {
                    if !st.borrow().using_fallback {
                        dom::toast(&format!("Audio player error ({msg}). Try Reload."));
                    }
                });
            });

            let res = tauri_ipc::mount_dash(
                &video_el,
                &watch.audio_manifest_url,
                "auto",
                &pref_audio_lang,
                &pref_audio_role,
                start_time,
                &on_err,
            )
            .await;
            on_err.forget();

            if res.ok {
                let target_rate =
                    saved_manual_speed(&watch.details.video_id).unwrap_or(settings.default_playback);
                video_el.set_default_playback_rate(target_rate);
                video_el.set_playback_rate(target_rate);
                format_sel.set_inner_html(r#"<option value="auto" selected>Audio Only</option>"#);
                sync_player_settings_ui();
                apply_selected_caption(&video_el);

                if start_time > 0.0 && (video_el.current_time() - start_time).abs() > 2.0 {
                    video_el.set_current_time(start_time);
                }
                if settings.autoplay_videos {
                    let _ = video_el.play();
                }
                return;
            }
        }

        let audio_formats: Vec<_> = watch
            .formats
            .iter()
            .filter(|f| f.has_audio && !f.has_video)
            .collect();
        if !audio_formats.is_empty() {
            let preferred_pool: Vec<_> = if !pref_audio_id.is_empty() {
                let filtered: Vec<_> = audio_formats
                    .iter()
                    .copied()
                    .filter(|f| f.audio_track_id.as_deref() == Some(pref_audio_id.as_str()))
                    .collect();
                if filtered.is_empty() {
                    audio_formats.clone()
                } else {
                    filtered
                }
            } else {
                audio_formats.clone()
            };
            let wanted_lbl = manual_override
                .as_deref()
                .and_then(|s| s.strip_prefix("lbl:"));
            let chosen = wanted_lbl
                .and_then(|lbl| {
                    preferred_pool.iter().copied().find(|f| {
                        format!(
                            "{} ({})",
                            f.label,
                            f.mime_type.split(';').next().unwrap_or("")
                        ) == lbl
                    })
                })
                .unwrap_or(preferred_pool[0]);
            let opts: String = preferred_pool
                .iter()
                .map(|f| {
                    let selected = f.proxy_url == chosen.proxy_url;
                    format!(
                        "<option value=\"{}\" {}>{} ({})</option>",
                        escape_html(&f.proxy_url),
                        if selected { "selected" } else { "" },
                        escape_html(&f.label),
                        escape_html(f.mime_type.split(';').next().unwrap_or(""))
                    )
                })
                .collect();
            format_sel.set_inner_html(&opts);
            let target_rate =
                saved_manual_speed(&watch.details.video_id).unwrap_or(settings.default_playback);
            video_el.set_default_playback_rate(target_rate);
            video_el.set_src(&chosen.proxy_url);
            video_el.set_playback_rate(target_rate);
            if start_time > 0.0 {
                video_el.set_current_time(start_time);
            }
            if settings.autoplay_videos {
                let _ = video_el.play();
            }
            reapply_saved_video_rotation(&watch.details.video_id);
            sync_player_settings_ui();
            apply_selected_caption(&video_el);
            return;
        }
    }

    let has_adaptive = has_adaptive_video && has_adaptive_audio;

    if prefer_dash && has_adaptive {
        let st_err = store.clone();
        let on_err = Closure::<dyn FnMut(String)>::new(move |msg: String| {
            let st = st_err.clone();
            spawn_local(async move {
                if st.borrow().settings.use_youtube_player_fallback && !st.borrow().using_fallback {
                    let cur = dom::by_id_video("video-player")
                        .map(|v| v.current_time().max(0.0) as u32)
                        .unwrap_or(0);
                    dom::toast("OpenTube player error — switching to YouTube's player.");
                    toggle_youtube_fallback(&st, true, cur).await;
                } else if !st.borrow().using_fallback {
                    dom::toast(&format!(
                        "Player error ({msg}). Try Reload or click 'YouTube Player'."
                    ));
                }
            });
        });

        let target_quality = match manual_override.as_deref() {
            Some("auto") => "auto",
            Some(v) if v.starts_with("h:") => &v[2..],
            _ => &settings.default_quality,
        };

        let res = tauri_ipc::mount_dash(
            &video_el,
            &watch.manifest_url,
            target_quality,
            &pref_audio_lang,
            &pref_audio_role,
            start_time,
            &on_err,
        )
        .await;
        on_err.forget();

        if res.ok {
            let target_rate =
                saved_manual_speed(&watch.details.video_id).unwrap_or(settings.default_playback);
            video_el.set_default_playback_rate(target_rate);
            video_el.set_playback_rate(target_rate);
            let mut opts = String::from(r#"<option value="auto">Auto (DASH)</option>"#);
            for h in &res.heights {
                opts.push_str(&format!("<option value=\"h:{h}\">{h}p</option>"));
            }
            format_sel.set_inner_html(&opts);
            if let Some(sel_h) = res.selected_height {
                format_sel.set_value(&format!("h:{sel_h}"));
            }
            sync_player_settings_ui();
            apply_selected_caption(&video_el);

            if start_time > 0.0 && (video_el.current_time() - start_time).abs() > 2.0 {
                video_el.set_current_time(start_time);
            }
            if settings.autoplay_videos {
                let _ = video_el.play();
            }
            reapply_saved_video_rotation(&watch.details.video_id);
            return;
        }
    }

    // Legacy muxed fallback
    let wanted_lbl = manual_override
        .as_deref()
        .and_then(|s| s.strip_prefix("lbl:"));
    let initial_url = wanted_lbl
        .and_then(|lbl| {
            watch.formats.iter().find(|f| {
                format!(
                    "{} ({})",
                    f.label,
                    f.mime_type.split(';').next().unwrap_or("")
                ) == lbl
            })
        })
        .map(|f| f.proxy_url.as_str())
        .or(watch.muxed_stream_url.as_deref())
        .or_else(|| watch.formats.first().map(|f| f.proxy_url.as_str()))
        .unwrap_or("");

    let opts: String = watch
        .formats
        .iter()
        .map(|f| {
            let selected = !initial_url.is_empty() && f.proxy_url == initial_url;
            format!(
                "<option value=\"{}\" {}>{} ({})</option>",
                escape_html(&f.proxy_url),
                if selected { "selected" } else { "" },
                escape_html(&f.label),
                escape_html(f.mime_type.split(';').next().unwrap_or(""))
            )
        })
        .collect();
    format_sel.set_inner_html(if opts.is_empty() {
        "<option value=\"\">No stream</option>"
    } else {
        &opts
    });

    if !initial_url.is_empty() {
        let target_rate =
            saved_manual_speed(&watch.details.video_id).unwrap_or(settings.default_playback);
        video_el.set_default_playback_rate(target_rate);
        video_el.set_src(initial_url);
        video_el.set_playback_rate(target_rate);
        if start_time > 0.0 {
            video_el.set_current_time(start_time);
        }
        if settings.autoplay_videos {
            let _ = video_el.play();
        }
    }
    reapply_saved_video_rotation(&watch.details.video_id);
    sync_player_settings_ui();
    apply_selected_caption(&video_el);
}

pub fn toggle_theater_mode(store: &AppStore) {
    let next = {
        let mut st = store.borrow_mut();
        st.theater_mode = !st.theater_mode;
        st.theater_mode
    };
    remember_manual_theater_mode(next);
    if let Some(el) = dom::by_id("watch-container") {
        let _ = el.class_list().toggle_with_force("watch-theater", next);
    }
    if let Some(btn) = dom::by_id("btn-theater") {
        let _ = btn.class_list().toggle_with_force("btn-active", next);
    }
}

pub async fn toggle_youtube_fallback(store: &AppStore, enable: bool, start_seconds: u32) {
    let Some(stage) = dom::by_id("player-stage") else {
        return;
    };
    let (vid, already_fallback) = {
        let st = store.borrow();
        let Some(w) = st.watch.as_ref() else {
            return;
        };
        (w.details.video_id.clone(), st.using_fallback)
    };

    if enable {
        if already_fallback {
            return;
        }
        // Mark active before awaiting so simultaneous Shaka + <video> error events cannot race.
        store.borrow_mut().using_fallback = true;
        if let Some(v) = dom::by_id_video("video-player") {
            let _ = v.pause();
        }
        if let Some(ctrl) = dom::by_id("player-controls") {
            let _ = ctrl.class_list().add_1("hidden");
        }
        if let Some(ov) = dom::by_id("player-buffering-overlay") {
            let _ = ov.class_list().add_1("hidden");
        }
        close_player_settings_menu();
        let r = stage.get_bounding_client_rect();
        match tauri_ipc::open_youtube_fallback(
            &vid,
            start_seconds,
            r.left(),
            r.top(),
            r.width(),
            r.height(),
        )
        .await
        {
            Ok(()) => {
                if let Some(btn) = dom::by_id("btn-yt-fallback") {
                    btn.set_text_content(Some("Back to OpenTube Player"));
                }
                let st_obs = store.clone();
                let on_rect = Closure::<dyn FnMut(f64, f64, f64, f64)>::new(
                    move |x: f64, y: f64, w: f64, h: f64| {
                        if !st_obs.borrow().using_fallback {
                            return;
                        }
                        spawn_local(async move {
                            tauri_ipc::resize_youtube_fallback(x, y, w, h).await;
                        });
                    },
                );
                tauri_ipc::bridge_observe_fallback_bounds(&stage, &dom::main_el(), &on_rect);
                on_rect.forget();
            }
            Err(e) => {
                store.borrow_mut().using_fallback = false;
                if let Some(ctrl) = dom::by_id("player-controls") {
                    let _ = ctrl.class_list().remove_1("hidden");
                }
                dom::toast(&format!("Could not open YouTube player fallback: {e}"));
            }
        }
    } else {
        store.borrow_mut().using_fallback = false;
        tauri_ipc::bridge_stop_fallback_observer();
        tauri_ipc::close_youtube_fallback().await;
        if let Some(ctrl) = dom::by_id("player-controls") {
            let _ = ctrl.class_list().remove_1("hidden");
        }
        if let Some(btn) = dom::by_id("btn-yt-fallback") {
            btn.set_text_content(Some("YouTube Player"));
        }
    }
}

pub fn show_player_hud(text: &str) {
    thread_local! {
        static HUD_TIMER: Cell<Option<i32>> = const { Cell::new(None) };
    }
    let Some(hud) = dom::by_id("player-hud") else {
        return;
    };
    hud.set_text_content(Some(text));
    let _ = hud.class_list().add_1("visible");

    HUD_TIMER.with(|cell| {
        if let Some(id) = cell.take() {
            dom::window().clear_timeout_with_handle(id);
        }
        let hud_c = hud.clone();
        let cb = Closure::<dyn FnMut()>::once(move || {
            let _ = hud_c.class_list().remove_1("visible");
            HUD_TIMER.with(|c| c.set(None));
        });
        if let Ok(id) = dom::window().set_timeout_with_callback_and_timeout_and_arguments_0(
            cb.as_ref().unchecked_ref(),
            900,
        ) {
            cell.set(Some(id));
        }
        cb.forget();
    });
}

fn storyboard_display_dims(sb: &StoryboardSpec) -> (f64, f64) {
    let max_w = 224.0;
    let max_h = 156.0;
    let fw = sb.frame_width.max(1) as f64;
    let fh = sb.frame_height.max(1) as f64;
    let scale = (max_w / fw).min(max_h / fh);
    ((fw * scale).round().max(48.0), (fh * scale).round().max(27.0))
}

fn effective_duration(video: &web_sys::HtmlVideoElement, fallback_secs: i64) -> f64 {
    let d = video.duration();
    if d.is_finite() && d > 0.0 {
        d
    } else {
        fallback_secs.max(0) as f64
    }
}

fn format_compact_bytes(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * MIB;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.0} MB", b / MIB)
    } else if bytes >= 1024 {
        format!("{:.0} KB", b / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn format_live_speed(bps: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bps as f64;
    if b >= MIB {
        format!("{:.1} MB/s", b / MIB)
    } else {
        format!("{:.0} KB/s", b / 1024.0)
    }
}

fn update_dvr_toolbar_pill(status: &tauri_ipc::DvrStatus, cur_sec: f64, dur_sec: f64) {
    let (Some(pill), Some(text_el)) = (dom::by_id("dvr-status-pill"), dom::by_id("dvr-status-text"))
    else {
        return;
    };
    let _ = pill.class_list().remove_1("hidden");

    let mode_lbl = if status.mode.eq_ignore_ascii_case("ram") {
        "RAM"
    } else {
        "Disk"
    };

    let ahead_sec = status
        .ranges
        .iter()
        .find(|&&(s, e)| s <= cur_sec + 1.5 && e > cur_sec)
        .map(|&(_, e)| (e - cur_sec).max(0.0))
        .unwrap_or(0.0);

    let total_cached_sec: f64 = status
        .ranges
        .iter()
        .map(|&(s, e)| (e - s).max(0.0))
        .sum::<f64>()
        .min(dur_sec.max(0.0));
    let cached_pct = if dur_sec > 0.0 {
        ((total_cached_sec / dur_sec) * 100.0)
            .clamp(0.0, 100.0)
            .round() as u32
    } else {
        0
    };
    let is_full = dur_sec > 0.0 && total_cached_sec >= (dur_sec - 2.0).max(1.0);

    let is_warn = status.state == "Backoff" || status.state == "Reconnecting";
    let is_active =
        status.prefetching || status.state == "Fetching" || status.state == "DVR Prefetch" || status.speed_bps > 0;
    let is_ready = !is_warn && !is_active && status.cached_bytes > 0;

    let _ = pill.class_list().toggle_with_force("dvr-warn", is_warn);
    let _ = pill
        .class_list()
        .toggle_with_force("dvr-active", !is_warn && is_active);
    let _ = pill.class_list().toggle_with_force("dvr-ready", is_ready);

    let mut parts: Vec<String> = Vec::with_capacity(5);
    if status.state == "Backoff" && status.backoff_ms > 0 {
        let secs = ((status.backoff_ms as f64) / 1000.0).ceil() as u64;
        parts.push(format!("Backoff {secs}s"));
    } else if status.state == "Reconnecting" {
        parts.push("Reconnecting…".to_string());
    } else {
        parts.push(format!("DVR {mode_lbl}"));
    }

    if status.speed_bps > 0 {
        parts.push(format_live_speed(status.speed_bps));
    }

    if status.in_flight_total_bytes > 0 && status.in_flight_bytes > 0 {
        parts.push(format!(
            "{}/{}",
            format_compact_bytes(status.in_flight_bytes),
            format_compact_bytes(status.in_flight_total_bytes)
        ));
    }

    if is_full {
        parts.push("100%".to_string());
    } else if ahead_sec >= 1.0 {
        parts.push(format!("+{}", format_time_clock(ahead_sec)));
    } else if cached_pct > 0 {
        parts.push(format!("{cached_pct}%"));
    }

    if status.cached_bytes > 0 {
        parts.push(format_compact_bytes(status.cached_bytes));
    }

    text_el.set_text_content(Some(&parts.join(" • ")));

    let budget_str = if status.max_disk_bytes > 0 {
        format_compact_bytes(status.max_disk_bytes)
    } else {
        "Auto".to_string()
    };
    let tooltip = format!(
        "OpenTube DVR ({mode_lbl}) — State: {} | Speed: {} | Cached: {} / {} ({cached_pct}%, +{} ahead) | Downloaded: {} | Reconnects: {}\nSeek bar: Red = played • White = player MSE buffer • Blue = OpenTube DVR buffer",
        if status.state.is_empty() { "Idle" } else { &status.state },
        if status.speed_bps > 0 {
            format_live_speed(status.speed_bps)
        } else {
            "0 KB/s (idle)".to_string()
        },
        format_compact_bytes(status.cached_bytes),
        budget_str,
        format_time_clock(ahead_sec),
        format_compact_bytes(status.total_downloaded_bytes),
        status.reconnects,
    );
    let _ = pill.set_attribute("title", &tooltip);
}

fn wire_player_controls(
    store: &AppStore,
    watch: &WatchSessionResponse,
    video_el: &web_sys::HtmlVideoElement,
    chapters: Vec<(f64, String)>,
) {
    let fallback_len = watch.details.length_seconds;
    let storyboard = watch.details.storyboard.clone();
    let chapters_rc = Rc::new(chapters);
    let is_dragging = Rc::new(Cell::new(false));
    let is_hovering_controls = Rc::new(Cell::new(false));
    let hide_timer: Rc<Cell<Option<i32>>> = Rc::new(Cell::new(None));
    let last_sheet_url: Rc<RefCell<String>> = Rc::new(RefCell::new(
        storyboard
            .as_ref()
            .map(|sb| sb.sheet_url_template.replace("$M", "0"))
            .unwrap_or_default(),
    ));

    // Helper: schedule auto-hide of controls while video is playing
    let schedule_hide = {
        let timer = hide_timer.clone();
        let drag = is_dragging.clone();
        let hov = is_hovering_controls.clone();
        let vid = video_el.clone();
        Rc::new(move || {
            if let Some(id) = timer.take() {
                dom::window().clear_timeout_with_handle(id);
            }
            if let Some(stage) = dom::by_id("player-stage") {
                let _ = stage.class_list().add_1("controls-visible");
            }
            if vid.paused() || drag.get() || hov.get() || is_player_settings_open() {
                return;
            }
            let drag_c = drag.clone();
            let hov_c = hov.clone();
            let vid_c = vid.clone();
            let timer_c = timer.clone();
            let cb = Closure::<dyn FnMut()>::once(move || {
                timer_c.set(None);
                if !vid_c.paused() && !drag_c.get() && !hov_c.get() && !is_player_settings_open() {
                    if let Some(stage) = dom::by_id("player-stage") {
                        let _ = stage.class_list().remove_1("controls-visible");
                    }
                }
            });
            if let Ok(id) = dom::window().set_timeout_with_callback_and_timeout_and_arguments_0(
                cb.as_ref().unchecked_ref(),
                2600,
            ) {
                timer.set(Some(id));
            }
            cb.forget();
        })
    };

    let last_buffered_sig: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
    let dvr_ranges: Rc<RefCell<Vec<(f64, f64)>>> = Rc::new(RefCell::new(Vec::new()));

    // Helper: sync play button, time label, played bar/thumb, DVR + MSE buffered ranges, and volume
    let sync_ui = {
        let vid = video_el.clone();
        let drag = is_dragging.clone();
        let last_buf_sig = last_buffered_sig.clone();
        let dvr_ranges_c = dvr_ranges.clone();
        Rc::new(move || {
            let dur = effective_duration(&vid, fallback_len);
            let cur = vid.current_time().max(0.0);

            if let Some(btn) = dom::by_id("ctrl-play") {
                btn.set_text_content(Some(if vid.paused() { "▶" } else { "⏸" }));
            }
            if let Some(btn) = dom::by_id("ctrl-mute") {
                let muted = vid.muted() || vid.volume() <= 0.001;
                btn.set_text_content(Some(if muted { "🔇" } else { "🔊" }));
            }
            if let Some(vol) = dom::by_id_input("ctrl-volume") {
                let vpct = if vid.muted() {
                    0
                } else {
                    (vid.volume().clamp(0.0, 1.0) * 100.0).round() as u32
                };
                vol.set_value(&vpct.to_string());
            }

            if !drag.get() {
                let pct = if dur > 0.0 {
                    ((cur / dur) * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                };
                if let Some(played) = dom::by_id_html("seek-played") {
                    let _ = played.style().set_property("width", &format!("{pct:.3}%"));
                }
                if let Some(thumb) = dom::by_id_html("seek-thumb") {
                    let _ = thumb.style().set_property("left", &format!("{pct:.3}%"));
                }
                if let Some(lbl) = dom::by_id("ctrl-time") {
                    lbl.set_text_content(Some(&format!(
                        "{} / {}",
                        format_time_clock(cur),
                        format_time_clock(dur)
                    )));
                }
            }

            if dur > 0.0 {
                if let Some(buf_el) = dom::by_id("seek-buffered") {
                    let mut html = String::new();
                    for &(s, e) in dvr_ranges_c.borrow().iter() {
                        if e > s {
                            let left = ((s / dur) * 100.0).clamp(0.0, 100.0);
                            let right = ((e / dur) * 100.0).clamp(left, 100.0);
                            let width = (right - left).max(0.15);
                            html.push_str(&format!(
                                "<div class=\"seek-dvr-range\" style=\"left:{left:.2}%;width:{width:.2}%\"></div>"
                            ));
                        }
                    }
                    let ranges = vid.buffered();
                    for i in 0..ranges.length() {
                        if let (Ok(s), Ok(e)) = (ranges.start(i), ranges.end(i)) {
                            if e > s {
                                let left = ((s / dur) * 100.0).clamp(0.0, 100.0);
                                let right = ((e / dur) * 100.0).clamp(left, 100.0);
                                let width = (right - left).max(0.15);
                                html.push_str(&format!(
                                    "<div class=\"seek-buffered-range\" style=\"left:{left:.2}%;width:{width:.2}%\"></div>"
                                ));
                            }
                        }
                    }
                    if *last_buf_sig.borrow() != html {
                        buf_el.set_inner_html(&html);
                        *last_buf_sig.borrow_mut() = html;
                    }
                }
            }
        })
    };

    // Poll OpenTube's local DVR container & live download telemetry every 1s so the seek bar
    // and toolbar pill show real-time download rate, active segment progress, and look-ahead depth.
    {
        thread_local! {
            static DVR_POLL_INTERVAL: Cell<Option<i32>> = const { Cell::new(None) };
        }
        DVR_POLL_INTERVAL.with(|cell| {
            if let Some(prev) = cell.take() {
                dom::window().clear_interval_with_handle(prev);
            }
        });
        if !watch.dvr_status_url.is_empty() {
            let dvr_url = watch.dvr_status_url.clone();
            let vid_id = watch.details.video_id.clone();
            let dvr_ranges_poll = dvr_ranges.clone();
            let sync_poll = sync_ui.clone();
            let st_poll = store.clone();
            let vid_poll = video_el.clone();

            let poll_once = Rc::new(move || {
                let still_active = ACTIVE_VIDEO_ID.with(|id| *id.borrow() == vid_id)
                    && dom::by_id("seek-buffered").is_some();
                if !still_active {
                    DVR_POLL_INTERVAL.with(|cell| {
                        if let Some(id) = cell.take() {
                            dom::window().clear_interval_with_handle(id);
                        }
                    });
                    return;
                }
                if st_poll.borrow().using_fallback {
                    if let Some(pill) = dom::by_id("dvr-status-pill") {
                        let _ = pill.class_list().add_1("hidden");
                    }
                    return;
                }
                let url = dvr_url.clone();
                let ranges_c = dvr_ranges_poll.clone();
                let su = sync_poll.clone();
                let vid_c = vid_poll.clone();
                spawn_local(async move {
                    if let Some(status) = tauri_ipc::fetch_dvr_status(&url).await {
                        *ranges_c.borrow_mut() = status.ranges.clone();
                        let dur = effective_duration(&vid_c, fallback_len);
                        let cur = vid_c.current_time().max(0.0);
                        update_dvr_toolbar_pill(&status, cur, dur);
                        su();
                    }
                });
            });

            // Trigger an immediate initial poll so telemetry appears right away on load.
            poll_once();
            let poll_tick = poll_once.clone();
            let cb = Closure::<dyn FnMut()>::new(move || poll_tick());
            if let Ok(id) = dom::window().set_interval_with_callback_and_timeout_and_arguments_0(
                cb.as_ref().unchecked_ref(),
                1000,
            ) {
                DVR_POLL_INTERVAL.with(|cell| cell.set(Some(id)));
            }
            cb.forget();
        }
    }

    // Debounced buffering overlay (200ms before spinner, 1.2s before quality label) so instant
    // local-cache seeks never flicker while slow/4K seeks give crisp feedback.
    let buf_show_timer: Rc<Cell<Option<i32>>> = Rc::new(Cell::new(None));
    let buf_label_timer: Rc<Cell<Option<i32>>> = Rc::new(Cell::new(None));
    let is_buffering: Rc<Cell<bool>> = Rc::new(Cell::new(false));

    let clear_buffering_timers = {
        let st_t = buf_show_timer.clone();
        let lb_t = buf_label_timer.clone();
        Rc::new(move || {
            if let Some(id) = st_t.take() {
                dom::window().clear_timeout_with_handle(id);
            }
            if let Some(id) = lb_t.take() {
                dom::window().clear_timeout_with_handle(id);
            }
        })
    };

    let set_buffering_ui = {
        let flag = is_buffering.clone();
        let st_t = buf_show_timer.clone();
        let lb_t = buf_label_timer.clone();
        let clear_t = clear_buffering_timers.clone();
        Rc::new(move |active: bool, is_seeking: bool| {
            if !active {
                flag.set(false);
                clear_t();
                if let Some(ov) = dom::by_id("player-buffering-overlay") {
                    let _ = ov.class_list().add_1("hidden");
                }
                if let Some(lbl) = dom::by_id("player-buffering-label") {
                    let _ = lbl.class_list().add_1("hidden");
                    lbl.set_text_content(Some(""));
                }
                return;
            }
            if flag.get() {
                return;
            }
            flag.set(true);
            clear_t();

            let flag_s = flag.clone();
            let st_t_c = st_t.clone();
            let show_cb = Closure::<dyn FnMut()>::once(move || {
                st_t_c.set(None);
                if flag_s.get() {
                    if let Some(ov) = dom::by_id("player-buffering-overlay") {
                        let _ = ov.class_list().remove_1("hidden");
                    }
                }
            });
            if let Ok(id) = dom::window().set_timeout_with_callback_and_timeout_and_arguments_0(
                show_cb.as_ref().unchecked_ref(),
                200,
            ) {
                st_t.set(Some(id));
            }
            show_cb.forget();

            let flag_l = flag.clone();
            let lb_t_c = lb_t.clone();
            let label_cb = Closure::<dyn FnMut()>::once(move || {
                lb_t_c.set(None);
                if flag_l.get() {
                    if let Some(lbl) = dom::by_id("player-buffering-label") {
                        let (res_disp, _) = current_resolution_display();
                        let verb = if is_seeking { "Seeking" } else { "Buffering" };
                        let text = if res_disp.is_empty() || res_disp == "Auto" {
                            format!("{verb}…")
                        } else {
                            format!("{verb} {res_disp}…")
                        };
                        lbl.set_text_content(Some(&text));
                        let _ = lbl.class_list().remove_1("hidden");
                    }
                }
            });
            if let Ok(id) = dom::window().set_timeout_with_callback_and_timeout_and_arguments_0(
                label_cb.as_ref().unchecked_ref(),
                1200,
            ) {
                lb_t.set(Some(id));
            }
            label_cb.forget();
        })
    };

    {
        let sb = set_buffering_ui.clone();
        let vid_b = video_el.clone();
        dom::on_event(video_el, "ot-buffering", move |ev| {
            let active = js_sys::Reflect::get(&ev, &wasm_bindgen::JsValue::from_str("detail"))
                .ok()
                .and_then(|d| {
                    js_sys::Reflect::get(&d, &wasm_bindgen::JsValue::from_str("buffering")).ok()
                })
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            sb(active, vid_b.seeking());
        });
    }
    {
        let sb = set_buffering_ui.clone();
        let vid_b = video_el.clone();
        dom::on_event(video_el, "waiting", move |_| {
            if !vid_b.paused() || vid_b.seeking() {
                sb(true, vid_b.seeking());
            }
        });
    }
    {
        let sb = set_buffering_ui.clone();
        let vid_b = video_el.clone();
        dom::on_event(video_el, "seeking", move |_| {
            if vid_b.ready_state() < 3 {
                sb(true, true);
            }
        });
    }
    for ev_name in ["playing", "canplay", "canplaythrough", "seeked", "ended", "error"] {
        let sb = set_buffering_ui.clone();
        dom::on_event(video_el, ev_name, move |_| sb(false, false));
    }
    {
        let sb = set_buffering_ui.clone();
        let vid_b = video_el.clone();
        dom::on_event(video_el, "pause", move |_| {
            if !vid_b.seeking() {
                sb(false, false);
            }
        });
    }

    // Initial sync
    sync_ui();
    close_player_settings_menu();
    sync_player_settings_ui();

    // Sync on media lifecycle events
    for ev_name in [
        "timeupdate",
        "progress",
        "loadedmetadata",
        "durationchange",
        "volumechange",
        "seeking",
        "seeked",
    ] {
        let su = sync_ui.clone();
        dom::on_event(video_el, ev_name, move |_| su());
    }
    for ev_name in ["ratechange", "ot-quality-change"] {
        dom::on_event(video_el, ev_name, |_| sync_player_settings_ui());
    }
    {
        let vid_vol = video_el.clone();
        dom::on_event(video_el, "volumechange", move |_| {
            remember_manual_volume(vid_vol.volume(), vid_vol.muted());
        });
    }
    for ev_name in ["play", "pause", "ended"] {
        let su = sync_ui.clone();
        let sh = schedule_hide.clone();
        dom::on_event(video_el, ev_name, move |_| {
            su();
            sh();
        });
    }

    // Click video to dismiss open settings menu or toggle play/pause; double-click to fullscreen
    let vid_click = video_el.clone();
    let sh_click = schedule_hide.clone();
    dom::on_click(video_el, move |_| {
        if is_player_settings_open() {
            close_player_settings_menu();
            sh_click();
            return;
        }
        if vid_click.paused() {
            let _ = vid_click.play();
        } else {
            let _ = vid_click.pause();
        }
        sh_click();
    });
    dom::on_mouse(video_el, "dblclick", |_| {
        spawn_local(async {
            if let Some(stage) = dom::by_id("player-stage") {
                let _ = tauri_ipc::toggle_fullscreen(&stage).await;
            }
        });
    });

    // Stage hover / mousemove shows controls and resets auto-hide timer
    if let Some(stage) = dom::by_id("player-stage") {
        let sh = schedule_hide.clone();
        dom::on_mouse(&stage, "mousemove", move |_| sh());
        let drag_l = is_dragging.clone();
        let vid_l = video_el.clone();
        dom::on_mouse(&stage, "mouseleave", move |_| {
            if !vid_l.paused() && !drag_l.get() && !is_player_settings_open() {
                if let Some(st) = dom::by_id("player-stage") {
                    let _ = st.class_list().remove_1("controls-visible");
                }
            }
        });
    }
    if let Some(ctrl) = dom::by_id("player-controls") {
        let hov_in = is_hovering_controls.clone();
        let sh_in = schedule_hide.clone();
        dom::on_mouse(&ctrl, "mouseenter", move |_| {
            hov_in.set(true);
            sh_in();
        });
        let hov_out = is_hovering_controls.clone();
        let sh_out = schedule_hide.clone();
        dom::on_mouse(&ctrl, "mouseleave", move |_| {
            hov_out.set(false);
            sh_out();
        });
    }

    // Rotate Left / Rotate Right overlay buttons
    let sh_rl = schedule_hide.clone();
    dom::on_click_id("ctrl-rotate-left", move |_| {
        rotate_video_by(-90, true);
        sh_rl();
    });

    let sh_rr = schedule_hide.clone();
    dom::on_click_id("ctrl-rotate-right", move |_| {
        rotate_video_by(90, true);
        sh_rr();
    });

    // FreeTube-style overlay settings gear button & menu
    let sh_gear = schedule_hide.clone();
    dom::on_click_id("ctrl-settings", move |ev| {
        ev.stop_propagation();
        if is_player_settings_open() {
            close_player_settings_menu();
        } else {
            open_player_settings_menu(SettingsMenuPage::Root);
        }
        sh_gear();
    });
    if let Some(menu) = dom::by_id("player-settings-menu") {
        dom::on_click(&menu, |ev| {
            ev.stop_propagation();
        });
    }

    // Play/Pause button
    let vid_pp = video_el.clone();
    dom::on_click_id("ctrl-play", move |_| {
        if vid_pp.paused() {
            let _ = vid_pp.play();
        } else {
            let _ = vid_pp.pause();
        }
    });

    // Mute button & volume slider
    let vid_m = video_el.clone();
    dom::on_click_id("ctrl-mute", move |_| {
        if vid_m.muted() || vid_m.volume() <= 0.001 {
            vid_m.set_muted(false);
            if vid_m.volume() <= 0.001 {
                vid_m.set_volume(0.75);
            }
        } else {
            vid_m.set_muted(true);
        }
    });

    let vid_v = video_el.clone();
    dom::on_input_id("ctrl-volume", move |_| {
        if let Some(inp) = dom::by_id_input("ctrl-volume") {
            let v = inp.value().parse::<f64>().unwrap_or(100.0).clamp(0.0, 100.0) / 100.0;
            vid_v.set_muted(v <= 0.001);
            vid_v.set_volume(v);
        }
    });
    dom::on_change_id("ctrl-volume", |_| {
        if let Some(inp) = dom::by_id_input("ctrl-volume") {
            let _ = inp.blur();
        }
    });

    // Theater / PiP / Fullscreen overlay buttons
    let st_th = store.clone();
    dom::on_click_id("ctrl-theater", move |_| toggle_theater_mode(&st_th));

    let vid_pip = video_el.clone();
    dom::on_click_id("ctrl-pip", move |_| {
        let v = vid_pip.clone();
        spawn_local(async move {
            let _ = tauri_ipc::toggle_pip(&v).await;
        });
    });

    dom::on_click_id("ctrl-fullscreen", |_| {
        spawn_local(async {
            if let Some(stage) = dom::by_id("player-stage") {
                let _ = tauri_ipc::toggle_fullscreen(&stage).await;
            }
        });
    });

    // Interactive Seek Bar + Live Storyboard Preview Popup
    let Some(seek_bar) = dom::by_id("seek-bar") else {
        return;
    };

    let update_preview_at = {
        let bar = seek_bar.clone();
        let vid = video_el.clone();
        let sb_opt = storyboard.clone();
        let chaps = chapters_rc.clone();
        let drag = is_dragging.clone();
        let last_url = last_sheet_url.clone();
        Rc::new(move |client_x: f64| -> f64 {
            let rect = bar.get_bounding_client_rect();
            let bar_w = rect.width().max(1.0);
            let rel_x = (client_x - rect.left()).clamp(0.0, bar_w);
            let frac = (rel_x / bar_w).clamp(0.0, 1.0);
            let dur = effective_duration(&vid, fallback_len);
            let hover_secs = frac * dur;

            if let Some(hov) = dom::by_id_html("seek-hover-bar") {
                let _ = hov
                    .style()
                    .set_property("width", &format!("{:.3}%", frac * 100.0));
            }

            if drag.get() {
                if let Some(played) = dom::by_id_html("seek-played") {
                    let _ = played
                        .style()
                        .set_property("width", &format!("{:.3}%", frac * 100.0));
                }
                if let Some(thumb) = dom::by_id_html("seek-thumb") {
                    let _ = thumb
                        .style()
                        .set_property("left", &format!("{:.3}%", frac * 100.0));
                }
                if let Some(lbl) = dom::by_id("ctrl-time") {
                    lbl.set_text_content(Some(&format!(
                        "{} / {}",
                        format_time_clock(hover_secs),
                        format_time_clock(dur)
                    )));
                }
            }

            if let Some(preview) = dom::by_id_html("seek-preview") {
                let mut disp_w = 120.0f64;
                if let Some(ref sb) = sb_opt {
                    let (dw, dh) = storyboard_display_dims(sb);
                    disp_w = dw;
                    let frame_idx = if sb.interval_ms > 0 {
                        ((hover_secs * 1000.0) / sb.interval_ms as f64)
                            .floor()
                            .max(0.0) as u32
                    } else {
                        (frac * sb.frame_count as f64).floor().max(0.0) as u32
                    }
                    .min(sb.frame_count.saturating_sub(1));

                    let per_sheet = (sb.cols * sb.rows).max(1);
                    let sheet_idx = frame_idx / per_sheet;
                    let local_idx = frame_idx % per_sheet;
                    let col = local_idx % sb.cols;
                    let row = local_idx / sb.cols;
                    let sheet_url = sb.sheet_url_template.replace("$M", &sheet_idx.to_string());

                    if let Some(img_el) = dom::by_id_html("seek-preview-img") {
                        let st = img_el.style();
                        if *last_url.borrow() != sheet_url {
                            let _ = st.set_property("background-image", &format!("url('{sheet_url}')"));
                            *last_url.borrow_mut() = sheet_url;
                        }
                        let _ = st.set_property("width", &format!("{dw}px"));
                        let _ = st.set_property("height", &format!("{dh}px"));
                        let _ = st.set_property(
                            "background-size",
                            &format!("{}px auto", sb.cols as f64 * dw),
                        );
                        let _ = st.set_property(
                            "background-position",
                            &format!("-{}px -{}px", col as f64 * dw, row as f64 * dh),
                        );
                    }
                }

                if let Some(lbl) = dom::by_id("seek-preview-label") {
                    let clock = format_time_clock(hover_secs);
                    if let Some(chap) = chapter_for_time(&chaps, hover_secs) {
                        lbl.set_text_content(Some(&format!("{clock}  {chap}")));
                    } else {
                        lbl.set_text_content(Some(&clock));
                    }
                }

                let _ = preview.class_list().add_1("visible");
                let box_w = preview.get_bounding_client_rect().width().max(disp_w);
                let half = box_w / 2.0;
                let clamped_x = rel_x.clamp(half, (bar_w - half).max(half));
                let _ = preview
                    .style()
                    .set_property("left", &format!("{clamped_x:.1}px"));
            }

            hover_secs
        })
    };

    let hide_preview = Rc::new(|| {
        if let Some(preview) = dom::by_id("seek-preview") {
            let _ = preview.class_list().remove_1("visible");
        }
        if let Some(hov) = dom::by_id_html("seek-hover-bar") {
            let _ = hov.style().set_property("width", "0%");
        }
    });

    // Pointer down: start scrubbing & capture pointer
    {
        let bar = seek_bar.clone();
        let drag = is_dragging.clone();
        let upd = update_preview_at.clone();
        let sh = schedule_hide.clone();
        dom::on_pointer(&seek_bar, "pointerdown", move |ev| {
            ev.prevent_default();
            drag.set(true);
            let _ = bar.set_pointer_capture(ev.pointer_id());
            let _ = bar.class_list().add_1("scrubbing");
            let _ = upd(ev.client_x() as f64);
            sh();
        });
    }

    // Pointer move: show live storyboard preview on hover OR while dragging
    {
        let upd = update_preview_at.clone();
        let sh = schedule_hide.clone();
        dom::on_pointer(&seek_bar, "pointermove", move |ev| {
            let _ = upd(ev.client_x() as f64);
            sh();
        });
    }

    // Pointer up / cancel: commit seek to target time
    for ev_name in ["pointerup", "pointercancel"] {
        let bar = seek_bar.clone();
        let drag = is_dragging.clone();
        let upd = update_preview_at.clone();
        let vid = video_el.clone();
        let hide = hide_preview.clone();
        let su = sync_ui.clone();
        dom::on_pointer(&seek_bar, ev_name, move |ev| {
            if !drag.get() {
                return;
            }
            let target = upd(ev.client_x() as f64);
            drag.set(false);
            let _ = bar.release_pointer_capture(ev.pointer_id());
            let _ = bar.class_list().remove_1("scrubbing");
            vid.set_current_time(target);
            su();

            let r = bar.get_bounding_client_rect();
            let cx = ev.client_x() as f64;
            let cy = ev.client_y() as f64;
            if cx < r.left() || cx > r.right() || cy < r.top() || cy > r.bottom() {
                hide();
            }
        });
    }

    // Pointer leave: hide preview when not actively scrubbing
    {
        let drag = is_dragging.clone();
        let hide = hide_preview.clone();
        dom::on_pointer(&seek_bar, "pointerleave", move |_| {
            if !drag.get() {
                hide();
            }
        });
    }
}

// =============================================================================
// StreamCut-style Interactive Clip Scrubber Bar & Keyboard Mark In / Mark Out
// =============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClipDragMode {
    None,
    MarkIn,
    MarkOut,
    Playhead,
}

fn read_clip_bounds(store: &AppStore, video_id: &str, dur_secs: u64) -> (u64, u64) {
    let max_d = dur_secs.max(1);
    let saved = store.borrow().clip_marks.get(video_id).copied();
    let start = saved.and_then(|(a, _)| a).unwrap_or(0).min(max_d.saturating_sub(1));
    let end = saved
        .and_then(|(_, b)| b)
        .unwrap_or(max_d)
        .clamp(start.saturating_add(1).min(max_d), max_d);
    (start, end)
}

fn paint_clip_bar_visuals(start: u64, end: u64, playhead: f64, dur: f64) {
    let d = dur.max(1.0);
    let in_pct = ((start as f64 / d) * 100.0).clamp(0.0, 100.0);
    let out_pct = ((end as f64 / d) * 100.0).clamp(in_pct, 100.0);
    let ph_pct = ((playhead / d) * 100.0).clamp(0.0, 100.0);

    if let Some(fill) = dom::by_id_html("clip-range-fill") {
        let _ = fill.style().set_property("left", &format!("{in_pct:.3}%"));
        let _ = fill
            .style()
            .set_property("width", &format!("{:.3}%", (out_pct - in_pct).max(0.2)));
    }
    if let Some(hi) = dom::by_id_html("clip-handle-in") {
        let _ = hi.style().set_property("left", &format!("{in_pct:.3}%"));
    }
    if let Some(ho) = dom::by_id_html("clip-handle-out") {
        let _ = ho.style().set_property("left", &format!("{out_pct:.3}%"));
    }
    if let Some(ph) = dom::by_id_html("clip-playhead") {
        let _ = ph.style().set_property("left", &format!("{ph_pct:.3}%"));
    }
    if let Some(li) = dom::by_id("clip-lbl-in") {
        li.set_text_content(Some(&format_time_clock(start as f64)));
    }
    if let Some(lo) = dom::by_id("clip-lbl-out") {
        lo.set_text_content(Some(&format_time_clock(end as f64)));
    }
    if let Some(ll) = dom::by_id("clip-lbl-len") {
        ll.set_text_content(Some(&format!(
            "Length: {}",
            format_time_clock(end.saturating_sub(start) as f64)
        )));
    }
    if let Some(re) = dom::by_id("clip-ruler-end") {
        re.set_text_content(Some(&format_time_clock(d)));
    }
}

fn open_clip_bar_ui(open: bool) {
    if let Some(bar) = dom::by_id("clip-bar") {
        let _ = bar.class_list().toggle_with_force("hidden", !open);
    }
    if let Some(btn) = dom::by_id("btn-toggle-clip") {
        let _ = btn.class_list().toggle_with_force("btn-active", open);
    }
}

/// Sets Mark In to the active Watch player's current playhead (keyboard shortcut `I`).
pub fn clip_mark_in_from_playhead(store: &AppStore) {
    let Some((video_id, fallback_len)) = store
        .borrow()
        .watch
        .as_ref()
        .filter(|w| !w.details.is_live && !w.details.is_upcoming)
        .map(|w| (w.details.video_id.clone(), w.details.length_seconds))
    else {
        return;
    };
    let Some(video) = dom::by_id_video("video-player") else {
        return;
    };
    let dur = effective_duration(&video, fallback_len);
    let dur_u = dur.floor().max(1.0) as u64;
    let cur = (video.current_time().max(0.0).floor() as u64).min(dur_u.saturating_sub(1));
    let (_, prev_out) = read_clip_bounds(store, &video_id, dur_u);
    let next_out = if prev_out <= cur {
        dur_u
    } else {
        prev_out
    };
    store
        .borrow_mut()
        .clip_marks
        .insert(video_id, (Some(cur), Some(next_out)));
    open_clip_bar_ui(true);
    paint_clip_bar_visuals(cur, next_out, video.current_time().max(0.0), dur);
    show_player_hud(&format!("✂ Mark In: {}", format_time_clock(cur as f64)));
}

/// Sets Mark Out to the active Watch player's current playhead (keyboard shortcut `O`).
pub fn clip_mark_out_from_playhead(store: &AppStore) {
    let Some((video_id, fallback_len)) = store
        .borrow()
        .watch
        .as_ref()
        .filter(|w| !w.details.is_live && !w.details.is_upcoming)
        .map(|w| (w.details.video_id.clone(), w.details.length_seconds))
    else {
        return;
    };
    let Some(video) = dom::by_id_video("video-player") else {
        return;
    };
    let dur = effective_duration(&video, fallback_len);
    let dur_u = dur.floor().max(1.0) as u64;
    let cur = (video.current_time().max(0.0).floor() as u64).clamp(1, dur_u);
    let (prev_in, _) = read_clip_bounds(store, &video_id, dur_u);
    let next_in = if prev_in >= cur {
        0
    } else {
        prev_in
    };
    store
        .borrow_mut()
        .clip_marks
        .insert(video_id, (Some(next_in), Some(cur)));
    open_clip_bar_ui(true);
    paint_clip_bar_visuals(next_in, cur, video.current_time().max(0.0), dur);
    show_player_hud(&format!("✂ Mark Out: {}", format_time_clock(cur as f64)));
}

fn wire_clip_scrubber(
    store: &AppStore,
    watch: &WatchSessionResponse,
    video_el: &web_sys::HtmlVideoElement,
) {
    let video_id = watch.details.video_id.clone();
    let session_id = watch.session_id.clone();
    let title = watch.details.title.clone();
    let fallback_len = watch.details.length_seconds;
    let previewing = Rc::new(Cell::new(false));
    let drag_mode = Rc::new(Cell::new(ClipDragMode::None));
    let last_scrub_ms = Rc::new(Cell::new(0.0f64));

    let refresh_clip_ui = {
        let st = store.clone();
        let vid_id = video_id.clone();
        let vid = video_el.clone();
        Rc::new(move || {
            let dur = effective_duration(&vid, fallback_len);
            let dur_u = dur.floor().max(1.0) as u64;
            let (s, e) = read_clip_bounds(&st, &vid_id, dur_u);
            paint_clip_bar_visuals(s, e, vid.current_time().max(0.0), dur);
        })
    };

    // Toggle Clip Scrubber bar
    {
        let st = store.clone();
        let vid_id = video_id.clone();
        let vid = video_el.clone();
        let ref_ui = refresh_clip_ui.clone();
        dom::on_click_id("btn-toggle-clip", move |_| {
            let currently_hidden = dom::by_id("clip-bar")
                .map(|b| b.class_list().contains("hidden"))
                .unwrap_or(true);
            if currently_hidden {
                let dur_u = effective_duration(&vid, fallback_len).floor().max(1.0) as u64;
                let (s, e) = read_clip_bounds(&st, &vid_id, dur_u);
                st.borrow_mut()
                    .clip_marks
                    .insert(vid_id.clone(), (Some(s), Some(e)));
                open_clip_bar_ui(true);
                ref_ui();
            } else {
                open_clip_bar_ui(false);
            }
        });
    }

    {
        let prev = previewing.clone();
        dom::on_click_id("btn-clip-close", move |_| {
            prev.set(false);
            open_clip_bar_ui(false);
        });
    }

    // Set In / Set Out buttons
    {
        let st = store.clone();
        dom::on_click_id("btn-clip-set-in", move |_| {
            clip_mark_in_from_playhead(&st);
        });
    }
    {
        let st = store.clone();
        dom::on_click_id("btn-clip-set-out", move |_| {
            clip_mark_out_from_playhead(&st);
        });
    }

    // Nudge helper (±1s with instant live frame seek)
    let make_nudge = |is_in: bool, delta: i64| {
        let st = store.clone();
        let vid_id = video_id.clone();
        let vid = video_el.clone();
        move |_: web_sys::MouseEvent| {
            let dur = effective_duration(&vid, fallback_len);
            let dur_u = dur.floor().max(1.0) as u64;
            let (mut s, mut e) = read_clip_bounds(&st, &vid_id, dur_u);
            let seek_target = if is_in {
                let next = (s as i64 + delta).clamp(0, (e.saturating_sub(1)) as i64) as u64;
                s = next;
                next
            } else {
                let next = (e as i64 + delta).clamp((s + 1) as i64, dur_u as i64) as u64;
                e = next;
                next
            };
            st.borrow_mut()
                .clip_marks
                .insert(vid_id.clone(), (Some(s), Some(e)));
            vid.set_current_time(seek_target as f64);
            paint_clip_bar_visuals(s, e, seek_target as f64, dur);
        }
    };
    dom::on_click_id("btn-clip-in-minus", make_nudge(true, -1));
    dom::on_click_id("btn-clip-in-plus", make_nudge(true, 1));
    dom::on_click_id("btn-clip-out-minus", make_nudge(false, -1));
    dom::on_click_id("btn-clip-out-plus", make_nudge(false, 1));

    // Preview Clip: jump to Mark In, play, and auto-pause at Mark Out
    {
        let st = store.clone();
        let vid_id = video_id.clone();
        let vid = video_el.clone();
        let prev = previewing.clone();
        dom::on_click_id("btn-clip-preview", move |_| {
            let dur_u = effective_duration(&vid, fallback_len).floor().max(1.0) as u64;
            let (s, _e) = read_clip_bounds(&st, &vid_id, dur_u);
            prev.set(true);
            vid.set_current_time(s as f64);
            let _ = vid.play();
            show_player_hud(&format!("▶ Previewing from {}", format_time_clock(s as f64)));
        });
    }

    // Open Download modal with Clip range pre-selected
    {
        let st = store.clone();
        let vid_id = video_id.clone();
        let sid = session_id;
        let ttl = title;
        let vid = video_el.clone();
        dom::on_click_id("btn-clip-download", move |_| {
            let dur_u = effective_duration(&vid, fallback_len).floor().max(1.0) as u64;
            let (s, e) = read_clip_bounds(&st, &vid_id, dur_u);
            st.borrow_mut()
                .clip_marks
                .insert(vid_id.clone(), (Some(s), Some(e)));
            crate::views::downloads::show_download_modal(
                &st,
                vid_id.clone(),
                Some(sid.clone()),
                ttl.clone(),
            );
        });
    }

    // Keep clip playhead synced during playback + auto-pause at Mark Out during Preview Clip
    {
        let st = store.clone();
        let vid_id = video_id.clone();
        let vid = video_el.clone();
        let prev = previewing.clone();
        let dm = drag_mode.clone();
        dom::on_event(video_el, "timeupdate", move |_| {
            let bar_hidden = dom::by_id("clip-bar")
                .map(|b| b.class_list().contains("hidden"))
                .unwrap_or(true);
            if bar_hidden && !prev.get() {
                return;
            }
            let dur = effective_duration(&vid, fallback_len);
            let dur_u = dur.floor().max(1.0) as u64;
            let (s, e) = read_clip_bounds(&st, &vid_id, dur_u);
            let cur = vid.current_time().max(0.0);
            if prev.get() && cur >= e as f64 {
                prev.set(false);
                let _ = vid.pause();
                vid.set_current_time(e as f64);
                show_player_hud(&format!("⏸ Clip end ({})", format_time_clock(e as f64)));
            }
            if dm.get() == ClipDragMode::None && !bar_hidden {
                paint_clip_bar_visuals(s, e, cur, dur);
            }
        });
    }

    // StreamCut-style interactive dragging on #clip-track (In handle, Out handle, or Playhead)
    let Some(track) = dom::by_id("clip-track") else {
        return;
    };

    let apply_drag = {
        let st = store.clone();
        let vid_id = video_id.clone();
        let vid = video_el.clone();
        let trk = track.clone();
        let dm = drag_mode.clone();
        let last_ms = last_scrub_ms.clone();
        Rc::new(move |client_x: f64, force_seek: bool| {
            let rect = trk.get_bounding_client_rect();
            let w = rect.width().max(1.0);
            let frac = ((client_x - rect.left()) / w).clamp(0.0, 1.0);
            let dur = effective_duration(&vid, fallback_len);
            let dur_u = dur.floor().max(1.0) as u64;
            let t = frac * dur;
            let t_u = t.round() as u64;

            let (mut s, mut e) = read_clip_bounds(&st, &vid_id, dur_u);
            let target_seek = match dm.get() {
                ClipDragMode::MarkIn => {
                    s = t_u.min(e.saturating_sub(1));
                    st.borrow_mut()
                        .clip_marks
                        .insert(vid_id.clone(), (Some(s), Some(e)));
                    s as f64
                }
                ClipDragMode::MarkOut => {
                    e = t_u.clamp(s.saturating_add(1).min(dur_u), dur_u);
                    st.borrow_mut()
                        .clip_marks
                        .insert(vid_id.clone(), (Some(s), Some(e)));
                    e as f64
                }
                ClipDragMode::Playhead => t,
                ClipDragMode::None => return,
            };

            paint_clip_bar_visuals(s, e, target_seek, dur);

            // Throttle live video scrubbing to ~8 Hz (125ms) during drag, exact seek on release.
            let now = js_sys::Date::now();
            if force_seek || (now - last_ms.get()) >= 125.0 {
                last_ms.set(now);
                vid.set_current_time(target_seek);
            }
        })
    };

    {
        let st = store.clone();
        let vid_id = video_id.clone();
        let vid = video_el.clone();
        let trk = track.clone();
        let dm = drag_mode.clone();
        let prev = previewing.clone();
        let apply = apply_drag.clone();
        dom::on_pointer(&track, "pointerdown", move |ev| {
            ev.prevent_default();
            prev.set(false);
            let _ = trk.set_pointer_capture(ev.pointer_id());

            let rect = trk.get_bounding_client_rect();
            let w = rect.width().max(1.0);
            let dur = effective_duration(&vid, fallback_len);
            let dur_u = dur.floor().max(1.0) as u64;
            let (s, e) = read_clip_bounds(&st, &vid_id, dur_u);
            let x_in = rect.left() + (s as f64 / dur.max(1.0)) * w;
            let x_out = rect.left() + (e as f64 / dur.max(1.0)) * w;
            let cx = ev.client_x() as f64;

            let dist_in = (cx - x_in).abs();
            let dist_out = (cx - x_out).abs();
            let mode = if dist_in <= 14.0 && dist_in <= dist_out {
                ClipDragMode::MarkIn
            } else if dist_out <= 14.0 {
                ClipDragMode::MarkOut
            } else {
                ClipDragMode::Playhead
            };
            dm.set(mode);
            apply(cx, true);
        });
    }

    {
        let dm = drag_mode.clone();
        let apply = apply_drag.clone();
        dom::on_pointer(&track, "pointermove", move |ev| {
            if dm.get() != ClipDragMode::None {
                apply(ev.client_x() as f64, false);
            }
        });
    }

    for ev_name in ["pointerup", "pointercancel"] {
        let trk = track.clone();
        let dm = drag_mode.clone();
        let apply = apply_drag.clone();
        dom::on_pointer(&track, ev_name, move |ev| {
            if dm.get() == ClipDragMode::None {
                return;
            }
            apply(ev.client_x() as f64, true);
            dm.set(ClipDragMode::None);
            let _ = trk.release_pointer_capture(ev.pointer_id());
        });
    }
}

// =============================================================================
// FreeTube-style Video Overlay Settings Menu (Captions, Speed, Resolution, Loop)
// =============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsMenuPage {
    Closed,
    Root,
    Captions,
    AudioTrack,
    Speed,
    Resolution,
    Rotation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CaptionSelectionKey {
    language_code: String,
    is_auto_generated: bool,
    name: String,
}

#[derive(Clone, Debug, Default)]
struct WatchOverrides {
    video_id: String,
    quality: Option<String>,
    audio_track_id: Option<String>,
    speed: Option<f64>,
    /// `None` = use user default; `Some(None)` = explicitly Off; `Some(Some(key))` = specific track.
    caption: Option<Option<CaptionSelectionKey>>,
    loop_enabled: Option<bool>,
    audio_only: Option<bool>,
    theater_mode: Option<bool>,
    volume: Option<f64>,
    muted: Option<bool>,
    rotation_deg: Option<i32>,
}

thread_local! {
    static SETTINGS_MENU_PAGE: Cell<SettingsMenuPage> = const { Cell::new(SettingsMenuPage::Closed) };
    static ACTIVE_VIDEO_ID: RefCell<String> = const { RefCell::new(String::new()) };
    static WATCH_OVERRIDES: RefCell<WatchOverrides> = RefCell::new(WatchOverrides::default());
}

pub fn clear_watch_overrides() {
    WATCH_OVERRIDES.with(|ov| *ov.borrow_mut() = WatchOverrides::default());
}

fn with_active_overrides_mut(f: impl FnOnce(&mut WatchOverrides)) {
    let vid = ACTIVE_VIDEO_ID.with(|id| id.borrow().clone());
    if vid.is_empty() {
        return;
    }
    WATCH_OVERRIDES.with(|ov| {
        let mut guard = ov.borrow_mut();
        if guard.video_id != vid {
            *guard = WatchOverrides {
                video_id: vid,
                ..Default::default()
            };
        }
        f(&mut guard);
    });
}

fn read_override<T>(video_id: &str, f: impl FnOnce(&WatchOverrides) -> Option<T>) -> Option<T> {
    WATCH_OVERRIDES.with(|ov| {
        let guard = ov.borrow();
        if guard.video_id == video_id {
            f(&guard)
        } else {
            None
        }
    })
}

fn saved_manual_audio(video_id: &str) -> Option<String> {
    read_override(video_id, |ov| ov.audio_track_id.clone())
}

fn saved_manual_speed(video_id: &str) -> Option<f64> {
    read_override(video_id, |ov| ov.speed)
}

fn saved_manual_caption(video_id: &str) -> Option<Option<CaptionSelectionKey>> {
    read_override(video_id, |ov| ov.caption.clone())
}

fn saved_manual_loop(video_id: &str) -> Option<bool> {
    read_override(video_id, |ov| ov.loop_enabled)
}

fn saved_manual_audio_only(video_id: &str) -> Option<bool> {
    read_override(video_id, |ov| ov.audio_only)
}

fn saved_manual_theater_mode(video_id: &str) -> Option<bool> {
    read_override(video_id, |ov| ov.theater_mode)
}

fn saved_manual_volume(video_id: &str) -> Option<f64> {
    read_override(video_id, |ov| ov.volume)
}

fn saved_manual_muted(video_id: &str) -> Option<bool> {
    read_override(video_id, |ov| ov.muted)
}

fn saved_manual_rotation(video_id: &str) -> Option<i32> {
    read_override(video_id, |ov| ov.rotation_deg)
}

fn remember_manual_audio(track_id: &str) {
    if track_id.is_empty() {
        return;
    }
    with_active_overrides_mut(|ov| ov.audio_track_id = Some(track_id.to_string()));
}

fn remember_manual_speed(rate: f64) {
    if rate.is_finite() && rate > 0.0 {
        with_active_overrides_mut(|ov| ov.speed = Some(rate));
    }
}

fn remember_manual_caption(selection: Option<CaptionSelectionKey>) {
    with_active_overrides_mut(|ov| ov.caption = Some(selection));
}

fn remember_manual_loop(enabled: bool) {
    with_active_overrides_mut(|ov| ov.loop_enabled = Some(enabled));
}

fn remember_manual_audio_only(enabled: bool) {
    with_active_overrides_mut(|ov| ov.audio_only = Some(enabled));
}

fn remember_manual_theater_mode(enabled: bool) {
    with_active_overrides_mut(|ov| ov.theater_mode = Some(enabled));
}

fn remember_manual_volume(volume: f64, muted: bool) {
    with_active_overrides_mut(|ov| {
        if volume.is_finite() {
            ov.volume = Some(volume.clamp(0.0, 1.0));
        }
        ov.muted = Some(muted);
    });
}

fn normalize_rotation_deg(deg: i32) -> i32 {
    let snapped = ((deg as f64 / 90.0).round() as i32) * 90;
    snapped.rem_euclid(360)
}

fn remember_manual_rotation(deg: i32) {
    let norm = normalize_rotation_deg(deg);
    with_active_overrides_mut(|ov| ov.rotation_deg = Some(norm));
}

fn current_rotation_deg() -> i32 {
    let vid = ACTIVE_VIDEO_ID.with(|id| id.borrow().clone());
    saved_manual_rotation(&vid).unwrap_or(0)
}

fn sync_rotation_buttons(deg: i32) {
    let active = normalize_rotation_deg(deg) != 0;
    for id in ["ctrl-rotate-left", "ctrl-rotate-right"] {
        if let Some(btn) = dom::by_id(id) {
            let _ = btn.class_list().toggle_with_force("ctrl-active", active);
        }
    }
    for id in ["btn-rotate-left", "btn-rotate-right"] {
        if let Some(btn) = dom::by_id(id) {
            let _ = btn.class_list().toggle_with_force("btn-active", active);
        }
    }
}

fn reapply_saved_video_rotation(video_id: &str) {
    let deg = saved_manual_rotation(video_id).unwrap_or(0);
    if let (Some(v), Some(stage)) = (dom::by_id_video("video-player"), dom::by_id("player-stage")) {
        let applied = tauri_ipc::bridge_set_video_rotation(&v, &stage, deg);
        sync_rotation_buttons(applied);
    }
}

pub fn apply_video_rotation(deg: i32, show_hud: bool) {
    let norm = normalize_rotation_deg(deg);
    remember_manual_rotation(norm);
    if let (Some(v), Some(stage)) = (dom::by_id_video("video-player"), dom::by_id("player-stage")) {
        let applied = tauri_ipc::bridge_set_video_rotation(&v, &stage, norm);
        sync_rotation_buttons(applied);
        if show_hud {
            let msg = match applied {
                0 => "↺ Rotation: 0°".to_string(),
                90 => "↷ Rotated 90° Right".to_string(),
                180 => "↻ Rotated 180°".to_string(),
                270 => "↶ Rotated 90° Left".to_string(),
                other => format!("↻ Rotation: {other}°"),
            };
            show_player_hud(&msg);
        }
    }
    sync_player_settings_ui();
}

pub fn rotate_video_by(delta_deg: i32, show_hud: bool) {
    let next = normalize_rotation_deg(current_rotation_deg() + delta_deg);
    apply_video_rotation(next, show_hud);
}

fn read_caption_key_for_value(val: &str) -> Option<CaptionSelectionKey> {
    if val.is_empty() {
        return None;
    }
    let sel = dom::by_id_select("sel-captions")?;
    for opt in dom::query_all(&sel, "option") {
        if opt.get_attribute("value").as_deref() == Some(val) {
            let language_code = opt.get_attribute("data-lang").unwrap_or_default();
            let is_auto_generated = opt.get_attribute("data-auto").as_deref() == Some("1");
            let name = opt
                .get_attribute("data-name")
                .or_else(|| opt.text_content())
                .unwrap_or_default();
            if !language_code.is_empty() || !name.is_empty() {
                return Some(CaptionSelectionKey {
                    language_code,
                    is_auto_generated,
                    name,
                });
            }
        }
    }
    None
}

fn resolve_initial_caption_index(
    watch: &WatchSessionResponse,
    enable_by_default: bool,
) -> Option<usize> {
    if let Some(saved) = saved_manual_caption(&watch.details.video_id) {
        let key = saved?;
        return watch
            .captions
            .iter()
            .position(|c| {
                c.language_code.eq_ignore_ascii_case(&key.language_code)
                    && c.is_auto_generated == key.is_auto_generated
                    && c.name == key.name
            })
            .or_else(|| {
                watch.captions.iter().position(|c| {
                    c.language_code.eq_ignore_ascii_case(&key.language_code)
                        && c.is_auto_generated == key.is_auto_generated
                })
            })
            .or_else(|| {
                watch
                    .captions
                    .iter()
                    .position(|c| c.language_code.eq_ignore_ascii_case(&key.language_code))
            });
    }
    if enable_by_default && !watch.captions.is_empty() {
        Some(0)
    } else {
        None
    }
}

fn snapshot_watch_overrides_before_reload(store: &AppStore) {
    let (audio_only, theater_mode) = {
        let st = store.borrow();
        (st.audio_only, st.theater_mode)
    };
    remember_manual_audio_only(audio_only);
    remember_manual_theater_mode(theater_mode);

    if let Some(v) = dom::by_id_video("video-player") {
        remember_manual_speed(v.playback_rate());
        remember_manual_loop(v.loop_());
        remember_manual_volume(v.volume(), v.muted());
    }
    if let Some(sel) = dom::by_id_select("sel-captions") {
        remember_manual_caption(read_caption_key_for_value(&sel.value()));
    }
    if let Some(sel) = dom::by_id_select("sel-audio-track") {
        let val = sel.value();
        if !val.is_empty() {
            remember_manual_audio(&val);
        }
    }
    if !audio_only {
        if let Some(sel) = dom::by_id_select("sel-format") {
            let val = sel.value();
            if !val.is_empty() {
                remember_manual_quality(&val);
            }
        }
    }
}

pub fn apply_speed_selection(rate: f64, show_hud: bool) {
    let clamped = rate.clamp(0.25, 2.0);
    remember_manual_speed(clamped);
    if let Some(v) = dom::by_id_video("video-player") {
        v.set_default_playback_rate(clamped);
        v.set_playback_rate(clamped);
    }
    if let Some(sel) = dom::by_id_select("sel-speed") {
        sel.set_value(&format!("{clamped}"));
    }
    if show_hud {
        show_player_hud(&format!("Speed: {}", format_playback_rate(clamped)));
    }
    sync_player_settings_ui();
}

pub fn apply_caption_selection(proxy_url: &str, show_hud: bool) {
    if let Some(sel) = dom::by_id_select("sel-captions") {
        if sel.value() != proxy_url {
            sel.set_value(proxy_url);
        }
    }
    remember_manual_caption(read_caption_key_for_value(proxy_url));
    if let Some(v) = dom::by_id_video("video-player") {
        tauri_ipc::bridge_set_caption_track(&v, proxy_url);
    }
    if show_hud {
        let lbl = current_caption_label();
        show_player_hud(&format!("Captions: {lbl}"));
    }
    sync_player_settings_ui();
}

fn selected_audio_track_info(watch: &WatchSessionResponse) -> (String, String, String) {
    let saved = saved_manual_audio(&watch.details.video_id);
    let chosen = saved
        .as_deref()
        .and_then(|id| {
            watch
                .audio_tracks
                .iter()
                .find(|t| t.id == id)
                .or_else(|| {
                    let lang_prefix = id.split('.').next().unwrap_or(id);
                    watch
                        .audio_tracks
                        .iter()
                        .find(|t| t.language_code.eq_ignore_ascii_case(lang_prefix))
                })
        })
        .or_else(|| watch.audio_tracks.first());
    match chosen {
        Some(t) => (t.id.clone(), t.language_code.clone(), t.role.clone()),
        None => (String::new(), String::new(), String::new()),
    }
}

fn apply_selected_caption(video_el: &web_sys::HtmlVideoElement) {
    if let Some(sel) = dom::by_id_select("sel-captions") {
        tauri_ipc::bridge_set_caption_track(video_el, &sel.value());
    } else {
        tauri_ipc::bridge_set_caption_track(video_el, "");
    }
}

fn apply_audio_track_selection(track_id: &str, show_hud: bool) {
    if track_id.is_empty() {
        return;
    }
    remember_manual_audio(track_id);
    let Some(sel) = dom::by_id_select("sel-audio-track") else {
        return;
    };
    let mut lang = String::new();
    let mut role = String::new();
    let mut label = String::new();
    for opt in dom::query_all(&sel, "option") {
        if opt.get_attribute("value").as_deref() == Some(track_id) {
            lang = opt.get_attribute("data-lang").unwrap_or_default();
            role = opt.get_attribute("data-role").unwrap_or_default();
            label = opt.text_content().unwrap_or_default();
            break;
        }
    }
    if !lang.is_empty() {
        tauri_ipc::bridge_select_dash_audio_track(&lang, &role);
    }
    if show_hud && !label.is_empty() {
        show_player_hud(&format!("Audio: {label}"));
    }
    sync_player_settings_ui();
}

fn current_audio_track_label() -> Option<String> {
    let (cur_val, opts) = read_select_options("sel-audio-track");
    if opts.len() <= 1 {
        return None;
    }
    opts.into_iter()
        .find(|(v, _)| v == &cur_val)
        .map(|(_, t)| t)
        .filter(|t| !t.is_empty())
}

fn saved_manual_quality(video_id: &str) -> Option<String> {
    read_override(video_id, |ov| ov.quality.clone())
}

fn remember_manual_quality(val: &str) {
    if val.is_empty() {
        return;
    }
    let token = if val == "auto" || val.starts_with("h:") {
        val.to_string()
    } else {
        let (_, opts) = read_select_options("sel-format");
        let lbl = opts
            .into_iter()
            .find(|(v, _)| v == val)
            .map(|(_, t)| t)
            .unwrap_or_default();
        if lbl.is_empty() {
            return;
        }
        format!("lbl:{lbl}")
    };
    with_active_overrides_mut(|ov| ov.quality = Some(token));
}

const ICON_CAPTIONS: &str = r#"<svg class="ps-icon" viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true"><path d="M19 4H5a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V6a2 2 0 0 0-2-2zm-8 7H9.5v-.5h-2v3h2V13H11v1a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1v-4a1 1 0 0 1 1-1h3a1 1 0 0 1 1 1v1zm7 0h-1.5v-.5h-2v3h2V13H18v1a1 1 0 0 1-1 1h-3a1 1 0 0 1-1-1v-4a1 1 0 0 1 1-1h3a1 1 0 0 1 1 1v1z"/></svg>"#;
const ICON_AUDIO_TRACK: &str = r#"<svg class="ps-icon" viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true"><path d="M3 9v6h4l5 5V4L7 9H3zm13.5 3A4.5 4.5 0 0 0 14 7.97v8.05c1.48-.73 2.5-2.25 2.5-4.02zM14 3.23v2.06c2.89.86 5 3.54 5 6.71s-2.11 5.85-5 6.71v2.06c4.01-.91 7-4.49 7-8.77s-2.99-7.86-7-8.77z"/></svg>"#;
const ICON_SPEED: &str = r#"<svg class="ps-icon" viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true"><path d="M13.05 9.79 10 7.5v9l3.05-2.29L16 12l-2.95-2.21zM11 4.07V2.05c-2.01.2-3.84 1-5.32 2.21L7.1 5.69A7.94 7.94 0 0 1 11 4.07zM5.69 7.1 4.26 5.68A9.95 9.95 0 0 0 2.05 11h2.02c.18-1.46.76-2.79 1.62-3.9zM4.07 13H2.05c.2 2.01 1 3.84 2.21 5.32l1.43-1.43A7.94 7.94 0 0 1 4.07 13zm1.61 6.74A9.98 9.98 0 0 0 11 21.95v-2.02a7.94 7.94 0 0 1-3.9-1.62l-1.42 1.43zM22 12c0 5.16-3.92 9.42-8.95 9.95v-2.02C16.97 19.41 20 16.07 20 12s-3.03-7.41-6.95-7.93V2.05C18.08 2.58 22 6.84 22 12z"/></svg>"#;
const ICON_RESOLUTION: &str = r#"<svg class="ps-icon" viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true"><path d="M3 17v2h6v-2H3zM3 5v2h10V5H3zm10 16v-2h8v-2h-8v-2h-2v6h2zM7 9v2H3v2h4v2h2V9H7zm14 4v-2H11v2h10zm-6-4h2V7h4V5h-4V3h-2v6z"/></svg>"#;
const ICON_ROTATE: &str = r#"<svg class="ps-icon" viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true"><path d="M15.55 5.55 11 1v3.07C7.06 4.56 4 7.92 4 12s3.05 7.44 7 7.93v-2.02c-2.84-.48-5-2.94-5-5.91s2.16-5.43 5-5.91V10l4.55-4.45zM19.93 11c-.17-1.39-.72-2.73-1.62-3.89l-1.42 1.42c.54.75.88 1.6 1.02 2.47h2.02zM13 17.9v2.02c1.39-.17 2.74-.71 3.9-1.61l-1.44-1.44c-.75.54-1.59.89-2.46 1.03zm3.89-2.42 1.42 1.41c.9-1.16 1.45-2.5 1.62-3.89h-2.02c-.14.87-.48 1.72-1.02 2.48z"/></svg>"#;
const ICON_LOOP: &str = r#"<svg class="ps-icon" viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true"><path d="M7 7h10v3l4-4-4-4v3H5v6h2V7zm10 10H7v-3l-4 4 4 4v-3h12v-6h-2v4z"/></svg>"#;
const ICON_CHEVRON_RIGHT: &str = r#"<svg class="ps-chevron" viewBox="0 0 24 24" width="16" height="16" fill="currentColor" aria-hidden="true"><path d="M9.29 6.71a1 1 0 0 0 0 1.41L13.17 12l-3.88 3.88a1 1 0 1 0 1.41 1.41l4.59-4.59a1 1 0 0 0 0-1.41L10.7 6.7a1 1 0 0 0-1.41.01z"/></svg>"#;
const ICON_CHEVRON_LEFT: &str = r#"<svg class="ps-back-icon" viewBox="0 0 24 24" width="16" height="16" fill="currentColor" aria-hidden="true"><path d="M14.71 6.71a1 1 0 0 0-1.41 0L8.71 11.3a1 1 0 0 0 0 1.41l4.59 4.59a1 1 0 1 0 1.41-1.41L10.83 12l3.88-3.88a1 1 0 0 0 0-1.41z"/></svg>"#;
const ICON_CHECK: &str = r#"<svg class="ps-check-icon" viewBox="0 0 24 24" width="16" height="16" fill="currentColor" aria-hidden="true"><path d="M9 16.17 4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z"/></svg>"#;

const SPEED_RATES: [f64; 8] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];

pub fn is_player_settings_open() -> bool {
    SETTINGS_MENU_PAGE.with(|p| p.get() != SettingsMenuPage::Closed)
}

pub fn close_player_settings_menu() {
    SETTINGS_MENU_PAGE.with(|p| p.set(SettingsMenuPage::Closed));
    if let Some(menu) = dom::by_id("player-settings-menu") {
        let _ = menu.class_list().add_1("hidden");
    }
    if let Some(btn) = dom::by_id("ctrl-settings") {
        let _ = btn.class_list().remove_1("menu-open");
        let _ = btn.set_attribute("aria-expanded", "false");
    }
    if let Some(stage) = dom::by_id("player-stage") {
        let _ = stage.class_list().remove_1("settings-open");
    }
}

fn open_player_settings_menu(page: SettingsMenuPage) {
    SETTINGS_MENU_PAGE.with(|p| p.set(page));
    if let Some(menu) = dom::by_id("player-settings-menu") {
        let _ = menu.class_list().remove_1("hidden");
    }
    if let Some(btn) = dom::by_id("ctrl-settings") {
        let _ = btn.class_list().add_1("menu-open");
        let _ = btn.set_attribute("aria-expanded", "true");
    }
    if let Some(stage) = dom::by_id("player-stage") {
        let _ = stage.class_list().add_1("settings-open");
        let _ = stage.class_list().add_1("controls-visible");
    }
    render_player_settings_menu(page);
}

fn quality_badge_for_height(h: u32) -> Option<&'static str> {
    if h >= 4320 {
        Some("8K")
    } else if h >= 2160 {
        Some("4K")
    } else if h >= 720 {
        Some("HD")
    } else {
        None
    }
}

fn parse_resolution_height(value: &str, label: &str) -> Option<u32> {
    if let Some(rest) = value.strip_prefix("h:") {
        return rest.parse::<u32>().ok().filter(|&h| h > 0);
    }
    if value == "auto" {
        let active = tauri_ipc::bridge_get_active_dash_height();
        return if active > 0 { Some(active) } else { None };
    }
    // Legacy/muxed label like "720p (video/mp4)" or "1080p60"
    let trimmed = label.trim();
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() && trimmed[digits.len()..].starts_with('p') {
        return digits.parse::<u32>().ok().filter(|&h| h > 0);
    }
    None
}

fn format_playback_rate(rate: f64) -> String {
    let rounded = (rate * 100.0).round() / 100.0;
    format!("{rounded}x")
}

fn read_select_options(select_id: &str) -> (String, Vec<(String, String)>) {
    let Some(sel) = dom::by_id_select(select_id) else {
        return (String::new(), Vec::new());
    };
    let current = sel.value();
    let opts = dom::query_all(&sel, "option")
        .into_iter()
        .map(|opt| {
            let val = opt.get_attribute("value").unwrap_or_default();
            let text = opt.text_content().unwrap_or_default();
            (val, text)
        })
        .collect();
    (current, opts)
}

fn apply_format_selection(val: &str, show_hud: bool) {
    remember_manual_quality(val);
    if val == "auto" || val.starts_with("h:") {
        tauri_ipc::bridge_select_dash_quality(val);
        if show_hud {
            let label = if let Some(h) = val.strip_prefix("h:") {
                format!("Resolution: {h}p")
            } else {
                "Resolution: Auto".to_string()
            };
            show_player_hud(&label);
        }
    } else if !val.is_empty() {
        if let Some(v) = dom::by_id_video("video-player") {
            let cur = v.current_time();
            let playing = !v.paused();
            v.set_src(val);
            v.set_current_time(cur);
            if playing {
                let _ = v.play();
            }
        }
    }
    sync_player_settings_ui();
}

fn current_resolution_display() -> (String, Option<&'static str>) {
    let (cur_val, opts) = read_select_options("sel-format");
    let cur_label = opts
        .iter()
        .find(|(v, _)| *v == cur_val)
        .map(|(_, t)| t.as_str())
        .unwrap_or("Auto");

    if cur_val == "auto" {
        let active_h = tauri_ipc::bridge_get_active_dash_height();
        if active_h > 0 {
            return (
                format!("Auto ({active_h}p)"),
                quality_badge_for_height(active_h),
            );
        }
        return ("Auto".to_string(), None);
    }

    let height = parse_resolution_height(&cur_val, cur_label);
    let badge = height.and_then(quality_badge_for_height);
    let short = cur_label
        .split(" (")
        .next()
        .unwrap_or(cur_label)
        .trim()
        .to_string();
    let display = if short.is_empty() {
        "Auto".to_string()
    } else {
        short
    };
    (display, badge)
}

fn current_caption_label() -> String {
    let (cur_val, opts) = read_select_options("sel-captions");
    if cur_val.is_empty() {
        return "Off".to_string();
    }
    opts.into_iter()
        .find(|(v, _)| v == &cur_val)
        .map(|(_, t)| t)
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "On".to_string())
}

pub fn sync_player_settings_ui() {
    let (_, badge) = current_resolution_display();
    if let Some(badge_el) = dom::by_id("ctrl-settings-badge") {
        if let Some(txt) = badge {
            badge_el.set_text_content(Some(txt));
            let _ = badge_el.class_list().remove_1("hidden");
        } else {
            badge_el.set_text_content(Some(""));
            let _ = badge_el.class_list().add_1("hidden");
        }
    }

    let page = SETTINGS_MENU_PAGE.with(|p| p.get());
    if page != SettingsMenuPage::Closed {
        render_player_settings_menu(page);
    }
}

fn render_quality_badge_html(badge: Option<&'static str>) -> String {
    match badge {
        Some(b) => format!(r#"<sup class="ps-quality-tag">{b}</sup>"#),
        None => String::new(),
    }
}

fn render_player_settings_menu(page: SettingsMenuPage) {
    let Some(menu) = dom::by_id("player-settings-menu") else {
        return;
    };

    match page {
        SettingsMenuPage::Closed => {
            let _ = menu.class_list().add_1("hidden");
        }
        SettingsMenuPage::Root => {
            let cap_lbl = current_caption_label();
            let rate = dom::by_id_video("video-player")
                .map(|v| v.playback_rate())
                .unwrap_or(1.0);
            let speed_lbl = format_playback_rate(rate);
            let (res_lbl, res_badge) = current_resolution_display();
            let res_badge_html = render_quality_badge_html(res_badge);
            let is_loop = dom::by_id_video("video-player")
                .map(|v| v.loop_())
                .unwrap_or(false);
            let loop_lbl = if is_loop { "On" } else { "Off" };
            let loop_cls = if is_loop {
                "ps-value ps-value-on"
            } else {
                "ps-value"
            };
            let rot_deg = current_rotation_deg();
            let rot_lbl = format!("{rot_deg}°");

            let audio_track_row = if let Some(aud_lbl) = current_audio_track_label() {
                format!(
                    r#"  <button type="button" class="ps-row" data-ps-nav="audio" role="menuitem">
    <span class="ps-row-left">{ICON_AUDIO_TRACK}<span class="ps-label">Audio track</span></span>
    <span class="ps-row-right"><span class="ps-value">{aud}</span>{ICON_CHEVRON_RIGHT}</span>
  </button>
"#,
                    aud = escape_html(&aud_lbl),
                )
            } else {
                String::new()
            };

            menu.set_inner_html(&format!(
                r#"<div class="ps-list">
  <button type="button" class="ps-row" data-ps-nav="captions" role="menuitem">
    <span class="ps-row-left">{ICON_CAPTIONS}<span class="ps-label">Captions (c)</span></span>
    <span class="ps-row-right"><span class="ps-value">{cap}</span>{ICON_CHEVRON_RIGHT}</span>
  </button>
{audio_track_row}  <button type="button" class="ps-row" data-ps-nav="speed" role="menuitem">
    <span class="ps-row-left">{ICON_SPEED}<span class="ps-label">Playback speed</span></span>
    <span class="ps-row-right"><span class="ps-value">{speed}</span>{ICON_CHEVRON_RIGHT}</span>
  </button>
  <button type="button" class="ps-row" data-ps-nav="resolution" role="menuitem">
    <span class="ps-row-left">{ICON_RESOLUTION}<span class="ps-label">Resolution</span></span>
    <span class="ps-row-right"><span class="ps-value">{res}{res_badge_html}</span>{ICON_CHEVRON_RIGHT}</span>
  </button>
  <button type="button" class="ps-row" data-ps-nav="rotation" role="menuitem">
    <span class="ps-row-left">{ICON_ROTATE}<span class="ps-label">Rotation (r)</span></span>
    <span class="ps-row-right"><span class="ps-value">{rot}</span>{ICON_CHEVRON_RIGHT}</span>
  </button>
  <button type="button" class="ps-row" data-ps-action="toggle-loop" role="menuitemcheckbox" aria-checked="{is_loop}">
    <span class="ps-row-left">{ICON_LOOP}<span class="ps-label">Loop</span></span>
    <span class="ps-row-right"><span class="{loop_cls}">{loop_lbl}</span></span>
  </button>
</div>"#,
                cap = escape_html(&cap_lbl),
                speed = escape_html(&speed_lbl),
                res = escape_html(&res_lbl),
                rot = escape_html(&rot_lbl),
            ));

            for btn in dom::query_all(&menu, "[data-ps-nav]") {
                let target_page = match btn.get_attribute("data-ps-nav").as_deref() {
                    Some("captions") => SettingsMenuPage::Captions,
                    Some("audio") => SettingsMenuPage::AudioTrack,
                    Some("speed") => SettingsMenuPage::Speed,
                    Some("resolution") => SettingsMenuPage::Resolution,
                    Some("rotation") => SettingsMenuPage::Rotation,
                    _ => SettingsMenuPage::Root,
                };
                dom::on_click(&btn, move |ev| {
                    ev.stop_propagation();
                    open_player_settings_menu(target_page);
                });
            }

            for btn in dom::query_all(&menu, "[data-ps-action='toggle-loop']") {
                dom::on_click(&btn, move |ev| {
                    ev.stop_propagation();
                    if let Some(v) = dom::by_id_video("video-player") {
                        let next = !v.loop_();
                        v.set_loop(next);
                        remember_manual_loop(next);
                        show_player_hud(if next { "🔁 Loop: On" } else { "🔁 Loop: Off" });
                        render_player_settings_menu(SettingsMenuPage::Root);
                    }
                });
            }
        }
        SettingsMenuPage::Captions => {
            let (cur_val, opts) = read_select_options("sel-captions");
            let mut items_html = String::new();
            for (val, text) in &opts {
                let active = *val == cur_val;
                let check = if active {
                    ICON_CHECK
                } else {
                    r#"<span class="ps-check-spacer"></span>"#
                };
                let cls = if active {
                    "ps-option active"
                } else {
                    "ps-option"
                };
                items_html.push_str(&format!(
                    r#"<button type="button" class="{cls}" data-ps-caption="{val}" role="menuitemradio" aria-checked="{active}">{check}<span class="ps-option-label">{lbl}</span></button>"#,
                    val = escape_html(val),
                    lbl = escape_html(text),
                ));
            }
            if opts.len() <= 1 {
                items_html.push_str(
                    r#"<div class="ps-empty-note">No captions available for this video</div>"#,
                );
            }

            menu.set_inner_html(&format!(
                r#"<button type="button" class="ps-header" data-ps-back="root">{ICON_CHEVRON_LEFT}<span>Captions</span></button>
<div class="ps-options-scroll">{items_html}</div>"#
            ));

            bind_settings_back_button(&menu);
            for btn in dom::query_all(&menu, "[data-ps-caption]") {
                let btn_c = btn.clone();
                dom::on_click(&btn, move |ev| {
                    ev.stop_propagation();
                    let code = btn_c.get_attribute("data-ps-caption").unwrap_or_default();
                    apply_caption_selection(&code, true);
                    open_player_settings_menu(SettingsMenuPage::Root);
                });
            }
        }
        SettingsMenuPage::AudioTrack => {
            let (cur_val, opts) = read_select_options("sel-audio-track");
            let mut items_html = String::new();
            for (val, text) in &opts {
                let active = *val == cur_val;
                let check = if active {
                    ICON_CHECK
                } else {
                    r#"<span class="ps-check-spacer"></span>"#
                };
                let cls = if active {
                    "ps-option active"
                } else {
                    "ps-option"
                };
                items_html.push_str(&format!(
                    r#"<button type="button" class="{cls}" data-ps-audio="{val}" role="menuitemradio" aria-checked="{active}">{check}<span class="ps-option-label">{lbl}</span></button>"#,
                    val = escape_html(val),
                    lbl = escape_html(text),
                ));
            }
            if opts.is_empty() {
                items_html.push_str(r#"<div class="ps-empty-note">Default audio track only</div>"#);
            }

            menu.set_inner_html(&format!(
                r#"<button type="button" class="ps-header" data-ps-back="root">{ICON_CHEVRON_LEFT}<span>Audio track</span></button>
<div class="ps-options-scroll">{items_html}</div>"#
            ));

            bind_settings_back_button(&menu);
            for btn in dom::query_all(&menu, "[data-ps-audio]") {
                let btn_c = btn.clone();
                dom::on_click(&btn, move |ev| {
                    ev.stop_propagation();
                    let track_id = btn_c.get_attribute("data-ps-audio").unwrap_or_default();
                    if let Some(sel) = dom::by_id_select("sel-audio-track") {
                        sel.set_value(&track_id);
                    }
                    apply_audio_track_selection(&track_id, true);
                    open_player_settings_menu(SettingsMenuPage::Root);
                });
            }
        }
        SettingsMenuPage::Speed => {
            let cur_rate = dom::by_id_video("video-player")
                .map(|v| v.playback_rate())
                .unwrap_or(1.0);
            let mut items_html = String::new();
            for r in SPEED_RATES {
                let active = (cur_rate - r).abs() < 0.01;
                let check = if active {
                    ICON_CHECK
                } else {
                    r#"<span class="ps-check-spacer"></span>"#
                };
                let cls = if active {
                    "ps-option active"
                } else {
                    "ps-option"
                };
                let lbl = format_playback_rate(r);
                items_html.push_str(&format!(
                    r#"<button type="button" class="{cls}" data-ps-speed="{r}" role="menuitemradio" aria-checked="{active}">{check}<span class="ps-option-label">{lbl}</span></button>"#
                ));
            }

            menu.set_inner_html(&format!(
                r#"<button type="button" class="ps-header" data-ps-back="root">{ICON_CHEVRON_LEFT}<span>Playback speed</span></button>
<div class="ps-options-scroll">{items_html}</div>"#
            ));

            bind_settings_back_button(&menu);
            for btn in dom::query_all(&menu, "[data-ps-speed]") {
                let btn_c = btn.clone();
                dom::on_click(&btn, move |ev| {
                    ev.stop_propagation();
                    if let Some(rate) = btn_c
                        .get_attribute("data-ps-speed")
                        .and_then(|s| s.parse::<f64>().ok())
                    {
                        apply_speed_selection(rate, true);
                        open_player_settings_menu(SettingsMenuPage::Root);
                    }
                });
            }
        }
        SettingsMenuPage::Resolution => {
            let (cur_val, opts) = read_select_options("sel-format");
            let mut items_html = String::new();
            for (val, text) in &opts {
                let active = *val == cur_val;
                let check = if active {
                    ICON_CHECK
                } else {
                    r#"<span class="ps-check-spacer"></span>"#
                };
                let cls = if active {
                    "ps-option active"
                } else {
                    "ps-option"
                };

                let (display_text, badge_html) = if val == "auto" {
                    let active_h = if active {
                        tauri_ipc::bridge_get_active_dash_height()
                    } else {
                        0
                    };
                    if active_h > 0 {
                        (
                            format!("Auto ({active_h}p)"),
                            render_quality_badge_html(quality_badge_for_height(active_h)),
                        )
                    } else {
                        ("Auto".to_string(), String::new())
                    }
                } else {
                    let badge = parse_resolution_height(val, text).and_then(quality_badge_for_height);
                    (text.clone(), render_quality_badge_html(badge))
                };

                items_html.push_str(&format!(
                    r#"<button type="button" class="{cls}" data-ps-quality="{val}" role="menuitemradio" aria-checked="{active}">{check}<span class="ps-option-label">{lbl}{badge_html}</span></button>"#,
                    val = escape_html(val),
                    lbl = escape_html(&display_text),
                ));
            }
            if opts.is_empty() {
                items_html.push_str(r#"<div class="ps-empty-note">No stream qualities available</div>"#);
            }

            menu.set_inner_html(&format!(
                r#"<button type="button" class="ps-header" data-ps-back="root">{ICON_CHEVRON_LEFT}<span>Resolution</span></button>
<div class="ps-options-scroll">{items_html}</div>"#
            ));

            bind_settings_back_button(&menu);
            for btn in dom::query_all(&menu, "[data-ps-quality]") {
                let btn_c = btn.clone();
                dom::on_click(&btn, move |ev| {
                    ev.stop_propagation();
                    let val = btn_c.get_attribute("data-ps-quality").unwrap_or_default();
                    if let Some(sel) = dom::by_id_select("sel-format") {
                        sel.set_value(&val);
                    }
                    apply_format_selection(&val, true);
                    open_player_settings_menu(SettingsMenuPage::Root);
                });
            }
        }
        SettingsMenuPage::Rotation => {
            let cur_deg = current_rotation_deg();
            let options = [
                (0, "0° (Normal)"),
                (90, "90° Right"),
                (180, "180°"),
                (270, "90° Left (270°)"),
            ];
            let mut items_html = String::new();
            for (deg, lbl) in options {
                let active = cur_deg == deg;
                let check = if active {
                    ICON_CHECK
                } else {
                    r#"<span class="ps-check-spacer"></span>"#
                };
                let cls = if active {
                    "ps-option active"
                } else {
                    "ps-option"
                };
                items_html.push_str(&format!(
                    r#"<button type="button" class="{cls}" data-ps-rot="{deg}" role="menuitemradio" aria-checked="{active}">{check}<span class="ps-option-label">{lbl}</span></button>"#
                ));
            }

            menu.set_inner_html(&format!(
                r#"<button type="button" class="ps-header" data-ps-back="root">{ICON_CHEVRON_LEFT}<span>Rotation</span></button>
<div class="ps-options-scroll">{items_html}</div>"#
            ));

            bind_settings_back_button(&menu);
            for btn in dom::query_all(&menu, "[data-ps-rot]") {
                let btn_c = btn.clone();
                dom::on_click(&btn, move |ev| {
                    ev.stop_propagation();
                    if let Some(deg) = btn_c
                        .get_attribute("data-ps-rot")
                        .and_then(|s| s.parse::<i32>().ok())
                    {
                        apply_video_rotation(deg, true);
                        open_player_settings_menu(SettingsMenuPage::Root);
                    }
                });
            }
        }
    }
}

fn bind_settings_back_button(menu: &web_sys::Element) {
    for btn in dom::query_all(menu, "[data-ps-back='root']") {
        dom::on_click(&btn, move |ev| {
            ev.stop_propagation();
            open_player_settings_menu(SettingsMenuPage::Root);
        });
    }
}

thread_local! {
    static SABR_BACKOFF_INTERVAL: Cell<Option<i32>> = const { Cell::new(None) };
    static SABR_BACKOFF_DEADLINE_MS: Cell<f64> = const { Cell::new(0.0) };
}

fn paint_sabr_backoff_pill() -> bool {
    let deadline = SABR_BACKOFF_DEADLINE_MS.with(|d| d.get());
    let remaining_ms = deadline - js_sys::Date::now();
    let Some(el) = dom::by_id("sabr-backoff-pill") else {
        return false;
    };
    if remaining_ms <= 200.0 {
        let _ = el.class_list().add_1("hidden");
        el.set_text_content(Some(""));
        return false;
    }
    let secs = (remaining_ms / 1000.0).ceil() as u64;
    el.set_text_content(Some(&format!("Remaining SABR backoff time: {secs}s")));
    let _ = el.class_list().remove_1("hidden");
    true
}

pub fn clear_sabr_backoff_ui() {
    SABR_BACKOFF_DEADLINE_MS.with(|d| d.set(0.0));
    SABR_BACKOFF_INTERVAL.with(|slot| {
        if let Some(id) = slot.take() {
            dom::window().clear_interval_with_handle(id);
        }
    });
    if let Some(el) = dom::by_id("sabr-backoff-pill") {
        let _ = el.class_list().add_1("hidden");
        el.set_text_content(Some(""));
    }
}

pub fn handle_sabr_backoff(video_id: &str, remaining_ms: u64) {
    let is_active = ACTIVE_VIDEO_ID.with(|id| id.borrow().as_str() == video_id);
    if !is_active {
        return;
    }
    if remaining_ms < 500 {
        clear_sabr_backoff_ui();
        return;
    }
    SABR_BACKOFF_DEADLINE_MS.with(|d| d.set(js_sys::Date::now() + remaining_ms as f64));
    paint_sabr_backoff_pill();

    SABR_BACKOFF_INTERVAL.with(|slot| {
        if let Some(old_id) = slot.take() {
            dom::window().clear_interval_with_handle(old_id);
        }
        let cb = Closure::<dyn FnMut()>::new(|| {
            if !paint_sabr_backoff_pill() {
                clear_sabr_backoff_ui();
            }
        });
        if let Ok(id) = dom::window()
            .set_interval_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), 250)
        {
            slot.set(Some(id));
        }
        cb.forget();
    });
}
