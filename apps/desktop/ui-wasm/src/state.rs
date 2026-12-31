//! Shared reactive application state, route history, and theme/shell synchronization.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use wasm_bindgen::JsCast;

use ot_domain::{
    AccountStatus, AppSettings, ChannelAbout, ChannelDetails, ChannelHome, ChannelTab,
    ChannelVideoSort, DownloadJob, FfmpegStatus, HistoryEntry, LandingPage, SearchFilters,
    SearchResults, Subscription, UserPlaylist, VideoSummary,
};

use crate::dom;
use crate::fmt::accent_color_hex;
use crate::tauri_ipc::{RemotePlaylistPage, WatchSessionResponse};

#[derive(Debug, Clone, PartialEq)]
pub enum Route {
    Subscriptions,
    Channels,
    Playlists,
    RemotePlaylist(String),
    History,
    Downloads,
    Settings,
    Search(String),
    Channel {
        id_or_handle: String,
        sort: ChannelVideoSort,
    },
    Watch {
        video_id: String,
        start_time: f64,
    },
}

impl Route {
    pub fn nav_key(&self) -> &'static str {
        match self {
            Route::Subscriptions => "subscriptions",
            Route::Channels => "channels",
            Route::Playlists | Route::RemotePlaylist(_) => "playlists",
            Route::History => "history",
            Route::Downloads => "downloads",
            Route::Settings => "settings",
            Route::Search(_) => "search",
            Route::Channel { .. } => "channel",
            Route::Watch { .. } => "watch",
        }
    }

    pub fn from_landing(page: LandingPage) -> Self {
        match page {
            LandingPage::Subscriptions => Route::Subscriptions,
            LandingPage::History => Route::History,
            LandingPage::UserPlaylists => Route::Playlists,
            LandingPage::SubscribedChannels => Route::Channels,
            LandingPage::Settings => Route::Settings,
        }
    }
}

pub struct AppState {
    pub route: Route,
    pub back_stack: Vec<Route>,
    pub forward_stack: Vec<Route>,
    pub settings: AppSettings,
    pub account: AccountStatus,
    pub subscriptions: Vec<Subscription>,
    pub playlists: Vec<UserPlaylist>,
    pub watched_videos: HashMap<String, f64>,
    pub age_restricted_videos: HashSet<String>,
    pub feed_videos: Vec<VideoSummary>,
    pub feed_visible_count: usize,
    pub selected_sub_tag: Option<String>,
    pub channel_filter_query: String,
    pub channel_filter_tag: Option<String>,
    pub avatar_backfill_running: bool,
    pub search_results: Option<SearchResults>,
    pub search_filters: SearchFilters,
    pub search_filters_open: bool,
    pub channel: Option<ChannelDetails>,
    pub channel_tab: ChannelTab,
    pub channel_home: Option<ChannelHome>,
    pub channel_about: Option<ChannelAbout>,
    pub remote_playlist: Option<RemotePlaylistPage>,
    pub watch: Option<WatchSessionResponse>,
    pub using_fallback: bool,
    pub theater_mode: bool,
    pub audio_only: bool,
    pub skipped_segments: HashSet<String>,
    pub last_progress_save: f64,
    pub settings_tab: String,
    pub downloads: Vec<DownloadJob>,
    pub ffmpeg: FfmpegStatus,
    /// Per-video remembered `(mark_in_secs, mark_out_secs)` for the Download / Clip modal.
    pub clip_marks: HashMap<String, (Option<u64>, Option<u64>)>,
    /// One-shot flag consumed by `Route::Subscriptions` on initial startup to force a full refresh.
    pub pending_startup_feed_refresh: bool,
    pub nav_generation: u64,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            route: Route::Subscriptions,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            settings: AppSettings::default(),
            account: AccountStatus {
                enabled: false,
                signed_in: false,
                sign_in_running: false,
            },
            subscriptions: Vec::new(),
            playlists: Vec::new(),
            watched_videos: HashMap::new(),
            age_restricted_videos: HashSet::new(),
            feed_videos: Vec::new(),
            feed_visible_count: 100,
            selected_sub_tag: None,
            channel_filter_query: String::new(),
            channel_filter_tag: None,
            avatar_backfill_running: false,
            search_results: None,
            search_filters: SearchFilters::default(),
            search_filters_open: false,
            channel: None,
            channel_tab: ChannelTab::Videos,
            channel_home: None,
            channel_about: None,
            remote_playlist: None,
            watch: None,
            using_fallback: false,
            theater_mode: false,
            audio_only: false,
            skipped_segments: HashSet::new(),
            last_progress_save: 0.0,
            settings_tab: "general".to_string(),
            downloads: Vec::new(),
            ffmpeg: FfmpegStatus::default(),
            clip_marks: HashMap::new(),
            pending_startup_feed_refresh: false,
            nav_generation: 0,
        }
    }
}

pub type AppStore = Rc<RefCell<AppState>>;

