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
use crate::state::{confirm_unsubscribe, mark_video_watched, AppStore, Route};
use crate::tauri_ipc::{self, WatchSessionResponse};
use crate::views::navigate;

pub async fn render(store: &AppStore, video_id: String, start_time: f64) {
    {
        let mut st = store.borrow_mut();
        st.skipped_segments.clear();
        st.last_progress_save = 0.0;
        st.audio_only = st.settings.default_video_format == VideoFormatPreference::Audio;
        st.theater_mode = st.settings.default_viewing_mode == DefaultViewingMode::Fullwindow;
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
    store.borrow_mut().watch = Some(watch.clone());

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

    let speed_options: String = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0]
        .iter()
        .map(|r| {
            let sel = if (s.default_playback - r).abs() < 0.01 {
                "selected"
            } else {
                ""
            };
            format!("<option value=\"{r}\" {sel}>{r}x</option>")
        })
        .collect();

    let mut caption_options = String::from(r#"<option value="">Off</option>"#);
    let mut caption_tracks = String::new();
    for (idx, c) in watch.captions.iter().enumerate() {
        let is_default = idx == 0 && s.enable_subtitles_by_default;
        caption_options.push_str(&format!(
            "<option value=\"{code}\" {sel}>{name}</option>",
            code = escape_html(&c.language_code),
            sel = if is_default { "selected" } else { "" },
            name = escape_html(&c.name)
        ));
        caption_tracks.push_str(&format!(
            "<track kind=\"subtitles\" srclang=\"{code}\" label=\"{name}\" src=\"{url}\" {def} />",
            code = escape_html(&c.language_code),
            name = escape_html(&c.name),
            url = escape_html(&c.proxy_url),
            def = if is_default { "default" } else { "" },
        ));
    }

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

    let vol_pct = (s.default_volume.clamp(0.0, 1.0) * 100.0).round() as u32;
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

    let player_stage_html = if is_upcoming_premiere {
        let thumb = watch
            .details
            .thumbnail_url
            .clone()
            .unwrap_or_else(|| {
                format!(
                    "https://i.ytimg.com/vi/{}/hqdefault.jpg",
                    watch.details.video_id
                )
            });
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
            thumb = escape_html(&thumb),
            reason = escape_html(reason),
        )
    } else {
        format!(
            r#"<video id="video-player" playsinline crossorigin="anonymous">
      {caption_tracks}
    </video>
    <div id="player-hud" class="player-hud"></div>
    <div id="player-controls" class="player-controls">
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
          <button type="button" id="ctrl-theater" class="ctrl-btn" title="Theater Mode (T)">▭</button>
          <button type="button" id="ctrl-pip" class="ctrl-btn" title="Picture-in-Picture">⧉</button>
          <button type="button" id="ctrl-fullscreen" class="ctrl-btn" title="Fullscreen (F)">⛶</button>
        </div>
      </div>
    </div>"#
        )
    };

    let download_disabled = if watch.details.is_live || is_upcoming_premiere {
        " disabled title=\"Live streams and upcoming premieres cannot be downloaded\""
    } else {
        " title=\"Download full video (MP4/MKV) or audio only (MP3)\""
    };
    let clip_disabled = if watch.details.is_live || is_upcoming_premiere {
        " disabled title=\"Live streams and upcoming premieres cannot be clipped\""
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
    <div class="toolbar-group">
      <label>Quality: <select id="sel-format"><option value="auto">Auto (DASH)</option></select></label>
      <label>Speed: <select id="sel-speed">{speed_options}</select></label>
      <label>Captions: <select id="sel-captions">{caption_options}</select></label>
      <button type="button" id="btn-audio-only" class="btn{ao_cls}" title="Switch between video+audio and audio-only">🎧 Audio</button>
      <button type="button" id="btn-theater" class="btn{th_cls}" title="Toggle Theater Mode (T)">▭ Theater</button>
      <button type="button" id="btn-pip" class="btn">PiP</button>
      {screenshot_btn}
      <button type="button" id="btn-reload-watch" class="btn">Reload</button>
    </div>
    <div class="toolbar-group">
      <button type="button" id="btn-yt-fallback" class="btn" title="Switch between OpenTube player and YouTube's own player">YouTube Player</button>
      <button type="button" id="btn-download-video" class="btn"{download_disabled}>⬇ Download</button>
      <button type="button" id="btn-toggle-clip" class="btn"{clip_disabled}>✂ Clip</button>
      <button type="button" id="btn-add-playlist" class="btn">📑 Save</button>
      <button type="button" id="btn-fav" class="btn">★ Favorite</button>
      <button type="button" id="btn-copy-yt" class="btn">Copy Link</button>
      <button type="button" id="btn-open-yt" class="btn">Open in Browser</button>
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
    } else if let Some(video_el) = dom::by_id_video("video-player") {
        video_el.set_volume(s.default_volume.clamp(0.0, 1.0));
        video_el.set_playback_rate(s.default_playback);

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
    dom::on_change_id("sel-speed", |_| {
        if let (Some(sel), Some(v)) = (dom::by_id_select("sel-speed"), dom::by_id_video("video-player")) {
            if let Ok(rate) = sel.value().parse::<f64>() {
                v.set_playback_rate(rate);
            }
        }
    });

    dom::on_change_id("sel-captions", |_| {
        if let (Some(sel), Some(v)) = (
            dom::by_id_select("sel-captions"),
            dom::by_id_video("video-player"),
        ) {
            tauri_ipc::bridge_set_caption_track(&v, &sel.value());
        }
    });

    let st_ao = store.clone();
    let watch_ao = watch.clone();
    dom::on_click_id("btn-audio-only", move |_| {
        let cur_time = dom::by_id_video("video-player")
            .map(|v| v.current_time())
            .unwrap_or(0.0);
        let next_ao = {
            let mut st = st_ao.borrow_mut();
            st.audio_only = !st.audio_only;
            st.audio_only
        };
        if let Some(btn) = dom::by_id("btn-audio-only") {
            let _ = btn.class_list().toggle_with_force("btn-active", next_ao);
        }
        let st = st_ao.clone();
        let w = watch_ao.clone();
        spawn_local(async move {
            mount_selected_stream(&st, &w, cur_time, next_ao).await;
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
        let cur = dom::by_id_video("video-player")
            .map(|v| v.current_time().max(0.0))
            .unwrap_or(0.0);
        navigate(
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
        if is_subbed {
            if !confirm_unsubscribe(&st, &d.author) {
                return;
            }
            spawn_local(async move {
                if let Ok(subs) = tauri_ipc::unsubscribe_channel(&d.author_id).await {
                    st.borrow_mut().subscriptions = subs;
                    dom::toast(&format!("Unsubscribed from {}", d.author));
                    if let Some(btn) = dom::by_id("btn-watch-sub") {
                        btn.set_class_name("btn-primary");
                        btn.set_text_content(Some("Subscribe"));
                    }
                }
            });
        } else {
            spawn_local(async move {
                if let Ok(subs) = tauri_ipc::subscribe_channel(
                    &d.author_id,
                    &d.author,
                    d.author_thumbnail_url.as_deref(),
                )
                .await
                {
                    st.borrow_mut().subscriptions = subs;
                    dom::toast(&format!("Subscribed to {}", d.author));
                    if let Some(btn) = dom::by_id("btn-watch-sub") {
                        btn.set_class_name("btn-danger");
                        btn.set_text_content(Some("Unsubscribe"));
                    }
                }
            });
        }
    });

    // Auto-switch immediately if InnerTube reported unplayable and fallback is enabled
    if !is_upcoming_premiere && watch.should_fallback && s.use_youtube_player_fallback {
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

    tauri_ipc::destroy_player().await;

    if audio_only {
        let audio_formats: Vec<_> = watch
            .formats
            .iter()
            .filter(|f| f.has_audio && !f.has_video)
            .collect();
        if !audio_formats.is_empty() {
            let opts: String = audio_formats
                .iter()
                .map(|f| {
                    format!(
                        "<option value=\"{}\">{} ({})</option>",
                        escape_html(&f.proxy_url),
                        escape_html(&f.label),
                        escape_html(f.mime_type.split(';').next().unwrap_or(""))
                    )
                })
                .collect();
            format_sel.set_inner_html(&opts);
            video_el.set_src(&audio_formats[0].proxy_url);
            if start_time > 0.0 {
                video_el.set_current_time(start_time);
            }
            if settings.autoplay_videos {
                let _ = video_el.play();
            }
            dom::on_change_id("sel-format", |_| {
                if let (Some(sel), Some(v)) =
                    (dom::by_id_select("sel-format"), dom::by_id_video("video-player"))
                {
                    let cur = v.current_time();
                    let playing = !v.paused();
                    v.set_src(&sel.value());
                    v.set_current_time(cur);
                    if playing {
                        let _ = v.play();
                    }
                }
            });
            return;
        }
    }

    let has_adaptive = watch.formats.iter().any(|f| f.has_video && !f.has_audio)
        && watch.formats.iter().any(|f| f.has_audio && !f.has_video);
    let prefer_dash = settings.default_video_format != VideoFormatPreference::Legacy;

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

        let res = tauri_ipc::mount_dash(
            &video_el,
            &watch.manifest_url,
            &settings.default_quality,
            start_time,
            &on_err,
        )
        .await;
        on_err.forget();

        if res.ok {
            let mut opts = String::from(r#"<option value="auto">Auto (DASH)</option>"#);
            for h in &res.heights {
                opts.push_str(&format!("<option value=\"h:{h}\">{h}p</option>"));
            }
            format_sel.set_inner_html(&opts);
            if let Some(sel_h) = res.selected_height {
                format_sel.set_value(&format!("h:{sel_h}"));
            }
            dom::on_change_id("sel-format", |_| {
                if let Some(sel) = dom::by_id_select("sel-format") {
                    tauri_ipc::bridge_select_dash_quality(&sel.value());
                }
            });

            if start_time > 0.0 && (video_el.current_time() - start_time).abs() > 2.0 {
                video_el.set_current_time(start_time);
            }
            if settings.autoplay_videos {
                let _ = video_el.play();
            }
            return;
        }
    }

    // Legacy muxed fallback
    let opts: String = watch
        .formats
        .iter()
        .map(|f| {
            let selected = watch.muxed_stream_url.as_deref() == Some(f.proxy_url.as_str());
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

    let initial = watch
        .muxed_stream_url
        .as_deref()
        .or_else(|| watch.formats.first().map(|f| f.proxy_url.as_str()))
        .unwrap_or("");
    if !initial.is_empty() {
        video_el.set_src(initial);
        if start_time > 0.0 {
            video_el.set_current_time(start_time);
        }
        if settings.autoplay_videos {
            let _ = video_el.play();
        }
    }

    dom::on_change_id("sel-format", |_| {
        if let (Some(sel), Some(v)) =
            (dom::by_id_select("sel-format"), dom::by_id_video("video-player"))
        {
            let cur = v.current_time();
            let playing = !v.paused();
            v.set_src(&sel.value());
            v.set_current_time(cur);
            if playing {
                let _ = v.play();
            }
        }
    });
}

pub fn toggle_theater_mode(store: &AppStore) {
    let next = {
        let mut st = store.borrow_mut();
        st.theater_mode = !st.theater_mode;
        st.theater_mode
    };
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
            if vid.paused() || drag.get() || hov.get() {
                return;
            }
            let drag_c = drag.clone();
            let hov_c = hov.clone();
            let vid_c = vid.clone();
            let timer_c = timer.clone();
            let cb = Closure::<dyn FnMut()>::once(move || {
                timer_c.set(None);
                if !vid_c.paused() && !drag_c.get() && !hov_c.get() {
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

    // Helper: sync play button, time label, played bar/thumb, buffered bar, and volume
    let sync_ui = {
        let vid = video_el.clone();
        let drag = is_dragging.clone();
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
                if let Some(buf_el) = dom::by_id_html("seek-buffered") {
                    let ranges = vid.buffered();
                    let mut buf_end = 0.0f64;
                    for i in 0..ranges.length() {
                        if let (Ok(s), Ok(e)) = (ranges.start(i), ranges.end(i)) {
                            if s <= cur + 1.0 && e > buf_end {
                                buf_end = e;
                            }
                        }
                    }
                    let bpct = ((buf_end / dur) * 100.0).clamp(0.0, 100.0);
                    let _ = buf_el.style().set_property("width", &format!("{bpct:.3}%"));
                }
            }
        })
    };

    // Initial sync
    sync_ui();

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
    for ev_name in ["play", "pause", "ended"] {
        let su = sync_ui.clone();
        let sh = schedule_hide.clone();
        dom::on_event(video_el, ev_name, move |_| {
            su();
            sh();
        });
    }

    // Click video to play/pause, double-click to toggle fullscreen
    let vid_click = video_el.clone();
    let sh_click = schedule_hide.clone();
    dom::on_click(video_el, move |_| {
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
            if !vid_l.paused() && !drag_l.get() {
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
