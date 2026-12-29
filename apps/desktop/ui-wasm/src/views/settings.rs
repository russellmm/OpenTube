//! Complete Settings view covering every panel and every field in `AppSettings`:
//! General, Theme, Player, Subscription, Distraction Free, Privacy, SponsorBlock,
//! YouTube Account, Data Migration & Backup, and About.

use std::cell::RefCell;

use wasm_bindgen_futures::spawn_local;

use ot_domain::{
    AppSettings, DefaultViewingMode, DownloadMode, DvrCacheMode, FfmpegStatus, LandingPage,
    ScreenshotMode, SponsorCategorySetting, VideoFormatPreference, VideoViewType,
    WatchedProgressSavingMode,
};

use crate::components::show_shortcuts_modal;
use crate::dom;
use crate::fmt::{escape_html, parse_sponsor_action, sponsor_action_str};
use crate::state::{apply_appearance, update_account_pill, AppStore};
use crate::tauri_ipc::{self, SystemMemoryInfo};
use crate::views::subscriptions::{handle_import_file, handle_import_freetube};

thread_local! {
    static CACHED_SYS_MEM: RefCell<Option<SystemMemoryInfo>> = const { RefCell::new(None) };
}

const ACCENT_COLORS: &[&str] = &[
    "Red", "Pink", "Purple", "Indigo", "Blue", "Cyan", "Teal", "Green", "Amber", "Orange",
];

const SB_COLORS: &[&str] = &[
    "Green", "Yellow", "Pink", "Cyan", "Blue", "Indigo", "Orange", "Purple", "Red", "White",
];

pub async fn render(store: &AppStore) {
    if let Ok(settings) = tauri_ipc::get_settings().await {
        apply_appearance(&settings);
        store.borrow_mut().settings = settings;
    }
    if let Ok(acc) = tauri_ipc::account_status().await {
        update_account_pill(&acc);
        store.borrow_mut().account = acc;
    }
    if let Ok(ff) = tauri_ipc::check_ffmpeg().await {
        store.borrow_mut().ffmpeg = ff;
    }
    let mem_info = tauri_ipc::get_system_memory_info().await;
    CACHED_SYS_MEM.with(|cell| *cell.borrow_mut() = mem_info);

    paint_settings(store);
}

pub fn refresh_ffmpeg_status_if_visible(store: &AppStore, status: &FfmpegStatus) {
    let is_dl_settings = {
        let st = store.borrow();
        st.route == crate::state::Route::Settings && st.settings_tab == "downloads"
    };
    if is_dl_settings {
        if let Some(el) = dom::by_id("settings-ffmpeg-status") {
            el.set_inner_html(&render_settings_ffmpeg_status(status));
        }
    }
}

fn save_settings_mut<F>(store: &AppStore, mutate: F)
where
    F: FnOnce(&mut AppSettings) + 'static,
{
    let mut next = store.borrow().settings.clone();
    mutate(&mut next);
    let st = store.clone();
    spawn_local(async move {
        match tauri_ipc::save_settings(&next).await {
            Ok(saved) => {
                apply_appearance(&saved);
                st.borrow_mut().settings = saved;
                dom::toast("Settings saved.");
            }
            Err(e) => dom::toast(&format!("Failed to save settings: {e}")),
        }
    });
}

fn paint_settings(store: &AppStore) {
    let (s, acc, ff, active_tab) = {
        let st = store.borrow();
        (
            st.settings.clone(),
            st.account.clone(),
            st.ffmpeg.clone(),
            st.settings_tab.clone(),
        )
    };

    let tabs = [
        ("general", "General"),
        ("theme", "Theme"),
        ("player", "Player"),
        ("downloads", "Downloads"),
        ("subscription", "Subscription"),
        ("distraction", "Distraction Free"),
        ("privacy", "Privacy"),
        ("sponsorblock", "SponsorBlock"),
        ("account", "YouTube Account"),
        ("data", "Data & Backup"),
        ("about", "About"),
    ];

    let tab_bar: String = tabs
        .iter()
        .map(|(id, label)| {
            format!(
                "<button type=\"button\" class=\"settings-tab{}\" data-stab=\"{id}\">{label}</button>",
                if active_tab == *id { " active" } else { "" }
            )
        })
        .collect();

    let panel_html = match active_tab.as_str() {
        "theme" => render_theme_panel(&s),
        "player" => render_player_panel(&s),
        "downloads" => render_downloads_panel(&s, &ff),
        "subscription" => render_subscription_panel(&s),
        "distraction" => render_distraction_panel(&s),
        "privacy" => render_privacy_panel(&s),
        "sponsorblock" => render_sponsorblock_panel(&s),
        "account" => render_account_panel(&s, &acc),
        "data" => render_data_panel(),
        "about" => render_about_panel(),
        _ => render_general_panel(&s),
    };

    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div class="view-header"><h1>Settings</h1></div>
<div class="settings-layout">
  <div id="settings-tabs" class="settings-tabs">{tab_bar}</div>
  <div class="settings-grid">{panel_html}</div>
</div>"#
    ));

    if let Some(tabs_el) = dom::by_id("settings-tabs") {
        for btn in dom::query_all(&tabs_el, "[data-stab]") {
            let st = store.clone();
            let btn_c = btn.clone();
            dom::on_click(&btn, move |_| {
                if let Some(id) = btn_c.get_attribute("data-stab") {
                    st.borrow_mut().settings_tab = id;
                    paint_settings(&st);
                }
            });
        }
    }

    match active_tab.as_str() {
        "theme" => bind_theme_panel(store),
        "player" => bind_player_panel(store),
        "downloads" => bind_downloads_panel(store),
        "subscription" => bind_subscription_panel(store),
        "distraction" => bind_distraction_panel(store),
        "privacy" => bind_privacy_panel(store),
        "sponsorblock" => bind_sponsorblock_panel(store),
        "account" => bind_account_panel(store),
        "data" => bind_data_panel(store),
        "about" => bind_about_panel(),
        _ => bind_general_panel(store),
    }
}

// =============================================================================
// 1. General Settings (kept in full minus Invidious)
// =============================================================================

fn render_general_panel(s: &AppSettings) -> String {
    let landing_opts = [
        (LandingPage::Subscriptions, "subscriptions", "Subscriptions"),
        (LandingPage::SubscribedChannels, "subscribed_channels", "Subscribed Channels"),
        (LandingPage::UserPlaylists, "user_playlists", "Playlists"),
        (LandingPage::History, "history", "History"),
        (LandingPage::Settings, "settings", "Settings"),
    ]
    .iter()
    .map(|(v, val, lbl)| {
        format!(
            "<option value=\"{val}\" {}>{lbl}</option>",
            if s.landing_page == *v { "selected" } else { "" }
        )
    })
    .collect::<String>();

    let thumb_opts = [
        ("", "Default (Creator Thumbnail)"),
        ("start", "Beginning of Video"),
        ("middle", "Middle of Video"),
        ("end", "End of Video"),
    ]
    .iter()
    .map(|(val, lbl)| {
        format!(
            "<option value=\"{val}\" {}>{lbl}</option>",
            if s.thumbnail_preference == *val { "selected" } else { "" }
        )
    })
    .collect::<String>();

    let ext_opts = [
        ("", "Do Nothing"),
        ("openLinkAfterPrompt", "Ask Before Opening"),
        ("openLinkDirectly", "Open Directly in Default Browser"),
    ]
    .iter()
    .map(|(val, lbl)| {
        format!(
            "<option value=\"{val}\" {}>{lbl}</option>",
            if s.external_link_handling == *val { "selected" } else { "" }
        )
    })
    .collect::<String>();

    format!(
        r#"<section class="card">
  <h2>General</h2>
  <div class="setting-row">
    <label for="sel-landing">Landing Page</label>
    <select id="sel-landing">{landing_opts}</select>
  </div>
  <div class="setting-row">
    <label for="sel-list-type">Video View Type</label>
    <select id="sel-list-type">
      <option value="grid" {g_sel}>Grid</option>
      <option value="list" {l_sel}>List</option>
    </select>
  </div>
  <div class="setting-row">
    <label for="sel-thumb-pref">Thumbnail Preference</label>
    <select id="sel-thumb-pref">{thumb_opts}</select>
  </div>
  <div class="setting-row">
    <label for="chk-blur-thumbs">Blur Thumbnails</label>
    <input id="chk-blur-thumbs" type="checkbox" {blur} />
  </div>
  <div class="setting-row">
    <label for="chk-suggestions">Enable Search Suggestions</label>
    <input id="chk-suggestions" type="checkbox" {sugg} />
  </div>
  <div class="setting-row">
    <label for="chk-tray">Hide to Tray on Minimize</label>
    <input id="chk-tray" type="checkbox" {tray} />
  </div>
  <div class="setting-row">
    <label for="chk-hwaccel">Disable Hardware Acceleration (takes effect on restart)</label>
    <input id="chk-hwaccel" type="checkbox" {hw} />
  </div>
  <div class="setting-row">
    <label for="sel-ext-links">External Link Handling</label>
    <select id="sel-ext-links">{ext_opts}</select>
  </div>
  <div class="setting-row">
    <label for="chk-deep-links">Open Deep Links in New Window</label>
    <input id="chk-deep-links" type="checkbox" {deep} />
  </div>
  <div class="setting-row">
    <label for="chk-autoload">Auto-Load More Paginated Items</label>
    <input id="chk-autoload" type="checkbox" {autoload} />
  </div>
  <div class="setting-row">
    <label for="chk-updates">Check for Updates</label>
    <input id="chk-updates" type="checkbox" {upd} />
  </div>
</section>"#,
        g_sel = if s.list_type == VideoViewType::Grid { "selected" } else { "" },
        l_sel = if s.list_type == VideoViewType::List { "selected" } else { "" },
        blur = chk(s.blur_thumbnails),
        sugg = chk(s.enable_search_suggestions),
        tray = chk(s.hide_to_tray_on_minimize),
        hw = chk(s.disable_hardware_acceleration),
        deep = chk(s.open_deep_links_in_new_window),
        autoload = chk(s.general_auto_load_more_paginated_items),
        upd = chk(s.check_for_updates),
    )
}