pub fn new_store() -> AppStore {
    Rc::new(RefCell::new(AppState::default()))
}

pub fn sync_watched_from_history(store: &AppStore, entries: &[HistoryEntry]) {
    let mut map = HashMap::with_capacity(entries.len());
    for e in entries {
        map.insert(e.video_id.clone(), e.watch_progress);
    }
    store.borrow_mut().watched_videos = map;
}

pub fn mark_video_watched(store: &AppStore, video_id: &str, progress: f64) {
    let mut st = store.borrow_mut();
    let entry = st.watched_videos.entry(video_id.to_string()).or_insert(0.0);
    if progress > *entry {
        *entry = progress;
    }
}

pub fn upsert_download_job(store: &AppStore, job: DownloadJob) {
    let mut st = store.borrow_mut();
    if let Some(existing) = st.downloads.iter_mut().find(|j| j.id == job.id) {
        *existing = job;
    } else {
        st.downloads.insert(0, job);
    }
    update_downloads_badge(&st.downloads);
}

pub fn update_downloads_badge(jobs: &[DownloadJob]) {
    let active_count = jobs.iter().filter(|j| j.status.is_active()).count();
    if let Some(badge) = dom::by_id("downloads-badge") {
        if active_count > 0 {
            badge.set_text_content(Some(&active_count.to_string()));
            let _ = badge.class_list().remove_1("hidden");
        } else {
            let _ = badge.class_list().add_1("hidden");
        }
    }
}

pub fn apply_appearance(settings: &AppSettings) {
    let doc = dom::document();
    if let Some(root) = doc.document_element() {
        let mut theme = settings.base_theme.as_str();
        if theme == "system" || theme.is_empty() {
            let prefers_light = dom::window()
                .match_media("(prefers-color-scheme: light)")
                .ok()
                .flatten()
                .map(|m| m.matches())
                .unwrap_or(false);
            theme = if prefers_light { "light" } else { "dark" };
        }
        let _ = root.set_attribute("data-theme", theme);

        let (accent, accent_hover) = accent_color_hex(&settings.main_color);
        let (secondary, _) = accent_color_hex(&settings.sec_color);
        let scale_pct = settings.ui_scale.clamp(50, 300);
        let base_font_px = (14.0 * (scale_pct as f64) / 100.0).round();

        if let Ok(html_root) = root.dyn_into::<web_sys::HtmlElement>() {
            let style = html_root.style();
            let _ = style.set_property("--accent", accent);
            let _ = style.set_property("--accent-hover", accent_hover);
            let _ = style.set_property("--secondary", secondary);
            let _ = style.set_property("--ui-font-size", &format!("{base_font_px}px"));
        }
    }

    if let Some(sidebar) = dom::by_id("sidebar") {
        let cl = sidebar.class_list();
        let _ = cl.toggle_with_force("collapsed", settings.hide_labels_side_bar);
        let _ = cl.toggle_with_force("expanded", settings.expand_side_bar && !settings.hide_labels_side_bar);
    }
}

pub fn update_account_pill(acc: &AccountStatus) {
    if let Some(pill) = dom::by_id("account-pill") {
        let cl = pill.class_list();
        if acc.signed_in && acc.enabled {
            pill.set_text_content(Some("YouTube Account: On"));
            let _ = cl.add_1("active");
        } else if acc.signed_in {
            pill.set_text_content(Some("YouTube Account: Paused"));
            let _ = cl.remove_1("active");
        } else {
            pill.set_text_content(Some("Signed out"));
            let _ = cl.remove_1("active");
        }
    }
}

pub fn update_nav_chrome(state: &AppState) {
    let active_key = state.route.nav_key();
    if let Some(sidebar) = dom::by_id("sidebar") {
        for btn in dom::query_all(&sidebar, ".nav-item") {
            let is_active = btn.get_attribute("data-view").as_deref() == Some(active_key);
            let _ = btn.class_list().toggle_with_force("active", is_active);
        }
    }
    if let Some(back_btn) = dom::by_id("btn-nav-back") {
        let _ = if state.back_stack.is_empty() {
            back_btn.set_attribute("disabled", "true")
        } else {
            back_btn.remove_attribute("disabled")
        };
    }
    if let Some(fwd_btn) = dom::by_id("btn-nav-forward") {
        let _ = if state.forward_stack.is_empty() {
            fwd_btn.set_attribute("disabled", "true")
        } else {
            fwd_btn.remove_attribute("disabled")
        };
    }
}

pub fn confirm_unsubscribe_then(
    store: &AppStore,
    channel_name: &str,
    on_confirm: impl FnOnce() + 'static,
) {
    if !store.borrow().settings.unsubscription_popup_status {
        on_confirm();
        return;
    }
    let name = if channel_name.is_empty() {
        "this channel"
    } else {
        channel_name
    };
    crate::components::show_confirm_modal(
        "Unsubscribe",
        &format!("Are you sure you want to unsubscribe from {name}?"),
        "Unsubscribe",
        true,
        on_confirm,
    );
}
