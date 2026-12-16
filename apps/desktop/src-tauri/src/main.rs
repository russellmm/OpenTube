#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod power;
mod state;
mod tray;
mod youtube_fallback;

use tauri::{Manager, WindowEvent};

use crate::state::{default_data_dir, AppState};

fn main() {
    let data_dir = default_data_dir();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tray::show_main_window(app);
        }))
        .setup(move |app| {
            let state = tauri::async_runtime::block_on(AppState::initialize(data_dir.clone()))
                .map_err(|e| std::io::Error::other(format!("AppState init failed: {e}")))?;

            app.manage(state);
            let _ = tray::setup_tray(app.handle());
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let WindowEvent::Resized(_) = event {
                    if let Ok(true) = window.is_minimized() {
                        if let Some(state) = window.try_state::<AppState>() {
                            if let Ok(store) = state.store.lock() {
                                if let Ok(settings) = store.load_settings() {
                                    if settings.hide_to_tray_on_minimize {
                                        let _ = window.hide();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_settings,
            commands::save_settings,
            commands::list_subscriptions,
            commands::subscribe_channel,
            commands::unsubscribe_channel,
            commands::update_subscription_tags,
            commands::refresh_subscriptions,
            commands::search_videos,
            commands::search_suggestions,
            commands::get_channel,
            commands::get_playlist,
            commands::prepare_watch,
            commands::list_history,
            commands::record_watch_history,
            commands::update_watch_progress,
            commands::remove_history_item,
            commands::clear_history,
            commands::list_search_history,
            commands::clear_search_history,
            commands::list_playlists,
            commands::create_playlist,
            commands::rename_playlist,
            commands::delete_playlist,
            commands::add_video_to_playlist,
            commands::remove_video_from_playlist,
            commands::account_status,
            commands::account_sign_in,
            commands::account_finish_sign_in,
            commands::account_set_enabled,
            commands::account_sign_out,
            commands::account_import_cookies_dialog,
            commands::account_clear_watch_history,
            commands::import_file_dialog,
            commands::export_csv_dialog,
            commands::import_freetube_dir_dialog,
            commands::import_opml_dialog,
            commands::export_opml_dialog,
            commands::export_backup_dialog,
            commands::pick_screenshot_folder_dialog,
            commands::save_screenshot_data,
            commands::set_prevent_sleep,
            commands::open_external_url,
            commands::open_youtube_fallback,
            commands::resize_youtube_fallback,
            commands::close_youtube_fallback,
        ])
        .run(tauri::generate_context!())
        .expect("error while running OpenTube");
}
