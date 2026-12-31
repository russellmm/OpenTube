#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod botguard;
mod commands;
mod downloads;
mod power;
mod state;
mod tray;
mod youtube_fallback;

use tauri::{Emitter, Manager, WindowEvent};
#[cfg(target_os = "linux")]
use tauri::{LogicalPosition, LogicalSize};
#[cfg(not(target_os = "linux"))]
use tauri::{PhysicalPosition, PhysicalSize};

use ot_domain::WindowBounds;
use ot_storage::OpenTubeStore;

use crate::state::{default_data_dir, AppState};

fn apply_startup_gpu_setting(data_dir: &std::path::Path) {
    let db_path = data_dir.join("opentube.sqlite");
    if !db_path.exists() {
        return;
    }
    let Ok(store) = OpenTubeStore::open(&db_path) else {
        return;
    };
    let Ok(settings) = store.load_settings() else {
        return;
    };
    if settings.disable_hardware_acceleration {
        #[cfg(windows)]
        {
            let existing = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").unwrap_or_default();
            if !existing.contains("--disable-gpu") {
                let next = if existing.is_empty() {
                    "--disable-gpu".to_string()
                } else {
                    format!("{existing} --disable-gpu")
                };
                std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", next);
            }
        }
        #[cfg(target_os = "linux")]
        {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }
}

/// Monitor rectangles `(x, y, width, height)` in the unit window bounds are stored in:
/// physical pixels on Windows, logical (scale-independent) pixels on Linux, where GTK
/// positions and sizes windows in logical units.
fn monitor_rects(app: &tauri::App) -> Vec<(i32, i32, u32, u32)> {
    let Ok(monitors) = app.available_monitors() else {
        return Vec::new();
    };
    monitors
        .iter()
        .map(|m| {
            #[cfg(target_os = "linux")]
            {
                let sf = m.scale_factor();
                let p = m.position().to_logical::<i32>(sf);
                let s = m.size().to_logical::<u32>(sf);
                (p.x, p.y, s.width, s.height)
            }
            #[cfg(not(target_os = "linux"))]
            {
                let (p, s) = (m.position(), m.size());
                (p.x, p.y, s.width, s.height)
            }
        })
        .collect()
}

fn position_is_visible_on_any_monitor(
    monitors: &[(i32, i32, u32, u32)],
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> bool {
    if monitors.is_empty() {
        return true;
    }
    let win_right = x.saturating_add(width as i32);
    let win_bottom = y.saturating_add(height as i32);
    monitors.iter().any(|&(mx, my, mw, mh)| {
        let m_right = mx.saturating_add(mw as i32);
        let m_bottom = my.saturating_add(mh as i32);
        // Require at least a 100x60 overlap so the titlebar/window is reachable.
        let overlap_w = win_right.min(m_right) - x.max(mx);
        let overlap_h = win_bottom.min(m_bottom) - y.max(my);
        overlap_w >= 100 && overlap_h >= 60
    })
}

fn restore_window_bounds(app: &tauri::App, state: &AppState) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let bounds = state
        .store
        .lock()
        .ok()
        .and_then(|s| s.load_settings().ok())
        .and_then(|s| s.window_bounds);
    if let Some(b) = bounds {
        let monitors = monitor_rects(app);
        #[cfg(not(target_os = "linux"))]
        {
            let width = b.width.max(900);
            let height = b.height.max(600);
            if position_is_visible_on_any_monitor(&monitors, b.x, b.y, width, height) {
                // Position first so multi-monitor DPI settles on the target display before sizing,
                // then re-apply exact position while the window is still hidden.
                let _ = win.set_position(PhysicalPosition::new(b.x, b.y));
                let _ = win.set_size(PhysicalSize::new(width, height));
                let _ = win.set_position(PhysicalPosition::new(b.x, b.y));
            } else {
                let _ = win.set_size(PhysicalSize::new(width, height));
            }
        }
        #[cfg(target_os = "linux")]
        {
            // Bounds are logical on Linux. The window is not mapped yet, so GTK would treat a
            // PhysicalSize as scale 1 and HiDPI windows grew by the scale factor every launch.
            // Clamp to the largest monitor so previously inflated sizes self-heal.
            let max_w = monitors.iter().map(|m| m.2).max().unwrap_or(u32::MAX).max(900);
            let max_h = monitors.iter().map(|m| m.3).max().unwrap_or(u32::MAX).max(600);
            let width = b.width.clamp(900, max_w);
            let height = b.height.clamp(600, max_h);
            let _ = win.set_size(LogicalSize::new(width, height));
            // Wayland gives clients no global position (always 0,0; the compositor places the
            // window), so only restore a real position, which X11 sessions provide.
            if (b.x, b.y) != (0, 0)
                && position_is_visible_on_any_monitor(&monitors, b.x, b.y, width, height)
            {
                let _ = win.set_position(LogicalPosition::new(b.x, b.y));
            }
        }
        if b.maximized {
            let _ = win.maximize();
        }
    }
    let _ = win.show();
    let _ = win.set_focus();
}

fn track_normal_bounds(window: &tauri::Window) {
    if !window.is_visible().unwrap_or(true)
        || window.is_minimized().unwrap_or(false)
        || window.is_maximized().unwrap_or(false)
    {
        return;
    }
    let Ok(size) = window.inner_size() else {
        return;
    };
    let Ok(pos) = window.outer_position() else {
        return;
    };
    #[cfg(target_os = "linux")]
    let (size, pos) = {
        let sf = window.scale_factor().unwrap_or(1.0);
        (size.to_logical::<u32>(sf), pos.to_logical::<i32>(sf))
    };
    if size.width < 400 || size.height < 300 {
        return;
    }
    if let Some(state) = window.try_state::<AppState>() {
        if let Ok(mut guard) = state.last_normal_bounds.lock() {
            *guard = Some(WindowBounds {
                x: pos.x,
                y: pos.y,
                width: size.width,
                height: size.height,
                maximized: false,
            });
        }
    }
}

pub(crate) fn save_window_bounds(window: &tauri::Window) {
    let Some(state) = window.try_state::<AppState>() else {
        return;
    };
    let minimized = window.is_minimized().unwrap_or(false);
    let maximized = window.is_maximized().unwrap_or(false);

    // Refresh normal bounds right before close if currently in normal window state.
    if !minimized && !maximized {
        track_normal_bounds(window);
    }

    let bounds_to_save = state
        .last_normal_bounds
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .map(|mut b| {
            b.maximized = maximized;
            b
        });

    let Some(bounds) = bounds_to_save else {
        return;
    };

    if let Ok(store) = state.store.lock() {
        if let Ok(mut settings) = store.load_settings() {
            settings.window_bounds = Some(bounds);
            let _ = store.save_settings(&settings);
        }
    };
}

pub(crate) fn save_main_window_bounds_from_app(app: &tauri::AppHandle) {
    if let Some(win) = app.get_window("main") {
        save_window_bounds(&win);
    }
}

fn main() {
    let data_dir = default_data_dir();
    apply_startup_gpu_setting(&data_dir);

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tray::show_main_window(app);
        }))
        .setup(move |app| {
            let state = tauri::async_runtime::block_on(AppState::initialize(data_dir.clone()))
                .map_err(|e| std::io::Error::other(format!("AppState init failed: {e}")))?;

            let app_handle_sabr = app.handle().clone();
            state
                .proxy
                .set_backoff_callback(std::sync::Arc::new(move |video_id, remaining_ms| {
                    let _ = app_handle_sabr.emit(
                        "sabr-backoff",
                        serde_json::json!({
                            "video_id": video_id,
                            "remaining_ms": remaining_ms,
                        }),
                    );
                }));

            restore_window_bounds(app, &state);
            app.manage(state);
            let _ = tray::setup_tray(app.handle());
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" {
                match event {
                    WindowEvent::Resized(_) => {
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
                        } else {
                            track_normal_bounds(window);
                        }
                    }
                    WindowEvent::Moved(_) => {
                        track_normal_bounds(window);
                    }
                    WindowEvent::CloseRequested { .. } => {
                        save_window_bounds(window);
                    }
                    _ => {}
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_system_memory_info,
            commands::get_settings,
            commands::save_settings,
            commands::list_subscriptions,
            commands::subscribe_channel,
            commands::unsubscribe_channel,
            commands::update_subscription_tags,
            commands::backfill_channel_avatars,
            commands::refresh_subscriptions,
            commands::search_videos,
            commands::search_suggestions,
            commands::get_channel,
            commands::get_channel_home,
            commands::get_channel_about,
            commands::get_playlist,
            commands::prepare_watch,
            commands::list_history,
            commands::list_age_restricted_videos,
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
            commands::check_ffmpeg,
            commands::install_ffmpeg,
            commands::pick_download_folder_dialog,
            commands::pick_ffmpeg_binary_dialog,
            commands::get_download_options,
            commands::start_download,
            commands::list_downloads,
            commands::cancel_download,
            commands::clear_finished_downloads,
            commands::open_downloaded_path,
        ])
        .run(tauri::generate_context!())
        .expect("error while running OpenTube");
}
