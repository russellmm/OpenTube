//! OpenTube Rust WASM desktop frontend entry point (`ot-ui-wasm`).

mod components;
mod dom;
mod fmt;
mod state;
mod tauri_ipc;
mod views;

use std::cell::Cell;
use std::rc::Rc;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::components::{close_modal, hide_context_menu, show_shortcuts_modal};
use crate::fmt::{escape_html, extract_playlist_id_from_input, extract_video_id_from_input};
use crate::state::{
    apply_appearance, new_store, sync_watched_from_history, update_account_pill, AppStore, Route,
};
use crate::views::{navigate, navigate_back, navigate_forward, navigate_replace};

#[wasm_bindgen(start)]
pub fn start() {
    let store = new_store();
    wire_global_shell(&store);
    wire_search_bar(&store);
    wire_keyboard_shortcuts(&store);
    wire_download_events(&store);

    let st_boot = store.clone();
    spawn_local(async move {
        match tauri_ipc::get_settings().await {
            Ok(settings) => {
                apply_appearance(&settings);
                let landing = Route::from_landing(settings.landing_page);
                let refresh_on_startup = settings.refresh_feed_on_startup;
                st_boot.borrow_mut().settings = settings;
                if let Ok(acc) = tauri_ipc::account_status().await {
                    update_account_pill(&acc);
                    st_boot.borrow_mut().account = acc;
                }
                if let Ok(hist) = tauri_ipc::list_history().await {
                    sync_watched_from_history(&st_boot, &hist);
                }
                if refresh_on_startup && landing == Route::Subscriptions {
                    // Let the initial Subscriptions view itself execute the forced refresh
                    // (same single code path as clicking "Refresh Feed", zero race condition).
                    st_boot.borrow_mut().pending_startup_feed_refresh = true;
                }
                navigate_replace(&st_boot, landing.clone());

                if refresh_on_startup && landing != Route::Subscriptions {
                    // Landing on another view: refresh subscriptions once in the background
                    // so the cache is already fresh when switching to Subscriptions.
                    let st_bg = st_boot.clone();
                    spawn_local(async move {
                        if let Ok(subs) = tauri_ipc::list_subscriptions().await {
                            st_bg.borrow_mut().subscriptions = subs;
                        }
                        match tauri_ipc::refresh_subscriptions(true).await {
                            Ok(videos) => {
                                st_bg.borrow_mut().feed_videos = videos;
                                views::subscriptions::paint_feed_if_visible(&st_bg);
                                dom::toast("Subscriptions feed refreshed.");
                            }
                            Err(e) => {
                                dom::toast(&format!("Startup feed refresh failed: {e}"));
                            }
                        }
                    });
                }
            }
            Err(e) => {
                dom::main_el().set_inner_html(&format!(
                    "<div class=\"status-banner\">Failed to start OpenTube: {}</div>",
                    escape_html(&e)
                ));
            }
        }
    });
}