fn bind_general_panel(store: &AppStore) {
    let st = store.clone();
    dom::on_change_id("sel-landing", move |_| {
        if let Some(sel) = dom::by_id_select("sel-landing") {
            let val = match sel.value().as_str() {
                "subscribed_channels" => LandingPage::SubscribedChannels,
                "user_playlists" => LandingPage::UserPlaylists,
                "history" => LandingPage::History,
                "settings" => LandingPage::Settings,
                _ => LandingPage::Subscriptions,
            };
            save_settings_mut(&st, move |s| s.landing_page = val);
        }
    });

    let st = store.clone();
    dom::on_change_id("sel-list-type", move |_| {
        if let Some(sel) = dom::by_id_select("sel-list-type") {
            let val = if sel.value() == "list" {
                VideoViewType::List
            } else {
                VideoViewType::Grid
            };
            save_settings_mut(&st, move |s| s.list_type = val);
        }
    });

    let st = store.clone();
    dom::on_change_id("sel-thumb-pref", move |_| {
        if let Some(sel) = dom::by_id_select("sel-thumb-pref") {
            let v = sel.value();
            save_settings_mut(&st, move |s| s.thumbnail_preference = v);
        }
    });

    bind_checkbox(store, "chk-blur-thumbs", |s, v| s.blur_thumbnails = v);
    bind_checkbox(store, "chk-suggestions", |s, v| s.enable_search_suggestions = v);
    bind_checkbox(store, "chk-tray", |s, v| s.hide_to_tray_on_minimize = v);
    bind_checkbox(store, "chk-hwaccel", |s, v| s.disable_hardware_acceleration = v);

    let st = store.clone();
    dom::on_change_id("sel-ext-links", move |_| {
        if let Some(sel) = dom::by_id_select("sel-ext-links") {
            let v = sel.value();
            save_settings_mut(&st, move |s| s.external_link_handling = v);
        }
    });

    bind_checkbox(store, "chk-deep-links", |s, v| s.open_deep_links_in_new_window = v);
    bind_checkbox(store, "chk-autoload", |s, v| {
        s.general_auto_load_more_paginated_items = v
    });
    bind_checkbox(store, "chk-updates", |s, v| s.check_for_updates = v);
}

// =============================================================================
// 2. Theme Settings
// =============================================================================

fn render_theme_panel(s: &AppSettings) -> String {
    let base_opts: String = ["system", "dark", "light", "black", "nordic", "dracula"]
        .iter()
        .map(|t| {
            format!(
                "<option value=\"{t}\" {}>{t}</option>",
                if s.base_theme == *t { "selected" } else { "" }
            )
        })
        .collect();
    let main_opts: String = ACCENT_COLORS
        .iter()
        .map(|c| {
            format!(
                "<option value=\"{c}\" {}>{c}</option>",
                if s.main_color == *c { "selected" } else { "" }
            )
        })
        .collect();
    let sec_opts: String = ACCENT_COLORS
        .iter()
        .map(|c| {
            format!(
                "<option value=\"{c}\" {}>{c}</option>",
                if s.sec_color == *c { "selected" } else { "" }
            )
        })
        .collect();

    format!(
        r#"<section class="card">
  <h2>Theme &amp; Layout</h2>
  <div class="setting-row">
    <label for="sel-theme">Base Theme</label>
    <select id="sel-theme">{base_opts}</select>
  </div>
  <div class="setting-row">
    <label for="sel-main-color">Main Accent Color</label>
    <select id="sel-main-color">{main_opts}</select>
  </div>
  <div class="setting-row">
    <label for="sel-sec-color">Secondary Accent Color</label>
    <select id="sel-sec-color">{sec_opts}</select>
  </div>
  <div class="setting-row">
    <label for="rng-ui-scale">UI Scale: <strong id="lbl-ui-scale">{scale}%</strong></label>
    <div class="slider-control">
      <input id="rng-ui-scale" type="range" min="50" max="200" step="5" value="{scale}" />
    </div>
  </div>
  <div class="setting-row">
    <label for="chk-expand-sb">Expand Sidebar by Default</label>
    <input id="chk-expand-sb" type="checkbox" {exp} />
  </div>
  <div class="setting-row">
    <label for="chk-hide-sb-lbl">Hide Sidebar Labels (Compact Icon Rail)</label>
    <input id="chk-hide-sb-lbl" type="checkbox" {hide} />
  </div>
</section>"#,
        scale = s.ui_scale.clamp(50, 200),
        exp = chk(s.expand_side_bar),
        hide = chk(s.hide_labels_side_bar),
    )
}

fn bind_theme_panel(store: &AppStore) {
    let st = store.clone();
    dom::on_change_id("sel-theme", move |_| {
        if let Some(sel) = dom::by_id_select("sel-theme") {
            let v = sel.value();
            save_settings_mut(&st, move |s| s.base_theme = v);
        }
    });
    let st = store.clone();
    dom::on_change_id("sel-main-color", move |_| {
        if let Some(sel) = dom::by_id_select("sel-main-color") {
            let v = sel.value();
            save_settings_mut(&st, move |s| s.main_color = v);
        }
    });
    let st = store.clone();
    dom::on_change_id("sel-sec-color", move |_| {
        if let Some(sel) = dom::by_id_select("sel-sec-color") {
            let v = sel.value();
            save_settings_mut(&st, move |s| s.sec_color = v);
        }
    });
    dom::on_input_id("rng-ui-scale", |_| {
        if let (Some(inp), Some(lbl)) = (dom::by_id_input("rng-ui-scale"), dom::by_id("lbl-ui-scale"))
        {
            lbl.set_text_content(Some(&format!("{}%", inp.value())));
        }
    });
    let st = store.clone();
    dom::on_change_id("rng-ui-scale", move |_| {
        if let Some(inp) = dom::by_id_input("rng-ui-scale") {
            let val = inp.value().parse::<u16>().unwrap_or(100);
            save_settings_mut(&st, move |s| s.ui_scale = val);
        }
    });
    bind_checkbox(store, "chk-expand-sb", |s, v| s.expand_side_bar = v);
    bind_checkbox(store, "chk-hide-sb-lbl", |s, v| s.hide_labels_side_bar = v);
}

// =============================================================================
// 3. Player Settings
// =============================================================================

