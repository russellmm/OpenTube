//! Router and view dispatch for OpenTube's Rust WASM frontend.

pub mod channels;
pub mod downloads;
pub mod history;
pub mod playlists;
pub mod search;
pub mod settings;
pub mod subscriptions;
pub mod watch;

use wasm_bindgen_futures::spawn_local;

use crate::components::{close_modal, hide_context_menu};
use crate::state::{update_nav_chrome, AppStore, Route};
use crate::tauri_ipc;

pub fn navigate(store: &AppStore, target: Route) {
    navigate_internal(store, target, true);
}

pub fn navigate_replace(store: &AppStore, target: Route) {
    navigate_internal(store, target, false);
}

pub fn navigate_back(store: &AppStore) {
    let prev = {
        let mut st = store.borrow_mut();
        let Some(p) = st.back_stack.pop() else {
            return;
        };
        let cur = st.route.clone();
        st.forward_stack.push(cur);
        p
    };
    navigate_internal(store, prev, false);
}

pub fn navigate_forward(store: &AppStore) {
    let next = {
        let mut st = store.borrow_mut();
        let Some(n) = st.forward_stack.pop() else {
            return;
        };
        let cur = st.route.clone();
        st.back_stack.push(cur);
        n
    };
    navigate_internal(store, next, false);
}

fn navigate_internal(store: &AppStore, target: Route, push_history: bool) {
    watch::flush_current_watch_progress(store);
    watch::close_player_settings_menu();
    watch::clear_sabr_backoff_ui();
    if !matches!(target, Route::Watch { .. }) {
        watch::clear_manual_quality_override();
        watch::clear_manual_audio_override();
    }
    hide_context_menu();
    close_modal();

    let (was_fallback, gen) = {
        let mut st = store.borrow_mut();
        if push_history && st.route != target {
            let prev = st.route.clone();
            st.back_stack.push(prev);
            if st.back_stack.len() > 50 {
                st.back_stack.remove(0);
            }
            st.forward_stack.clear();
        }
        st.route = target.clone();
        st.nav_generation = st.nav_generation.wrapping_add(1);
        let was_fb = st.using_fallback;
        st.using_fallback = false;
        st.theater_mode = false;
        update_nav_chrome(&st);
        (was_fb, st.nav_generation)
    };

    let st_clone = store.clone();
    spawn_local(async move {
        tauri_ipc::set_prevent_sleep(false).await;
        tauri_ipc::destroy_player().await;
        tauri_ipc::bridge_stop_fallback_observer();
        if was_fallback {
            tauri_ipc::close_youtube_fallback().await;
        }
        if st_clone.borrow().nav_generation != gen {
            return;
        }

        match target {
            Route::Subscriptions => {
                let force = {
                    let mut st = st_clone.borrow_mut();
                    std::mem::take(&mut st.pending_startup_feed_refresh)
                };
                subscriptions::render(&st_clone, force).await;
            }
            Route::Channels => channels::render_subscribed_channels(&st_clone).await,
            Route::Playlists => playlists::render_local_playlists(&st_clone).await,
            Route::RemotePlaylist(id) => playlists::render_remote_playlist(&st_clone, id).await,
            Route::History => history::render(&st_clone).await,
            Route::Downloads => downloads::render(&st_clone).await,
            Route::Settings => settings::render(&st_clone).await,
            Route::Search(q) => search::render(&st_clone, q).await,
            Route::Channel { id_or_handle, sort } => {
                channels::render_channel(&st_clone, id_or_handle, sort).await
            }
            Route::Watch {
                video_id,
                start_time,
            } => watch::render(&st_clone, video_id, start_time).await,
        }
    });
}