fn wire_global_shell(store: &AppStore) {
    let st_sb = store.clone();
    dom::on_click_id("btn-toggle-sidebar", move |_| {
        if let Some(sb) = dom::by_id("sidebar") {
            let collapsed = sb.class_list().toggle("collapsed").unwrap_or(false);
            let mut next = st_sb.borrow().settings.clone();
            next.hide_labels_side_bar = collapsed;
            let st_in = st_sb.clone();
            spawn_local(async move {
                if let Ok(saved) = tauri_ipc::save_settings(&next).await {
                    st_in.borrow_mut().settings = saved;
                }
            });
        }
    });

    let st = store.clone();
    dom::on_click_id("btn-nav-back", move |_| navigate_back(&st));

    let st = store.clone();
    dom::on_click_id("btn-nav-forward", move |_| navigate_forward(&st));

    let st = store.clone();
    dom::on_click_id("btn-home", move |_| navigate(&st, Route::Subscriptions));

    dom::on_click_id("btn-shortcuts", |_| show_shortcuts_modal());

    let st = store.clone();
    dom::on_click_id("account-pill", move |_| {
        st.borrow_mut().settings_tab = "account".to_string();
        navigate(&st, Route::Settings);
    });

    let st_unload = store.clone();
    let unload_cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        views::watch::flush_current_watch_progress(&st_unload);
    });
    let _ = dom::window().add_event_listener_with_callback(
        "beforeunload",
        unload_cb.as_ref().unchecked_ref(),
    );
    unload_cb.forget();

    if let Some(sidebar) = dom::by_id("sidebar") {
        for btn in dom::query_all(&sidebar, ".nav-item") {
            let st = store.clone();
            let btn_c = btn.clone();
            dom::on_click(&btn, move |_| {
                let view = btn_c.get_attribute("data-view").unwrap_or_default();
                let route = match view.as_str() {
                    "channels" => Route::Channels,
                    "playlists" => Route::Playlists,
                    "history" => Route::History,
                    "downloads" => Route::Downloads,
                    "settings" => Route::Settings,
                    _ => Route::Subscriptions,
                };
                navigate(&st, route);
            });
        }
    }

    // Close menus/modals when clicking outside
    let doc = dom::document();
    let cb = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |ev: web_sys::MouseEvent| {
        hide_context_menu();
        if let Some(target) = ev.target().and_then(|t| t.dyn_into::<web_sys::Node>().ok()) {
            if let Some(form) = dom::by_id("search-form") {
                if !form.contains(Some(&target)) {
                    if let Some(dd) = dom::by_id("search-suggestions") {
                        let _ = dd.class_list().add_1("hidden");
                    }
                }
            }
            if let Some(overlay) = dom::by_id("modal-overlay") {
                if target == *overlay.as_ref() {
                    close_modal();
                }
            }
            if views::watch::is_player_settings_open() {
                let in_menu = dom::by_id("player-settings-menu")
                    .map(|m| m.contains(Some(&target)))
                    .unwrap_or(false);
                let in_btn = dom::by_id("ctrl-settings")
                    .map(|b| b.contains(Some(&target)))
                    .unwrap_or(false);
                if !in_menu && !in_btn {
                    views::watch::close_player_settings_menu();
                    let in_stage = dom::by_id("player-stage")
                        .map(|s| s.contains(Some(&target)))
                        .unwrap_or(false);
                    if !in_stage {
                        if let Some(v) = dom::by_id_video("video-player") {
                            if !v.paused() {
                                if let Some(stage) = dom::by_id("player-stage") {
                                    let _ = stage.class_list().remove_1("controls-visible");
                                }
                            }
                        }
                    }
                }
            }
        }
    });
    let _ = doc.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
    cb.forget();
}

fn wire_download_events(store: &AppStore) {
    let st_dl = store.clone();
    let dl_cb = Closure::<dyn FnMut(JsValue)>::new(move |payload: JsValue| {
        if let Ok(job) = serde_wasm_bindgen::from_value::<ot_domain::DownloadJob>(payload) {
            let prev_status = st_dl
                .borrow()
                .downloads
                .iter()
                .find(|j| j.id == job.id)
                .map(|j| j.status);
            let now_status = job.status;
            let title = job.title.clone();
            let err_opt = job.error.clone();

            crate::state::upsert_download_job(&st_dl, job);
            views::downloads::refresh_if_visible(&st_dl);

            if prev_status != Some(now_status) {
                match now_status {
                    ot_domain::DownloadStatus::Completed => {
                        dom::toast(&format!("Download complete: {title}"));
                    }
                    ot_domain::DownloadStatus::Failed => {
                        let msg = err_opt.unwrap_or_else(|| "Unknown error".to_string());
                        dom::toast(&format!("Download failed ({title}): {msg}"));
                    }
                    _ => {}
                }
            }
        }
    });
    tauri_ipc::bridge_listen_tauri_event("download-updated", &dl_cb);
    dl_cb.forget();

    let st_ff = store.clone();
    let ff_cb = Closure::<dyn FnMut(JsValue)>::new(move |payload: JsValue| {
        if let Ok(status) = serde_wasm_bindgen::from_value::<ot_domain::FfmpegStatus>(payload) {
            views::downloads::handle_ffmpeg_status_update(&st_ff, status.clone());
            views::settings::refresh_ffmpeg_status_if_visible(&st_ff, &status);
        }
    });
    tauri_ipc::bridge_listen_tauri_event("ffmpeg-status", &ff_cb);
    ff_cb.forget();

    #[derive(serde::Deserialize)]
    struct SabrBackoffPayload {
        video_id: String,
        remaining_ms: u64,
    }
    let sabr_cb = Closure::<dyn FnMut(JsValue)>::new(move |payload: JsValue| {
        if let Ok(ev) = serde_wasm_bindgen::from_value::<SabrBackoffPayload>(payload) {
            views::watch::handle_sabr_backoff(&ev.video_id, ev.remaining_ms);
        }
    });
    tauri_ipc::bridge_listen_tauri_event("sabr-backoff", &sabr_cb);
    sabr_cb.forget();
}