fn render_player_panel(s: &AppSettings) -> String {
    let speed_opts: String = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0]
        .iter()
        .map(|r| {
            format!(
                "<option value=\"{r}\" {}>{r}x</option>",
                if (s.default_playback - r).abs() < 0.01 { "selected" } else { "" }
            )
        })
        .collect();
    let qual_opts: String = ["auto", "2160", "1440", "1080", "720", "480", "360"]
        .iter()
        .map(|q| {
            let lbl = if *q == "auto" {
                "Auto (ABR)".to_string()
            } else {
                format!("{q}p")
            };
            format!(
                "<option value=\"{q}\" {}>{lbl}</option>",
                if s.default_quality == *q { "selected" } else { "" }
            )
        })
        .collect();
    let vol_pct = (s.default_volume * 100.0).round() as u32;
    let mem_info = CACHED_SYS_MEM.with(|cell| cell.borrow().clone());
    let auto_lbl = match &mem_info {
        Some(m) => format!(
            "Auto (50% of Free RAM: {:.1} GB / 16 GB Disk)",
            m.auto_ram_dvr_mb as f64 / 1024.0
        ),
        None => "Auto (50% of Free RAM / 16 GB Disk)".to_string(),
    };
    let mem_banner = match &mem_info {
        Some(m) => format!(
            r#"<div class="video-meta" style="margin:0 0 10px">Detected System RAM: <strong>{:.1} GB free</strong> / {:.1} GB total &bull; Auto RAM budget: <strong>{:.1} GB</strong></div>"#,
            m.available_mb as f64 / 1024.0,
            m.total_mb as f64 / 1024.0,
            m.auto_ram_dvr_mb as f64 / 1024.0,
        ),
        None => String::new(),
    };
    let dvr_limit_opts: String = [
        (0u32, auto_lbl.as_str()),
        (2048, "2 GB"),
        (4096, "4 GB"),
        (8192, "8 GB"),
        (16384, "16 GB"),
        (32768, "32 GB"),
        (65536, "64 GB"),
    ]
    .iter()
    .map(|(mb, lbl)| {
        format!(
            "<option value=\"{mb}\" {}>{}</option>",
            if s.dvr_cache_limit_mb == *mb { "selected" } else { "" },
            escape_html(lbl)
        )
    })
    .collect();
    let dvr_ahead_opts: String = [
        (0u32, "Off (Reactive Only)"),
        (60, "1 minute"),
        (180, "3 minutes (Recommended)"),
        (300, "5 minutes"),
        (600, "10 minutes"),
        (1800, "30 minutes"),
        (86400, "Full Video (Entire Stream)"),
    ]
    .iter()
    .map(|(secs, lbl)| {
        format!(
            "<option value=\"{secs}\" {}>{lbl}</option>",
            if s.dvr_readahead_seconds == *secs { "selected" } else { "" }
        )
    })
    .collect();

    format!(
        r#"<section class="card">
  <h2>Player</h2>
  <div class="setting-row">
    <label for="chk-autoplay">Autoplay Videos</label>
    <input id="chk-autoplay" type="checkbox" {auto} />
  </div>
  <div class="setting-row">
    <label for="rng-def-vol">Default Volume: <strong id="lbl-def-vol">{vol_pct}%</strong></label>
    <div class="slider-control">
      <input id="rng-def-vol" type="range" min="0" max="100" step="5" value="{vol_pct}" />
    </div>
  </div>
  <div class="setting-row">
    <label for="sel-default-speed">Default Playback Rate</label>
    <select id="sel-default-speed">{speed_opts}</select>
  </div>
  <div class="setting-row">
    <label for="sel-default-quality">Default Video Quality</label>
    <select id="sel-default-quality">{qual_opts}</select>
  </div>
  <div class="setting-row">
    <label for="sel-default-fmt">Default Video Format</label>
    <select id="sel-default-fmt">
      <option value="dash" {f_dash}>DASH (Adaptive up to 4K)</option>
      <option value="legacy" {f_leg}>Legacy (Muxed Stream)</option>
      <option value="audio" {f_aud}>Audio Only</option>
    </select>
  </div>
  <div class="setting-row">
    <label for="sel-view-mode">Default Viewing Mode</label>
    <select id="sel-view-mode">
      <option value="default" {vm_def}>Default</option>
      <option value="fullwindow" {vm_fw}>Theater (Full Window)</option>
      <option value="fullscreen" {vm_fs}>Fullscreen</option>
    </select>
  </div>
  <div class="setting-row">
    <label for="inp-skip-int">Arrow Key Skip Interval (seconds)</label>
    <input id="inp-skip-int" type="number" min="1" max="60" value="{skip}" style="width:90px" />
  </div>
  <div class="setting-row">
    <label for="chk-def-subs">Enable Captions / Subtitles by Default</label>
    <input id="chk-def-subs" type="checkbox" {subs} />
  </div>
</section>
<section class="card">
  <h2>DVR Look-Ahead Buffer</h2>
  <p class="video-meta" style="margin:0 0 8px">Pre-fetches upcoming segments ahead of playback and retains watched sections so 4K/60fps playback and scrubbing never stall. Takes effect on the next video opened (or Reload).</p>
  {mem_banner}
  <div class="setting-row">
    <label for="sel-dvr-mode">DVR Storage Location</label>
    <select id="sel-dvr-mode">
      <option value="ram" {dvr_ram}>RAM (In-Memory — zero disk writes, fastest scrubbing)</option>
      <option value="disk" {dvr_disk}>Disk (Temporary .dvr file — low RAM usage)</option>
    </select>
  </div>
  <div class="setting-row">
    <label for="sel-dvr-limit">Maximum DVR Buffer Size (per video)</label>
    <select id="sel-dvr-limit">{dvr_limit_opts}</select>
  </div>
  <div class="setting-row">
    <label for="sel-dvr-ahead">Proactive Look-Ahead Window</label>
    <select id="sel-dvr-ahead">{dvr_ahead_opts}</select>
  </div>
</section>
<section class="card">
  <h2>Screenshots</h2>
  <div class="setting-row">
    <label for="chk-enable-ss">Enable Screenshot Button in Player</label>
    <input id="chk-enable-ss" type="checkbox" {ss_en} />
  </div>
  <div class="setting-row">
    <label for="sel-ss-mode">Screenshot Mode</label>
    <select id="sel-ss-mode">
      <option value="prompt_folder" {sm_p}>Ask Where to Save</option>
      <option value="default_folder" {sm_d}>Save Directly to Folder</option>
      <option value="clipboard" {sm_c}>Copy to Clipboard</option>
    </select>
  </div>
  <div class="setting-row">
    <label for="sel-ss-fmt">Image Format</label>
    <select id="sel-ss-fmt">
      <option value="png" {sf_png}>PNG</option>
      <option value="jpg" {sf_jpg}>JPEG</option>
      <option value="webp" {sf_webp}>WebP</option>
    </select>
  </div>
  <div class="setting-row">
    <label for="rng-ss-qual">Image Quality (JPEG/WebP): <strong id="lbl-ss-qual">{ss_q}%</strong></label>
    <div class="slider-control">
      <input id="rng-ss-qual" type="range" min="10" max="100" step="5" value="{ss_q}" />
    </div>
  </div>
  <div class="setting-row">
    <label>Default Screenshot Folder: <code id="lbl-ss-folder">{ss_dir}</code></label>
    <button type="button" id="btn-pick-ss-folder" class="btn">Choose Folder</button>
  </div>
  <div class="setting-row">
    <label for="inp-ss-pattern">Filename Pattern (%Y %M %D %H %N %S %I %T)</label>
    <input id="inp-ss-pattern" type="text" value="{ss_pat}" style="width:220px" />
  </div>
</section>"#,
        auto = chk(s.autoplay_videos),
        f_dash = sel_eq(s.default_video_format == VideoFormatPreference::Dash),
        f_leg = sel_eq(s.default_video_format == VideoFormatPreference::Legacy),
        f_aud = sel_eq(s.default_video_format == VideoFormatPreference::Audio),
        vm_def = sel_eq(s.default_viewing_mode == DefaultViewingMode::Default),
        vm_fw = sel_eq(s.default_viewing_mode == DefaultViewingMode::Fullwindow),
        vm_fs = sel_eq(s.default_viewing_mode == DefaultViewingMode::Fullscreen),
        skip = s.default_skip_interval,
        subs = chk(s.enable_subtitles_by_default),
        dvr_ram = sel_eq(s.dvr_cache_mode == DvrCacheMode::Ram),
        dvr_disk = sel_eq(s.dvr_cache_mode == DvrCacheMode::Disk),
        ss_en = chk(s.enable_screenshot),
        sm_p = sel_eq(s.screenshot_mode == ScreenshotMode::PromptFolder),
        sm_d = sel_eq(s.screenshot_mode == ScreenshotMode::DefaultFolder),
        sm_c = sel_eq(s.screenshot_mode == ScreenshotMode::Clipboard),
        sf_png = sel_eq(s.screenshot_format == "png"),
        sf_jpg = sel_eq(s.screenshot_format == "jpg" || s.screenshot_format == "jpeg"),
        sf_webp = sel_eq(s.screenshot_format == "webp"),
        ss_q = s.screenshot_quality,
        ss_dir = if s.screenshot_folder_path.is_empty() {
            "(Not set)".to_string()
        } else {
            escape_html(&s.screenshot_folder_path)
        },
        ss_pat = escape_html(&s.screenshot_filename_pattern),
    )
}

