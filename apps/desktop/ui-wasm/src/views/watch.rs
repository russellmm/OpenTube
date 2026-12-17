//! Watch Page view: Shaka adaptive DASH up to 4K, Audio-Only toggle, Caption track selector,
//! 0.25x–2x playback rate, Theater (full-window) & Fullscreen modes, Screenshot capture,
//! per-category SponsorBlock color/skip support, clickable description timestamps,
//! Add-to-Playlist modal, and isolated YouTube Player Fallback.

use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::spawn_local;

use ot_domain::{
    ChannelVideoSort, DefaultViewingMode, HistoryEntry, PlaylistVideo, ScreenshotMode,
    SponsorAction, VideoFormatPreference, WatchedProgressSavingMode,
};

use crate::components::show_playlist_picker_modal;
use crate::dom;
use crate::fmt::{
    escape_html, format_duration, format_screenshot_filename, format_views, now_millis,
    parse_timestamp_seconds, render_description_with_timestamps, sponsor_category_setting,
    sponsor_color_hex,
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

    paint_watch(store, &watch, start_time).await;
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

    let sb_markers = if s.use_sponsor_block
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
        if inner.is_empty() {
            String::new()
        } else {
            format!("<div class=\"sb-bar\" title=\"SponsorBlock segments\">{inner}</div>")
        }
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
            r#"<video id="video-player" controls playsinline crossorigin="anonymous">
      {caption_tracks}
    </video>"#
        )
    };

    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div id="watch-container" class="{container_cls}">
  <div id="player-stage" class="player-stage">
    {player_stage_html}
  </div>
  {sb_markers}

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
      <button type="button" id="btn-add-playlist" class="btn">📑 Save</button>
      <button type="button" id="btn-fav" class="btn">★ Favorite</button>
      <button type="button" id="btn-copy-yt" class="btn">Copy Link</button>
      <button type="button" id="btn-open-yt" class="btn">Open in Browser</button>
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

        // Mount media stream (Audio-only, Shaka DASH, or legacy muxed)
        mount_selected_stream(store, watch, start_time, audio_only).await;

        // Default fullscreen if configured
        if s.default_viewing_mode == DefaultViewingMode::Fullscreen {
            let _ = tauri_ipc::toggle_fullscreen(&video_el).await;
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

        // Wake lock events
        dom::on_event(&video_el, "play", |_| {
            spawn_local(async { tauri_ipc::set_prevent_sleep(true).await });
        });
        dom::on_event(&video_el, "pause", |_| {
            spawn_local(async { tauri_ipc::set_prevent_sleep(false).await });
        });
        dom::on_event(&video_el, "ended", |_| {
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
                    20_000.0
                } else {
                    5_000.0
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

            if start_time > 0.0 {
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
                dom::toast(&format!("Could not open YouTube player fallback: {e}"));
            }
        }
    } else {
        store.borrow_mut().using_fallback = false;
        tauri_ipc::bridge_stop_fallback_observer();
        tauri_ipc::close_youtube_fallback().await;
        if let Some(btn) = dom::by_id("btn-yt-fallback") {
            btn.set_text_content(Some("YouTube Player"));
        }
    }
}