fn wire_search_bar(store: &AppStore) {
    if let Some(form) = dom::by_id("search-form") {
        let st = store.clone();
        dom::on_event(&form, "submit", move |ev| {
            ev.prevent_default();
            if let Some(dd) = dom::by_id("search-suggestions") {
                let _ = dd.class_list().add_1("hidden");
            }
            let Some(inp) = dom::by_id_input("search-input") else {
                return;
            };
            let q = inp.value().trim().to_string();
            if q.is_empty() {
                return;
            }
            if let Some(vid) = extract_video_id_from_input(&q) {
                navigate(
                    &st,
                    Route::Watch {
                        video_id: vid,
                        start_time: 0.0,
                    },
                );
            } else if let Some(pid) = extract_playlist_id_from_input(&q) {
                navigate(&st, Route::RemotePlaylist(pid));
            } else {
                st.borrow_mut().search_filters = ot_domain::SearchFilters::default();
                navigate(&st, Route::Search(q));
            }
        });
    }

    let timer_id: Rc<Cell<Option<i32>>> = Rc::new(Cell::new(None));
    let st_inp = store.clone();
    let timer_c = timer_id.clone();
    dom::on_input_id("search-input", move |_| {
        if let Some(tid) = timer_c.take() {
            dom::window().clear_timeout_with_handle(tid);
        }
        let Some(inp) = dom::by_id_input("search-input") else {
            return;
        };
        let q = inp.value().trim().to_string();
        if q.is_empty()
            || !st_inp.borrow().settings.enable_search_suggestions
            || extract_video_id_from_input(&q).is_some()
        {
            if let Some(dd) = dom::by_id("search-suggestions") {
                let _ = dd.class_list().add_1("hidden");
            }
            return;
        }

        let st = st_inp.clone();
        let cb = Closure::<dyn FnMut()>::once(move || {
            let st_in = st.clone();
            let q_in = q.clone();
            spawn_local(async move {
                match tauri_ipc::search_suggestions(&q_in).await {
                    Ok(items) if !items.is_empty() => {
                        show_suggestion_items(&st_in, &items[..items.len().min(8)], false);
                    }
                    _ => {
                        if let Some(dd) = dom::by_id("search-suggestions") {
                            let _ = dd.class_list().add_1("hidden");
                        }
                    }
                }
            });
        });
        if let Ok(id) = dom::window().set_timeout_with_callback_and_timeout_and_arguments_0(
            cb.as_ref().unchecked_ref(),
            180,
        ) {
            timer_c.set(Some(id));
        }
        cb.forget();
    });

    // Show recent search history when focusing an empty search box
    if let Some(inp) = dom::by_id("search-input") {
        let st_foc = store.clone();
        dom::on_event(&inp, "focus", move |_| {
            let val = dom::by_id_input("search-input")
                .map(|i| i.value())
                .unwrap_or_default();
            if !val.trim().is_empty() || !st_foc.borrow().settings.remember_search_history {
                return;
            }
            let st = st_foc.clone();
            spawn_local(async move {
                if let Ok(hist) = tauri_ipc::list_search_history().await {
                    let queries: Vec<String> =
                        hist.into_iter().take(6).map(|h| h.query).collect();
                    if !queries.is_empty() {
                        show_suggestion_items(&st, &queries, true);
                    }
                }
            });
        });
    }
}