fn bind_player_panel(store: &AppStore) {
    bind_checkbox(store, "chk-autoplay", |s, v| s.autoplay_videos = v);
    dom::on_input_id("rng-def-vol", |_| {
        if let (Some(i), Some(l)) = (dom::by_id_input("rng-def-vol"), dom::by_id("lbl-def-vol")) {
            l.set_text_content(Some(&format!("{}%", i.value())));
        }
    });
    let st = store.clone();
    dom::on_change_id("rng-def-vol", move |_| {
        if let Some(i) = dom::by_id_input("rng-def-vol") {
            let v = i.value().parse::<f64>().unwrap_or(100.0) / 100.0;
            save_settings_mut(&st, move |s| s.default_volume = v);
        }
    });
    let st = store.clone();
    dom::on_change_id("sel-default-speed", move |_| {
        if let Some(sel) = dom::by_id_select("sel-default-speed") {
            let v = sel.value().parse::<f64>().unwrap_or(1.0);
            save_settings_mut(&st, move |s| s.default_playback = v);
        }
    });
    let st = store.clone();
    dom::on_change_id("sel-default-quality", move |_| {
        if let Some(sel) = dom::by_id_select("sel-default-quality") {
            let v = sel.value();
            save_settings_mut(&st, move |s| s.default_quality = v);
        }
    });
    let st = store.clone();
    dom::on_change_id("sel-default-fmt", move |_| {
        if let Some(sel) = dom::by_id_select("sel-default-fmt") {
            let v = match sel.value().as_str() {
                "legacy" => VideoFormatPreference::Legacy,
                "audio" => VideoFormatPreference::Audio,
                _ => VideoFormatPreference::Dash,
            };
            save_settings_mut(&st, move |s| s.default_video_format = v);
        }
    });
    let st = store.clone();
    dom::on_change_id("sel-view-mode", move |_| {
        if let Some(sel) = dom::by_id_select("sel-view-mode") {
            let v = match sel.value().as_str() {
                "fullwindow" => DefaultViewingMode::Fullwindow,
                "fullscreen" => DefaultViewingMode::Fullscreen,
                _ => DefaultViewingMode::Default,
            };
            save_settings_mut(&st, move |s| s.default_viewing_mode = v);
        }
    });
    let st = store.clone();
    dom::on_change_id("inp-skip-int", move |_| {
        if let Some(i) = dom::by_id_input("inp-skip-int") {
            let v = i.value().parse::<u32>().unwrap_or(5).clamp(1, 60);
            save_settings_mut(&st, move |s| s.default_skip_interval = v);
        }
    });
    bind_checkbox(store, "chk-def-subs", |s, v| s.enable_subtitles_by_default = v);
    let st = store.clone();
    dom::on_change_id("sel-dvr-mode", move |_| {
        if let Some(sel) = dom::by_id_select("sel-dvr-mode") {
            let mode = match sel.value().as_str() {
                "ram" => DvrCacheMode::Ram,
                _ => DvrCacheMode::Disk,
            };
            save_settings_mut(&st, move |s| s.dvr_cache_mode = mode);
        }
    });
    let st = store.clone();
    dom::on_change_id("sel-dvr-limit", move |_| {
        if let Some(sel) = dom::by_id_select("sel-dvr-limit") {
            let parsed = sel.value().parse::<u32>().unwrap_or(0);
            let mb = if parsed == 0 {
                0
            } else {
                parsed.clamp(512, 65_536)
            };
            save_settings_mut(&st, move |s| s.dvr_cache_limit_mb = mb);
        }
    });
    let st = store.clone();
    dom::on_change_id("sel-dvr-ahead", move |_| {
        if let Some(sel) = dom::by_id_select("sel-dvr-ahead") {
            let secs = sel.value().parse::<u32>().unwrap_or(180).min(86_400);
            save_settings_mut(&st, move |s| s.dvr_readahead_seconds = secs);
        }
    });
    bind_checkbox(store, "chk-enable-ss", |s, v| s.enable_screenshot = v);

    let st = store.clone();
    dom::on_change_id("sel-ss-mode", move |_| {
        if let Some(sel) = dom::by_id_select("sel-ss-mode") {
            let v = match sel.value().as_str() {
                "default_folder" => ScreenshotMode::DefaultFolder,
                "clipboard" => ScreenshotMode::Clipboard,
                _ => ScreenshotMode::PromptFolder,
            };
            save_settings_mut(&st, move |s| s.screenshot_mode = v);
        }
    });
    let st = store.clone();
    dom::on_change_id("sel-ss-fmt", move |_| {
        if let Some(sel) = dom::by_id_select("sel-ss-fmt") {
            let v = sel.value();
            save_settings_mut(&st, move |s| s.screenshot_format = v);
        }
    });
    dom::on_input_id("rng-ss-qual", |_| {
        if let (Some(i), Some(l)) = (dom::by_id_input("rng-ss-qual"), dom::by_id("lbl-ss-qual")) {
            l.set_text_content(Some(&format!("{}%", i.value())));
        }
    });
    let st = store.clone();
    dom::on_change_id("rng-ss-qual", move |_| {
        if let Some(i) = dom::by_id_input("rng-ss-qual") {
            let v = i.value().parse::<u8>().unwrap_or(95);
            save_settings_mut(&st, move |s| s.screenshot_quality = v);
        }
    });
    let st = store.clone();
    dom::on_click_id("btn-pick-ss-folder", move |_| {
        let st_in = st.clone();
        spawn_local(async move {
            if let Ok(Some(folder)) = tauri_ipc::pick_screenshot_folder_dialog().await {
                if let Some(lbl) = dom::by_id("lbl-ss-folder") {
                    lbl.set_text_content(Some(&folder));
                }
                save_settings_mut(&st_in, move |s| s.screenshot_folder_path = folder);
            }
        });
    });
    let st = store.clone();
    dom::on_change_id("inp-ss-pattern", move |_| {
        if let Some(i) = dom::by_id_input("inp-ss-pattern") {
            let v = i.value();
            save_settings_mut(&st, move |s| s.screenshot_filename_pattern = v);
        }
    });
}

// =============================================================================
// 4. Subscription Settings
// =============================================================================

fn render_subscription_panel(s: &AppSettings) -> String {
    let lim = s.only_show_latest_from_channel_number.clamp(1, 15);
    format!(
        r#"<section class="card">
  <h2>Subscription</h2>
  <div class="setting-row">
    <label for="chk-refresh-startup">Refresh Subscriptions Feed Automatically on Startup</label>
    <input id="chk-refresh-startup" type="checkbox" {rs} />
  </div>
  <div class="setting-row">
    <label for="chk-fetch-auto">Fetch Feed Automatically (for uncached channels)</label>
    <input id="chk-fetch-auto" type="checkbox" {fa} />
  </div>
  <div class="setting-row">
    <label for="chk-use-rss">Fetch Feeds from RSS</label>
    <input id="chk-use-rss" type="checkbox" {rss} />
  </div>
  <div class="setting-row">
    <label for="chk-confirm-unsub">Confirm Before Unsubscribing</label>
    <input id="chk-confirm-unsub" type="checkbox" {unsub} />
  </div>
  <div class="setting-row">
    <label for="chk-limit-per-channel">Limit the number of videos displayed for each channel</label>
    <input id="chk-limit-per-channel" type="checkbox" {lim_chk} />
  </div>
  <div id="row-limit-slider" class="setting-row {lim_hid}">
    <label for="rng-limit-per-channel">To: <strong id="lbl-limit-per-channel">{lim}</strong></label>
    <div class="slider-control">
      <input id="rng-limit-per-channel" type="range" min="1" max="15" step="1" value="{lim}" />
    </div>
  </div>
</section>"#,
        rs = chk(s.refresh_feed_on_startup),
        fa = chk(s.fetch_subscriptions_automatically),
        rss = chk(s.use_rss_feeds),
        unsub = chk(s.unsubscription_popup_status),
        lim_chk = chk(s.only_show_latest_from_channel),
        lim_hid = if s.only_show_latest_from_channel { "" } else { "hidden" },
    )
}

fn bind_subscription_panel(store: &AppStore) {
    bind_checkbox(store, "chk-refresh-startup", |s, v| {
        s.refresh_feed_on_startup = v
    });
    bind_checkbox(store, "chk-fetch-auto", |s, v| {
        s.fetch_subscriptions_automatically = v
    });
    bind_checkbox(store, "chk-use-rss", |s, v| s.use_rss_feeds = v);
    bind_checkbox(store, "chk-confirm-unsub", |s, v| {
        s.unsubscription_popup_status = v
    });

    let st = store.clone();
    dom::on_change_id("chk-limit-per-channel", move |_| {
        if let Some(inp) = dom::by_id_input("chk-limit-per-channel") {
            let checked = inp.checked();
            if let Some(row) = dom::by_id("row-limit-slider") {
                let _ = row.class_list().toggle_with_force("hidden", !checked);
            }
            save_settings_mut(&st, move |s| s.only_show_latest_from_channel = checked);
        }
    });

    dom::on_input_id("rng-limit-per-channel", |_| {
        if let (Some(i), Some(l)) = (
            dom::by_id_input("rng-limit-per-channel"),
            dom::by_id("lbl-limit-per-channel"),
        ) {
            l.set_text_content(Some(&i.value()));
        }
    });

    let st = store.clone();
    dom::on_change_id("rng-limit-per-channel", move |_| {
        if let Some(i) = dom::by_id_input("rng-limit-per-channel") {
            let n = i.value().parse::<u32>().unwrap_or(1).clamp(1, 15);
            save_settings_mut(&st, move |s| s.only_show_latest_from_channel_number = n);
        }
    });
}

// =============================================================================
// 5. Distraction Free Settings
// =============================================================================

fn render_distraction_panel(s: &AppSettings) -> String {
    let hidden_ch = escape_html(&s.channels_hidden.join("\n"));
    let forbidden = escape_html(&s.forbidden_titles.join("\n"));
    format!(
        r#"<section class="card">
  <h2>Distraction Free</h2>
  <div class="setting-row">
    <label for="chk-hide-views">Hide Video View Counts</label>
    <input id="chk-hide-views" type="checkbox" {views} />
  </div>
  <div class="setting-row">
    <label for="chk-hide-subs">Hide Channel Subscriber Counts</label>
    <input id="chk-hide-subs" type="checkbox" {subs} />
  </div>
  <div class="setting-row">
    <label for="chk-hide-likes">Hide Likes / Dislikes</label>
    <input id="chk-hide-likes" type="checkbox" {likes} />
  </div>
  <div class="setting-row">
    <label for="chk-hide-desc">Hide Video Description</label>
    <input id="chk-hide-desc" type="checkbox" {desc} />
  </div>
  <div class="setting-row">
    <label for="chk-hide-live">Hide Live Streams in Subscriptions Feed</label>
    <input id="chk-hide-live" type="checkbox" {live} />
  </div>
  <div class="setting-row">
    <label for="chk-hide-prem">Hide Upcoming Premieres (Not Yet Viewable)</label>
    <input id="chk-hide-prem" type="checkbox" {prem} />
  </div>
</section>
<section class="card">
  <h2>Hidden Channels &amp; Forbidden Titles</h2>
  <p class="video-meta">Enter one channel name/ID or keyword per line, then click Save Filters.</p>
  <div class="setting-block">
    <label for="txt-hidden-ch">Hidden Channels</label>
    <textarea id="txt-hidden-ch" rows="4" placeholder="UC... or Channel Name">{hidden_ch}</textarea>
  </div>
  <div class="setting-block" style="margin-top:12px">
    <label for="txt-forbidden">Forbidden Title Keywords</label>
    <textarea id="txt-forbidden" rows="4" placeholder="Clickbait keyword...">{forbidden}</textarea>
  </div>
  <div class="btn-row">
    <button type="button" id="btn-save-filters" class="btn-primary">Save Filters</button>
  </div>
</section>"#,
        views = chk(s.hide_video_views),
        subs = chk(s.hide_channel_subscriptions),
        likes = chk(s.hide_video_likes_and_dislikes),
        desc = chk(s.hide_video_description),
        live = chk(s.hide_live_streams),
        prem = chk(s.hide_upcoming_premieres),
    )
}