fn show_suggestion_items(store: &AppStore, items: &[String], is_history: bool) {
    let Some(dd) = dom::by_id("search-suggestions") else {
        return;
    };
    let prefix = if is_history { "🕘 " } else { "" };
    let html: String = items
        .iter()
        .map(|s| {
            format!(
                "<button type=\"button\" class=\"suggestion-item\" data-sugg=\"{v}\">{prefix}{v}</button>",
                v = escape_html(s)
            )
        })
        .collect();
    dd.set_inner_html(&html);
    let _ = dd.class_list().remove_1("hidden");

    for btn in dom::query_all(&dd, ".suggestion-item") {
        let st = store.clone();
        let btn_c = btn.clone();
        dom::on_click(&btn, move |_| {
            if let Some(q) = btn_c.get_attribute("data-sugg") {
                if let Some(inp) = dom::by_id_input("search-input") {
                    inp.set_value(&q);
                }
                if let Some(dd) = dom::by_id("search-suggestions") {
                    let _ = dd.class_list().add_1("hidden");
                }
                st.borrow_mut().search_filters = ot_domain::SearchFilters::default();
                navigate(&st, Route::Search(q));
            }
        });
    }
}

fn wire_keyboard_shortcuts(store: &AppStore) {
    let st = store.clone();
    dom::on_keydown_doc(move |ev| {
        let key = ev.key();

        if key == "Escape" {
            close_modal();
            hide_context_menu();
            views::watch::close_player_settings_menu();
            if let Some(dd) = dom::by_id("search-suggestions") {
                let _ = dd.class_list().add_1("hidden");
            }
            return;
        }

        if ev.alt_key() && key == "ArrowLeft" {
            ev.prevent_default();
            navigate_back(&st);
            return;
        }
        if ev.alt_key() && key == "ArrowRight" {
            ev.prevent_default();
            navigate_forward(&st);
            return;
        }

        let in_input = dom::document()
            .active_element()
            .map(|el| {
                let tag = el.tag_name();
                if tag == "INPUT" && el.get_attribute("type").as_deref() == Some("range") {
                    false
                } else {
                    matches!(tag.as_str(), "INPUT" | "TEXTAREA" | "SELECT")
                }
            })
            .unwrap_or(false);
        if in_input {
            return;
        }

        if key == "/" {
            ev.prevent_default();
            if let Some(inp) = dom::by_id_input("search-input") {
                let _ = inp.focus();
            }
            return;
        }
        if key == "?" {
            ev.prevent_default();
            if let Some(m) = dom::by_id("modal-overlay") {
                if m.class_list().contains("hidden") {
                    show_shortcuts_modal();
                } else {
                    close_modal();
                }
            }
            return;
        }

        let (is_watch, using_fb, skip_secs) = {
            let s = st.borrow();
            (
                matches!(s.route, Route::Watch { .. }),
                s.using_fallback,
                s.settings.default_skip_interval.max(1) as f64,
            )
        };
        if !is_watch || using_fb {
            return;
        }
        let Some(video) = dom::by_id_video("video-player") else {
            return;
        };

        match key.to_ascii_lowercase().as_str() {
            "k" | " " => {
                ev.prevent_default();
                if video.paused() {
                    let _ = video.play();
                } else {
                    let _ = video.pause();
                }
            }
            "j" => {
                video.set_current_time((video.current_time() - 10.0).max(0.0));
            }
            "l" => {
                let dur = video.duration();
                let target = video.current_time() + 10.0;
                video.set_current_time(if dur.is_finite() { target.min(dur) } else { target });
            }
            "arrowleft" => {
                ev.prevent_default();
                video.set_current_time((video.current_time() - skip_secs).max(0.0));
            }
            "arrowright" => {
                ev.prevent_default();
                let dur = video.duration();
                let target = video.current_time() + skip_secs;
                video.set_current_time(if dur.is_finite() { target.min(dur) } else { target });
            }
            "arrowup" if dom::document().fullscreen_element().is_some() => {
                ev.prevent_default();
                let cur_pct = if video.muted() {
                    0i32
                } else {
                    (video.volume() * 100.0).round() as i32
                };
                let next_pct = (cur_pct + 2).clamp(0, 100);
                video.set_volume(next_pct as f64 / 100.0);
                video.set_muted(next_pct == 0);
                views::watch::show_player_hud(&format!("🔊 {next_pct}%"));
            }
            "arrowdown" if dom::document().fullscreen_element().is_some() => {
                ev.prevent_default();
                let cur_pct = if video.muted() {
                    0i32
                } else {
                    (video.volume() * 100.0).round() as i32
                };
                let next_pct = (cur_pct - 2).clamp(0, 100);
                video.set_volume(next_pct as f64 / 100.0);
                video.set_muted(next_pct == 0);
                let icon = if next_pct == 0 { "🔇" } else { "🔊" };
                views::watch::show_player_hud(&format!("{icon} {next_pct}%"));
            }
            "m" => {
                let next_muted = !video.muted();
                video.set_muted(next_muted);
                let pct = if next_muted {
                    0
                } else {
                    (video.volume() * 100.0).round() as i32
                };
                let icon = if next_muted || pct == 0 { "🔇" } else { "🔊" };
                views::watch::show_player_hud(&format!("{icon} {pct}%"));
            }
            "f" => {
                let target: web_sys::Element = dom::by_id("player-stage")
                    .unwrap_or_else(|| video.clone().into());
                spawn_local(async move {
                    let _ = tauri_ipc::toggle_fullscreen(&target).await;
                });
            }
            "t" => {
                views::watch::toggle_theater_mode(&st);
            }
            "i" => {
                ev.prevent_default();
                views::watch::clip_mark_in_from_playhead(&st);
            }
            "o" => {
                ev.prevent_default();
                views::watch::clip_mark_out_from_playhead(&st);
            }
            "c" => {
                if let Some(sel) = dom::by_id_select("sel-captions") {
                    if sel.value().is_empty() && sel.length() > 1 {
                        sel.set_selected_index(1);
                    } else {
                        sel.set_selected_index(0);
                    }
                    tauri_ipc::bridge_set_caption_track(&video, &sel.value());
                    views::watch::sync_player_settings_ui();
                    let cap_txt = if sel.value().is_empty() {
                        "Captions: Off"
                    } else {
                        "Captions: On"
                    };
                    views::watch::show_player_hud(cap_txt);
                }
            }
            "<" | "," if ev.shift_key() => {
                let next = (video.playback_rate() - 0.25).clamp(0.25, 2.0);
                video.set_playback_rate(next);
                if let Some(sel) = dom::by_id_select("sel-speed") {
                    sel.set_value(&format!("{next}"));
                }
                views::watch::sync_player_settings_ui();
                dom::toast(&format!("Speed: {next}x"));
            }
            ">" | "." if ev.shift_key() => {
                let next = (video.playback_rate() + 0.25).clamp(0.25, 2.0);
                video.set_playback_rate(next);
                if let Some(sel) = dom::by_id_select("sel-speed") {
                    sel.set_value(&format!("{next}"));
                }
                views::watch::sync_player_settings_ui();
                dom::toast(&format!("Speed: {next}x"));
            }
            _ => {}
        }
    });
}