fn bind_distraction_panel(store: &AppStore) {
    bind_checkbox(store, "chk-hide-views", |s, v| s.hide_video_views = v);
    bind_checkbox(store, "chk-hide-subs", |s, v| s.hide_channel_subscriptions = v);
    bind_checkbox(store, "chk-hide-likes", |s, v| {
        s.hide_video_likes_and_dislikes = v
    });
    bind_checkbox(store, "chk-hide-desc", |s, v| s.hide_video_description = v);
    bind_checkbox(store, "chk-hide-live", |s, v| s.hide_live_streams = v);
    bind_checkbox(store, "chk-hide-prem", |s, v| s.hide_upcoming_premieres = v);

    let st = store.clone();
    dom::on_click_id("btn-save-filters", move |_| {
        let channels: Vec<String> = dom::by_id_textarea("txt-hidden-ch")
            .map(|t| {
                t.value()
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let titles: Vec<String> = dom::by_id_textarea("txt-forbidden")
            .map(|t| {
                t.value()
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        save_settings_mut(&st, move |s| {
            s.channels_hidden = channels;
            s.forbidden_titles = titles;
        });
    });
}

// =============================================================================
// 6. Privacy Settings
// =============================================================================

fn render_privacy_panel(s: &AppSettings) -> String {
    format!(
        r#"<section class="card">
  <h2>Privacy</h2>
  <div class="setting-row">
    <label for="chk-rem-hist">Remember Watch History Locally</label>
    <input id="chk-rem-hist" type="checkbox" {rh} />
  </div>
  <div class="setting-row">
    <label for="chk-rem-search">Remember Search History Locally</label>
    <input id="chk-rem-search" type="checkbox" {rs} />
  </div>
  <div class="setting-row">
    <label for="sel-prog-mode">Watched Progress Saving Mode</label>
    <select id="sel-prog-mode">
      <option value="auto" {pm_a}>Auto (every 5s)</option>
      <option value="semi_auto" {pm_s}>Semi-Auto (every 20s)</option>
      <option value="never" {pm_n}>Never</option>
    </select>
  </div>
  <div class="btn-row" style="margin-top:14px">
    <button type="button" id="btn-priv-clear-search" class="btn-danger">Clear Search History</button>
    <button type="button" id="btn-priv-clear-watch" class="btn-danger">Clear Watch History</button>
  </div>
</section>"#,
        rh = chk(s.remember_history),
        rs = chk(s.remember_search_history),
        pm_a = sel_eq(s.watched_progress_saving_mode == WatchedProgressSavingMode::Auto),
        pm_s = sel_eq(s.watched_progress_saving_mode == WatchedProgressSavingMode::SemiAuto),
        pm_n = sel_eq(s.watched_progress_saving_mode == WatchedProgressSavingMode::Never),
    )
}

fn bind_privacy_panel(store: &AppStore) {
    bind_checkbox(store, "chk-rem-hist", |s, v| s.remember_history = v);
    bind_checkbox(store, "chk-rem-search", |s, v| s.remember_search_history = v);

    let st = store.clone();
    dom::on_change_id("sel-prog-mode", move |_| {
        if let Some(sel) = dom::by_id_select("sel-prog-mode") {
            let v = match sel.value().as_str() {
                "semi_auto" => WatchedProgressSavingMode::SemiAuto,
                "never" => WatchedProgressSavingMode::Never,
                _ => WatchedProgressSavingMode::Auto,
            };
            save_settings_mut(&st, move |s| s.watched_progress_saving_mode = v);
        }
    });

    dom::on_click_id("btn-priv-clear-search", |_| {
        crate::components::show_confirm_modal(
            "Clear Search History",
            "Clear all local search history?",
            "Clear",
            true,
            || {
                spawn_local(async {
                    if tauri_ipc::clear_search_history().await.is_ok() {
                        dom::toast("Local search history cleared.");
                    }
                });
            },
        );
    });

    dom::on_click_id("btn-priv-clear-watch", |_| {
        crate::components::show_confirm_modal(
            "Clear Watch History",
            "Clear all local watch history?",
            "Clear",
            true,
            || {
                spawn_local(async {
                    if tauri_ipc::clear_history().await.is_ok() {
                        dom::toast("Local watch history cleared.");
                    }
                });
            },
        );
    });
}

// =============================================================================
// 7. SponsorBlock Settings
// =============================================================================

fn render_sb_cat_row(id: &str, label: &str, cfg: &SponsorCategorySetting) -> String {
    let act = sponsor_action_str(cfg.skip);
    let col_opts: String = SB_COLORS
        .iter()
        .map(|c| {
            format!(
                "<option value=\"{c}\" {}>{c}</option>",
                if cfg.color == *c { "selected" } else { "" }
            )
        })
        .collect();
    format!(
        r#"<div class="setting-row">
  <label>{label}</label>
  <div class="toolbar-group">
    <select id="sb-act-{id}">
      <option value="auto_skip" {a_skip}>Auto Skip</option>
      <option value="show_in_seek_bar" {a_bar}>Show in Seek Bar</option>
      <option value="do_nothing" {a_no}>Do Nothing</option>
    </select>
    <select id="sb-col-{id}">{col_opts}</select>
  </div>
</div>"#,
        a_skip = sel_eq(act == "auto_skip"),
        a_bar = sel_eq(act == "show_in_seek_bar"),
        a_no = sel_eq(act == "do_nothing"),
    )
}

fn render_sponsorblock_panel(s: &AppSettings) -> String {
    let cats = [
        render_sb_cat_row("sponsor", "Sponsor", &s.sponsor_block_sponsor),
        render_sb_cat_row("self_promo", "Unpaid / Self Promotion", &s.sponsor_block_self_promo),
        render_sb_cat_row("interaction", "Interaction Reminder", &s.sponsor_block_interaction),
        render_sb_cat_row("intro", "Intermission / Intro", &s.sponsor_block_intro),
        render_sb_cat_row("outro", "Endcards / Credits", &s.sponsor_block_outro),
        render_sb_cat_row("recap", "Preview / Recap", &s.sponsor_block_recap),
        render_sb_cat_row("music", "Music: Non-Music Section", &s.sponsor_block_music_off_topic),
        render_sb_cat_row("filler", "Filler Tangent", &s.sponsor_block_filler),
    ]
    .join("");
    let excluded = escape_html(&s.sponsor_block_excluded_channels.join("\n"));

    format!(
        r#"<section class="card">
  <h2>SponsorBlock</h2>
  <p class="video-meta">Uses privacy-preserving 4-character SHA-256 hash-prefix lookups — full video IDs are never sent to the server.</p>
  <div class="setting-row">
    <label for="chk-sb">Enable SponsorBlock</label>
    <input id="chk-sb" type="checkbox" {en} />
  </div>
  <div class="setting-row">
    <label for="chk-sb-toast">Show Toast When Segment Is Skipped</label>
    <input id="chk-sb-toast" type="checkbox" {toast} />
  </div>
  <div class="setting-row">
    <label for="inp-sb-url">SponsorBlock Server URL</label>
    <input id="inp-sb-url" type="text" value="{url}" style="width:260px" />
  </div>
</section>
<section class="card">
  <h2>Category Actions &amp; Colors</h2>
  {cats}
</section>
<section class="card">
  <h2>Excluded Channels</h2>
  <p class="video-meta">One channel ID or name per line (SponsorBlock will not skip segments on these channels).</p>
  <textarea id="txt-sb-excluded" rows="3" placeholder="UC... or Channel Name">{excluded}</textarea>
  <div class="btn-row">
    <button type="button" id="btn-save-sb-excl" class="btn-primary">Save Excluded Channels</button>
  </div>
</section>"#,
        en = chk(s.use_sponsor_block),
        toast = chk(s.sponsor_block_show_skipped_toast),
        url = escape_html(&s.sponsor_block_url),
    )
}

fn bind_sb_cat<F>(store: &AppStore, id: &'static str, mut get_mut: F)
where
    F: FnMut(&mut AppSettings) -> &mut SponsorCategorySetting + Copy + 'static,
{
    let act_id = format!("sb-act-{id}");
    let col_id = format!("sb-col-{id}");
    let st_a = store.clone();
    let act_id_c = act_id.clone();
    dom::on_change_id(&act_id, move |_| {
        if let Some(sel) = dom::by_id_select(&act_id_c) {
            let v = parse_sponsor_action(&sel.value());
            save_settings_mut(&st_a, move |s| get_mut(s).skip = v);
        }
    });
    let st_c = store.clone();
    let col_id_c = col_id.clone();
    dom::on_change_id(&col_id, move |_| {
        if let Some(sel) = dom::by_id_select(&col_id_c) {
            let v = sel.value();
            save_settings_mut(&st_c, move |s| get_mut(s).color = v);
        }
    });
}

fn bind_sponsorblock_panel(store: &AppStore) {
    bind_checkbox(store, "chk-sb", |s, v| s.use_sponsor_block = v);
    bind_checkbox(store, "chk-sb-toast", |s, v| {
        s.sponsor_block_show_skipped_toast = v
    });
    let st = store.clone();
    dom::on_change_id("inp-sb-url", move |_| {
        if let Some(i) = dom::by_id_input("inp-sb-url") {
            let v = i.value();
            save_settings_mut(&st, move |s| s.sponsor_block_url = v);
        }
    });

    bind_sb_cat(store, "sponsor", |s| &mut s.sponsor_block_sponsor);
    bind_sb_cat(store, "self_promo", |s| &mut s.sponsor_block_self_promo);
    bind_sb_cat(store, "interaction", |s| &mut s.sponsor_block_interaction);
    bind_sb_cat(store, "intro", |s| &mut s.sponsor_block_intro);
    bind_sb_cat(store, "outro", |s| &mut s.sponsor_block_outro);
    bind_sb_cat(store, "recap", |s| &mut s.sponsor_block_recap);
    bind_sb_cat(store, "music", |s| &mut s.sponsor_block_music_off_topic);
    bind_sb_cat(store, "filler", |s| &mut s.sponsor_block_filler);

    let st = store.clone();
    dom::on_click_id("btn-save-sb-excl", move |_| {
        let excluded: Vec<String> = dom::by_id_textarea("txt-sb-excluded")
            .map(|t| {
                t.value()
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        save_settings_mut(&st, move |s| s.sponsor_block_excluded_channels = excluded);
    });
}

// =============================================================================
// 8. YouTube Account Settings
// =============================================================================

fn render_account_panel(s: &AppSettings, acc: &ot_domain::AccountStatus) -> String {
    let status_txt = if acc.signed_in {
        if acc.enabled {
            "Signed in (Active)"
        } else {
            "Signed in (Paused)"
        }
    } else {
        "Not signed in"
    };
    let dis = if acc.signed_in { "" } else { "disabled" };

    format!(
        r#"<section class="card">
  <h2>YouTube Account (Optional)</h2>
  <p class="video-meta">
    Sign in through your real Chrome/Edge window (no automation flags). Cookies are captured over a private DevTools pipe and stored with OS encryption (Windows DPAPI / Linux Secret Service). Subscriptions, history, and playlists stay strictly local.
  </p>
  <div id="account-status-msg" class="status-banner">Status: <strong>{status_txt}</strong></div>
  <div class="btn-row">
    <button type="button" id="btn-acc-signin" class="btn-primary">Sign in with Chrome / Edge</button>
    <button type="button" id="btn-acc-finish" class="btn">Finish sign in</button>
    <button type="button" id="btn-acc-import" class="btn">Import cookies.txt</button>
    <button type="button" id="btn-acc-clear-hist" class="btn" {dis}>Delete YouTube Watch History</button>
    <button type="button" id="btn-acc-signout" class="btn-danger" {dis}>Sign out</button>
  </div>
  <div class="setting-row" style="margin-top:12px">
    <label for="chk-acc-enabled">Use account for playback and requests</label>
    <input id="chk-acc-enabled" type="checkbox" {en} {dis} />
  </div>
  <div class="setting-row">
    <label for="chk-yt-fallback">Use YouTube's player when OpenTube's player fails</label>
    <input id="chk-yt-fallback" type="checkbox" {fb} />
  </div>
</section>"#,
        en = chk(acc.enabled),
        fb = chk(s.use_youtube_player_fallback),
    )
}

fn bind_account_panel(store: &AppStore) {
    let st = store.clone();
    dom::on_click_id("btn-acc-signin", move |_| {
        let st = st.clone();
        spawn_local(async move {
            match tauri_ipc::account_sign_in().await {
                Ok(res) => {
                    update_account_pill(&res.status);
                    st.borrow_mut().account = res.status;
                    if let Some(el) = dom::by_id("account-status-msg") {
                        el.set_text_content(Some(&res.message));
                    }
                }
                Err(e) => dom::toast(&format!("Sign-in failed: {e}")),
            }
        });
    });

    let st = store.clone();
    dom::on_click_id("btn-acc-finish", move |_| {
        if let Some(el) = dom::by_id("account-status-msg") {
            el.set_text_content(Some("Closing browser and capturing YouTube cookies..."));
        }
        let st = st.clone();
        spawn_local(async move {
            match tauri_ipc::account_finish_sign_in().await {
                Ok(res) => {
                    update_account_pill(&res.status);
                    let signed = res.status.signed_in;
                    st.borrow_mut().account = res.status;
                    dom::toast(&res.message);
                    if let Some(el) = dom::by_id("account-status-msg") {
                        el.set_text_content(Some(&res.message));
                    }
                    if signed {
                        paint_settings(&st);
                    }
                }
                Err(e) => dom::toast(&format!("Finish sign-in failed: {e}")),
            }
        });
    });

    let st = store.clone();
    dom::on_click_id("btn-acc-import", move |_| {
        let st = st.clone();
        spawn_local(async move {
            match tauri_ipc::account_import_cookies_dialog().await {
                Ok(res) => {
                    update_account_pill(&res.status);
                    let signed = res.status.signed_in;
                    st.borrow_mut().account = res.status;
                    dom::toast(&res.message);
                    if signed {
                        paint_settings(&st);
                    }
                }
                Err(e) => dom::toast(&format!("Cookie import failed: {e}")),
            }
        });
    });

    dom::on_click_id("btn-acc-clear-hist", |_| {
        crate::components::show_confirm_modal(
            "Clear YouTube Watch History",
            "Permanently clear watch history stored on your YouTube account? Local OpenTube history will not be touched.",
            "Clear YouTube History",
            true,
            || {
                spawn_local(async {
                    match tauri_ipc::account_clear_watch_history().await {
                        Ok(msg) => dom::toast(&msg),
                        Err(e) => dom::toast(&format!("Failed: {e}")),
                    }
                });
            },
        );
    });

    let st = store.clone();
    dom::on_click_id("btn-acc-signout", move |_| {
        let st = st.clone();
        spawn_local(async move {
            match tauri_ipc::account_sign_out().await {
                Ok(res) => {
                    update_account_pill(&res.status);
                    st.borrow_mut().account = res.status;
                    dom::toast(&res.message);
                    paint_settings(&st);
                }
                Err(e) => dom::toast(&format!("Sign out failed: {e}")),
            }
        });
    });

    let st = store.clone();
    dom::on_change_id("chk-acc-enabled", move |_| {
        if let Some(i) = dom::by_id_input("chk-acc-enabled") {
            let enabled = i.checked();
            let st = st.clone();
            spawn_local(async move {
                if let Ok(status) = tauri_ipc::account_set_enabled(enabled).await {
                    update_account_pill(&status);
                    st.borrow_mut().account = status;
                    dom::toast(if enabled {
                        "YouTube account enabled."
                    } else {
                        "YouTube account paused."
                    });
                }
            });
        }
    });

    bind_checkbox(store, "chk-yt-fallback", |s, v| {
        s.use_youtube_player_fallback = v
    });
}

// =============================================================================
// 9. Data Migration & Backup
// =============================================================================

fn render_data_panel() -> String {
    r#"<section class="card">
  <h2>Data Migration &amp; Backup</h2>
  <p class="video-meta">
    Import individual FreeTube <code>.db</code> files (e.g. <code>freetube-subscriptions-*.db</code>), YouTube <code>.csv</code>, Google Takeout <code>.json</code>, OpenTube JSON backups, or <code>.opml</code> — or migrate a full FreeTube folder at once.
  </p>
  <div class="btn-row">
    <button type="button" id="btn-set-import-file" class="btn-primary">Import File (.db / .csv / .json / .opml)</button>
    <button type="button" id="btn-set-import-ft" class="btn">Import Full FreeTube Folder</button>
  </div>
  <div class="btn-row" style="margin-top:12px">
    <button type="button" id="btn-set-export-backup" class="btn">Export Full OpenTube Backup (.json)</button>
    <button type="button" id="btn-set-export-csv" class="btn">Export Subscriptions (.csv)</button>
    <button type="button" id="btn-set-export-opml" class="btn">Export Subscriptions (.opml)</button>
  </div>
</section>"#
        .to_string()
}

fn bind_data_panel(store: &AppStore) {
    let st1 = store.clone();
    dom::on_click_id("btn-set-import-file", move |_| handle_import_file(st1.clone()));
    let st2 = store.clone();
    dom::on_click_id("btn-set-import-ft", move |_| handle_import_freetube(st2.clone()));

    dom::on_click_id("btn-set-export-backup", |_| {
        spawn_local(async {
            if let Ok(true) = tauri_ipc::export_backup_dialog().await {
                dom::toast("Exported full OpenTube JSON backup.");
            }
        });
    });
    dom::on_click_id("btn-set-export-csv", |_| {
        spawn_local(async {
            if let Ok(true) = tauri_ipc::export_csv_dialog().await {
                dom::toast("Exported subscriptions CSV.");
            }
        });
    });
    dom::on_click_id("btn-set-export-opml", |_| {
        spawn_local(async {
            if let Ok(true) = tauri_ipc::export_opml_dialog().await {
                dom::toast("Exported subscriptions OPML.");
            }
        });
    });
}

// =============================================================================
// Downloads & FFmpeg Settings
// =============================================================================

fn render_settings_ffmpeg_status(ff: &FfmpegStatus) -> String {
    if ff.available {
        let src = match ff.source.as_str() {
            "system" => "System PATH",
            "app" => "Included with OpenTube",
            "custom" => "Custom path",
            _ => "Detected",
        };
        let path_txt = ff.path.as_deref().unwrap_or("");
        let ver_txt = ff.version.as_deref().unwrap_or("");
        format!(
            r#"<div class="ffmpeg-pill ffmpeg-ok">✓ FFmpeg detected ({src})</div>
<div class="video-meta" style="margin-top:6px">Path: <code>{path}</code></div>
<div class="video-meta">{ver}</div>"#,
            path = escape_html(path_txt),
            ver = escape_html(ver_txt),
        )
    } else if ff.installing {
        let msg = ff
            .install_progress
            .as_deref()
            .unwrap_or("Downloading FFmpeg...");
        format!(
            r#"<div class="ffmpeg-banner ffmpeg-installing">⏳ {}</div>"#,
            escape_html(msg)
        )
    } else {
        r#"<div class="ffmpeg-banner ffmpeg-missing">FFmpeg not found on your system. Click <strong>Download &amp; Include FFmpeg</strong> below to install it for OpenTube.</div>"#.to_string()
    }
}

fn render_downloads_panel(s: &AppSettings, ff: &FfmpegStatus) -> String {
    let bitrate_opts: String = [
        (0u16, "Best VBR (~245 kbps)"),
        (320, "320 kbps (CBR)"),
        (256, "256 kbps (CBR)"),
        (192, "192 kbps (Recommended)"),
        (128, "128 kbps (Compact)"),
    ]
    .iter()
    .map(|(kbps, lbl)| {
        format!(
            "<option value=\"{kbps}\" {}>{lbl}</option>",
            sel_eq(s.download_mp3_bitrate == *kbps)
        )
    })
    .collect();

    let ff_status_html = render_settings_ffmpeg_status(ff);

    format!(
        r#"<section class="card">
  <h2>Video &amp; MP3 Downloads</h2>
  <p class="video-meta" style="margin-top:0">Videos are muxed losslessly into <strong>MP4</strong> or <strong>MKV</strong> (stream copy, never re-encoded). Audio-only downloads convert to <strong>MP3</strong> with ID3 tags and album art.</p>
  <div class="setting-row">
    <label for="sel-dl-mode">Save Location Behavior</label>
    <select id="sel-dl-mode">
      <option value="default_folder" {m_def}>Save automatically to Default Folder</option>
      <option value="prompt_folder" {m_ask}>Always prompt where to save</option>
    </select>
  </div>
  <div class="setting-row">
    <label for="inp-dl-folder">Default Download Folder (blank = system Downloads)</label>
    <div class="btn-row">
      <input id="inp-dl-folder" type="text" value="{dl_folder}" placeholder="System Downloads folder" style="min-width:240px" />
      <button type="button" id="btn-pick-dl-folder" class="btn">Browse...</button>
    </div>
  </div>
  <div class="setting-row">
    <label for="sel-set-mp3-bitrate">Default MP3 Quality</label>
    <select id="sel-set-mp3-bitrate">{bitrate_opts}</select>
  </div>
  <div class="setting-row">
    <label for="chk-set-dl-meta">Embed Title, Artist &amp; Album Art in MP3 files</label>
    <input id="chk-set-dl-meta" type="checkbox" {embed_chk} />
  </div>
</section>

<section class="card">
  <h2>FFmpeg (Muxing &amp; MP3 Encoder)</h2>
  <div id="settings-ffmpeg-status" style="margin-bottom:12px">{ff_status_html}</div>
  <div class="btn-row" style="margin-bottom:14px">
    <button type="button" id="btn-set-install-ffmpeg" class="btn-primary">⬇ Download &amp; Include FFmpeg</button>
    <button type="button" id="btn-set-recheck-ffmpeg" class="btn">Re-check FFmpeg</button>
  </div>
  <div class="setting-row">
    <label for="inp-ffmpeg-path">Custom FFmpeg Path (optional, overrides auto-detect)</label>
    <div class="btn-row">
      <input id="inp-ffmpeg-path" type="text" value="{ff_path}" placeholder="Auto-detect" style="min-width:240px" />
      <button type="button" id="btn-pick-ffmpeg" class="btn">Browse...</button>
    </div>
  </div>
</section>"#,
        m_def = sel_eq(s.download_mode == DownloadMode::DefaultFolder),
        m_ask = sel_eq(s.download_mode == DownloadMode::PromptFolder),
        dl_folder = escape_html(&s.download_folder_path),
        embed_chk = chk(s.download_embed_metadata),
        ff_path = escape_html(&s.ffmpeg_path),
    )
}

fn bind_downloads_panel(store: &AppStore) {
    let st = store.clone();
    dom::on_change_id("sel-dl-mode", move |_| {
        if let Some(sel) = dom::by_id_select("sel-dl-mode") {
            let mode = match sel.value().as_str() {
                "prompt_folder" => DownloadMode::PromptFolder,
                _ => DownloadMode::DefaultFolder,
            };
            save_settings_mut(&st, move |s| s.download_mode = mode);
        }
    });

    let st = store.clone();
    dom::on_change_id("inp-dl-folder", move |_| {
        if let Some(inp) = dom::by_id_input("inp-dl-folder") {
            let val = inp.value().trim().to_string();
            save_settings_mut(&st, move |s| s.download_folder_path = val);
        }
    });

    let st = store.clone();
    dom::on_click_id("btn-pick-dl-folder", move |_| {
        let st_in = st.clone();
        spawn_local(async move {
            if let Ok(Some(folder)) = tauri_ipc::pick_download_folder_dialog().await {
                if let Some(inp) = dom::by_id_input("inp-dl-folder") {
                    inp.set_value(&folder);
                }
                save_settings_mut(&st_in, move |s| s.download_folder_path = folder);
            }
        });
    });

    let st = store.clone();
    dom::on_change_id("sel-set-mp3-bitrate", move |_| {
        if let Some(sel) = dom::by_id_select("sel-set-mp3-bitrate") {
            if let Ok(kbps) = sel.value().parse::<u16>() {
                save_settings_mut(&st, move |s| s.download_mp3_bitrate = kbps);
            }
        }
    });

    bind_checkbox(store, "chk-set-dl-meta", |s, v| {
        s.download_embed_metadata = v;
    });

    let st = store.clone();
    dom::on_change_id("inp-ffmpeg-path", move |_| {
        if let Some(inp) = dom::by_id_input("inp-ffmpeg-path") {
            let val = inp.value().trim().to_string();
            let st_in = st.clone();
            spawn_local(async move {
                let mut next = st_in.borrow().settings.clone();
                next.ffmpeg_path = val;
                if let Ok(saved) = tauri_ipc::save_settings(&next).await {
                    st_in.borrow_mut().settings = saved;
                    if let Ok(ff) = tauri_ipc::check_ffmpeg().await {
                        st_in.borrow_mut().ffmpeg = ff.clone();
                        refresh_ffmpeg_status_if_visible(&st_in, &ff);
                    }
                    dom::toast("FFmpeg path updated.");
                }
            });
        }
    });

    let st = store.clone();
    dom::on_click_id("btn-pick-ffmpeg", move |_| {
        let st_in = st.clone();
        spawn_local(async move {
            if let Ok(Some(path)) = tauri_ipc::pick_ffmpeg_binary_dialog().await {
                if let Some(inp) = dom::by_id_input("inp-ffmpeg-path") {
                    inp.set_value(&path);
                }
                let mut next = st_in.borrow().settings.clone();
                next.ffmpeg_path = path;
                if let Ok(saved) = tauri_ipc::save_settings(&next).await {
                    st_in.borrow_mut().settings = saved;
                    if let Ok(ff) = tauri_ipc::check_ffmpeg().await {
                        st_in.borrow_mut().ffmpeg = ff.clone();
                        refresh_ffmpeg_status_if_visible(&st_in, &ff);
                    }
                }
            }
        });
    });

    let st = store.clone();
    dom::on_click_id("btn-set-recheck-ffmpeg", move |_| {
        let st_in = st.clone();
        spawn_local(async move {
            if let Ok(ff) = tauri_ipc::check_ffmpeg().await {
                st_in.borrow_mut().ffmpeg = ff.clone();
                refresh_ffmpeg_status_if_visible(&st_in, &ff);
                dom::toast(if ff.available {
                    "FFmpeg detected and ready."
                } else {
                    "FFmpeg not found."
                });
            }
        });
    });

    let st = store.clone();
    dom::on_click_id("btn-set-install-ffmpeg", move |_| {
        let st_in = st.clone();
        spawn_local(async move {
            dom::toast("Downloading FFmpeg for OpenTube...");
            match tauri_ipc::install_ffmpeg().await {
                Ok(ff) => {
                    st_in.borrow_mut().ffmpeg = ff.clone();
                    refresh_ffmpeg_status_if_visible(&st_in, &ff);
                    dom::toast("FFmpeg installed and ready!");
                }
                Err(e) => dom::toast(&format!("FFmpeg install failed: {e}")),
            }
        });
    });
}

// =============================================================================
// 10. About
// =============================================================================

fn render_about_panel() -> String {
    format!(
        r#"<section class="card">
  <h2>About OpenTube</h2>
  <p><strong>OpenTube v{ver}</strong> <span class="video-meta">(Built {built})</span> — Clean-room Rust desktop YouTube client built with Tauri v2, pure-Rust workspace crates, SQLite WAL storage, and a Rust WebAssembly (<code>ot-ui-wasm</code>) frontend.</p>
  <p class="video-meta">Dual-licensed under MIT OR Apache-2.0. Vendored Shaka Player is licensed under Apache-2.0.</p>
  <div class="btn-row">
    <button type="button" id="btn-about-shortcuts" class="btn">Keyboard Shortcuts (?)</button>
  </div>
</section>"#,
        ver = env!("CARGO_PKG_VERSION"),
        built = env!("OPENTUBE_BUILD_TIMESTAMP"),
    )
}

fn bind_about_panel() {
    dom::on_click_id("btn-about-shortcuts", |_| show_shortcuts_modal());
}

// =============================================================================
// Small helpers
// =============================================================================

fn chk(b: bool) -> &'static str {
    if b { "checked" } else { "" }
}

fn sel_eq(b: bool) -> &'static str {
    if b { "selected" } else { "" }
}

fn bind_checkbox<F>(store: &AppStore, id: &'static str, mutate: F)
where
    F: Fn(&mut AppSettings, bool) + Copy + 'static,
{
    let st = store.clone();
    dom::on_change_id(id, move |_| {
        if let Some(i) = dom::by_id_input(id) {
            let checked = i.checked();
            save_settings_mut(&st, move |s| mutate(s, checked));
        }
    });
}
