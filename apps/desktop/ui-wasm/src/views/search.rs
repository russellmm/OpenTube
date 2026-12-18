//! Search view: YouTube search with server-side filters, custom date ranges,
//! target result counts, exact duration & view count bounds, feature flags,
//! Channels, clickable YouTube Playlists, and Videos with multi-page pagination.

use std::collections::HashSet;

use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{HtmlInputElement, KeyboardEvent};

use ot_domain::{
    ChannelVideoSort, SearchDuration, SearchFilters, SearchItem, SearchResultType, SearchSortBy,
    SearchUploadDate,
};

use crate::components::{bind_video_cards, render_video_collection, VideoCardOptions};
use crate::dom;
use crate::fmt::escape_html;
use crate::state::{AppStore, Route};
use crate::tauri_ipc;
use crate::views::navigate;

fn parse_minutes_input(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        return match parts.as_slice() {
            [m, sec] => {
                let mv = m.trim().parse::<u64>().ok()?;
                let sv = sec.trim().parse::<u64>().ok()?;
                Some(mv.saturating_mul(60).saturating_add(sv))
            }
            [h, m, sec] => {
                let hv = h.trim().parse::<u64>().ok()?;
                let mv = m.trim().parse::<u64>().ok()?;
                let sv = sec.trim().parse::<u64>().ok()?;
                Some(
                    hv.saturating_mul(3600)
                        .saturating_add(mv.saturating_mul(60))
                        .saturating_add(sv),
                )
            }
            _ => None,
        };
    }
    let mins = s.parse::<f64>().ok()?;
    if !mins.is_finite() || mins < 0.0 {
        return None;
    }
    Some((mins * 60.0).round() as u64)
}

fn format_minutes_input(secs: Option<u64>) -> String {
    let Some(s) = secs else {
        return String::new();
    };
    if s.is_multiple_of(60) {
        (s / 60).to_string()
    } else {
        let mins = s as f64 / 60.0;
        let formatted = format!("{mins:.1}");
        formatted.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn parse_views_input(raw: &str) -> Option<u64> {
    let cleaned = raw.trim().replace([',', ' ', '_'], "").to_ascii_lowercase();
    if cleaned.is_empty() {
        return None;
    }
    let (num_part, mult) = if let Some(s) = cleaned.strip_suffix('b') {
        (s, 1_000_000_000.0)
    } else if let Some(s) = cleaned.strip_suffix('m') {
        (s, 1_000_000.0)
    } else if let Some(s) = cleaned.strip_suffix('k') {
        (s, 1_000.0)
    } else {
        (cleaned.as_str(), 1.0)
    };
    let val = num_part.parse::<f64>().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    Some((val * mult).round() as u64)
}

fn format_views_input(views: Option<u64>) -> String {
    let Some(v) = views else {
        return String::new();
    };
    if v >= 1_000_000_000 && v.is_multiple_of(100_000_000) {
        let b = v as f64 / 1_000_000_000.0;
        format!("{}B", format!("{b:.1}").trim_end_matches('0').trim_end_matches('.'))
    } else if v >= 1_000_000 && v.is_multiple_of(100_000) {
        let m = v as f64 / 1_000_000.0;
        format!("{}M", format!("{m:.1}").trim_end_matches('0').trim_end_matches('.'))
    } else if v >= 1_000 && v.is_multiple_of(100) {
        let k = v as f64 / 1_000.0;
        format!("{}K", format!("{k:.1}").trim_end_matches('0').trim_end_matches('.'))
    } else {
        v.to_string()
    }
}

fn is_checked(id: &str) -> bool {
    dom::by_id_input(id).is_some_and(|i| i.checked())
}

fn set_checked(id: &str, val: bool) {
    if let Some(i) = dom::by_id_input(id) {
        i.set_checked(val);
    }
}

fn set_input_val(id: &str, val: &str) {
    if let Some(i) = dom::by_id_input(id) {
        i.set_value(val);
    }
}

pub async fn render(store: &AppStore, query: String) {
    let (filters, filters_open) = {
        let st = store.borrow();
        (
            st.search_filters.clone(),
            st.search_filters_open || !st.search_filters.is_default(),
        )
    };
    let active_cnt = filters.active_count();
    let badge = if active_cnt > 0 {
        format!(" ({active_cnt})")
    } else {
        String::new()
    };

    let max_res_val = filters.max_results.unwrap_or(0);
    let date_after = filters.date_after.as_deref().unwrap_or("");
    let date_before = filters.date_before.as_deref().unwrap_or("");
    let dur_min = format_minutes_input(filters.min_duration_secs);
    let dur_max = format_minutes_input(filters.max_duration_secs);
    let views_min = format_views_input(filters.min_views);
    let views_max = format_views_input(filters.max_views);

    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div class="view-header">
  <h1>Search: {q}</h1>
  <div class="btn-row" style="margin:0">
    <button type="button" id="btn-toggle-search-filters" class="btn{btn_act}">⚙ Filters{badge}</button>
  </div>
</div>
<div id="search-filters-panel" class="search-filters-panel{panel_cls}">
  <div class="search-filters-row">
    <div class="search-filter-group">
      <label for="sf-sort">Sort By</label>
      <select id="sf-sort" class="sort-select">
        <option value="relevance" {s_rel}>Relevance</option>
        <option value="uploadDate" {s_date}>Upload Date</option>
        <option value="viewCount" {s_views}>View Count</option>
        <option value="rating" {s_rat}>Rating</option>
      </select>
    </div>
    <div class="search-filter-group">
      <label for="sf-date">Upload Date</label>
      <select id="sf-date" class="sort-select">
        <option value="any" {d_any}>Any Time</option>
        <option value="lastHour" {d_hr}>Last Hour</option>
        <option value="today" {d_day}>Today</option>
        <option value="thisWeek" {d_wk}>This Week</option>
        <option value="thisMonth" {d_mo}>This Month</option>
        <option value="thisYear" {d_yr}>This Year</option>
      </select>
    </div>
    <div class="search-filter-group">
      <label for="sf-type">Type</label>
      <select id="sf-type" class="sort-select">
        <option value="all" {t_all}>All</option>
        <option value="video" {t_vid}>Videos</option>
        <option value="channel" {t_ch}>Channels</option>
        <option value="playlist" {t_pl}>Playlists</option>
      </select>
    </div>
    <div class="search-filter-group">
      <label for="sf-duration">Duration Preset</label>
      <select id="sf-duration" class="sort-select">
        <option value="any" {l_any}>Any</option>
        <option value="short" {l_sh}>Under 4 minutes</option>
        <option value="medium" {l_md}>4 – 20 minutes</option>
        <option value="long" {l_lg}>Over 20 minutes</option>
      </select>
    </div>
    <div class="search-filter-group">
      <label for="sf-max-results">Results</label>
      <select id="sf-max-results" class="sort-select">
        <option value="0" {mr_def}>Default (~20)</option>
        <option value="50" {mr_50}>Up to 50</option>
        <option value="100" {mr_100}>Up to 100</option>
        <option value="200" {mr_200}>Up to 200</option>
      </select>
    </div>
  </div>

  <div class="search-filters-row">
    <div class="search-filter-group">
      <label>Custom Date Range</label>
      <div class="search-range-pair">
        <input type="date" id="sf-date-after" class="filter-input filter-date" value="{da}" title="Uploaded on or after date (YouTube after:)" />
        <span class="search-range-sep">to</span>
        <input type="date" id="sf-date-before" class="filter-input filter-date" value="{db}" title="Uploaded on or before date (YouTube before:)" />
      </div>
    </div>
    <div class="search-filter-group">
      <label>Exact Duration (minutes)</label>
      <div class="search-range-pair">
        <input type="text" id="sf-dur-min" class="filter-input filter-num" value="{dmin}" placeholder="Min (e.g. 5)" title="Minimum duration in minutes (decimals or M:SS accepted)" />
        <span class="search-range-sep">–</span>
        <input type="text" id="sf-dur-max" class="filter-input filter-num" value="{dmax}" placeholder="Max (e.g. 30)" title="Maximum duration in minutes (decimals or M:SS accepted)" />
      </div>
    </div>
    <div class="search-filter-group">
      <label>View Count</label>
      <div class="search-range-pair">
        <input type="text" id="sf-views-min" class="filter-input filter-num" value="{vmin}" placeholder="Min (e.g. 10K)" title="Minimum views (accepts 500, 10K, 1.5M)" />
        <span class="search-range-sep">–</span>
        <input type="text" id="sf-views-max" class="filter-input filter-num" value="{vmax}" placeholder="Max (e.g. 500K)" title="Maximum views (accepts 500, 10K, 1.5M)" />
      </div>
    </div>
  </div>

  <div class="search-filters-row search-filters-bottom">
    <div class="search-feature-chips">
      <label class="filter-chip"><input type="checkbox" id="sf-exclude-shorts" {c_noshorts} /><span>Exclude Shorts (≤60s)</span></label>
      <label class="filter-chip"><input type="checkbox" id="sf-4k" {c_4k} /><span>4K</span></label>
      <label class="filter-chip"><input type="checkbox" id="sf-hd" {c_hd} /><span>HD</span></label>
      <label class="filter-chip"><input type="checkbox" id="sf-live" {c_live} /><span>Live</span></label>
      <label class="filter-chip"><input type="checkbox" id="sf-cc" {c_cc} /><span>Subtitles / CC</span></label>
      <label class="filter-chip"><input type="checkbox" id="sf-creative-commons" {c_cc_lic} /><span>Creative Commons</span></label>
    </div>
    <div class="search-filter-actions">
      <button type="button" id="btn-apply-search-filters" class="btn btn-primary">Apply Filters</button>
      <button type="button" id="btn-clear-search-filters" class="btn">Clear Filters</button>
    </div>
  </div>
</div>
<div id="search-body" class="status-banner">Searching YouTube...</div>"#,
        q = escape_html(&query),
        btn_act = if active_cnt > 0 { " btn-active" } else { "" },
        panel_cls = if filters_open { "" } else { " hidden" },
        s_rel = if filters.sort_by == SearchSortBy::Relevance { "selected" } else { "" },
        s_date = if filters.sort_by == SearchSortBy::UploadDate { "selected" } else { "" },
        s_views = if filters.sort_by == SearchSortBy::ViewCount { "selected" } else { "" },
        s_rat = if filters.sort_by == SearchSortBy::Rating { "selected" } else { "" },
        d_any = if filters.upload_date == SearchUploadDate::Any { "selected" } else { "" },
        d_hr = if filters.upload_date == SearchUploadDate::LastHour { "selected" } else { "" },
        d_day = if filters.upload_date == SearchUploadDate::Today { "selected" } else { "" },
        d_wk = if filters.upload_date == SearchUploadDate::ThisWeek { "selected" } else { "" },
        d_mo = if filters.upload_date == SearchUploadDate::ThisMonth { "selected" } else { "" },
        d_yr = if filters.upload_date == SearchUploadDate::ThisYear { "selected" } else { "" },
        t_all = if filters.result_type == SearchResultType::All { "selected" } else { "" },
        t_vid = if filters.result_type == SearchResultType::Video { "selected" } else { "" },
        t_ch = if filters.result_type == SearchResultType::Channel { "selected" } else { "" },
        t_pl = if filters.result_type == SearchResultType::Playlist { "selected" } else { "" },
        l_any = if filters.duration == SearchDuration::Any { "selected" } else { "" },
        l_sh = if filters.duration == SearchDuration::Short { "selected" } else { "" },
        l_md = if filters.duration == SearchDuration::Medium { "selected" } else { "" },
        l_lg = if filters.duration == SearchDuration::Long { "selected" } else { "" },
        mr_def = if max_res_val == 0 { "selected" } else { "" },
        mr_50 = if max_res_val == 50 { "selected" } else { "" },
        mr_100 = if max_res_val == 100 { "selected" } else { "" },
        mr_200 = if max_res_val == 200 { "selected" } else { "" },
        da = escape_html(date_after),
        db = escape_html(date_before),
        dmin = escape_html(&dur_min),
        dmax = escape_html(&dur_max),
        vmin = escape_html(&views_min),
        vmax = escape_html(&views_max),
        c_noshorts = if filters.exclude_shorts { "checked" } else { "" },
        c_4k = if filters.four_k_only { "checked" } else { "" },
        c_hd = if filters.hd_only { "checked" } else { "" },
        c_live = if filters.live_only { "checked" } else { "" },
        c_cc = if filters.subtitles_only { "checked" } else { "" },
        c_cc_lic = if filters.creative_commons_only { "checked" } else { "" },
    ));

    sync_date_preset_disabled();
    wire_filter_controls(store, &query);
    execute_search(store, &query, filters).await;
}

fn sync_date_preset_disabled() {
    let has_custom = dom::by_id_input("sf-date-after")
        .is_some_and(|i| !i.value().trim().is_empty())
        || dom::by_id_input("sf-date-before")
            .is_some_and(|i| !i.value().trim().is_empty());
    if let Some(sel) = dom::by_id_select("sf-date") {
        sel.set_disabled(has_custom);
        if has_custom {
            sel.set_value("any");
        }
    }
}

fn trigger_filter_search(store: &AppStore, query: &str) {
    let next = read_filters_from_dom();
    store.borrow_mut().search_filters = next.clone();
    update_filter_toggle_button(&next);
    let st_in = store.clone();
    let q_in = query.to_string();
    spawn_local(async move {
        execute_search(&st_in, &q_in, next).await;
    });
}

fn wire_filter_controls(store: &AppStore, query: &str) {
    let st_tog = store.clone();
    dom::on_click_id("btn-toggle-search-filters", move |_| {
        if let Some(panel) = dom::by_id("search-filters-panel") {
            let now_hidden = panel.class_list().toggle("hidden").unwrap_or(false);
            st_tog.borrow_mut().search_filters_open = !now_hidden;
        }
    });

    // Dropdowns & feature toggle checkboxes apply immediately on change.
    for id in [
        "sf-sort",
        "sf-date",
        "sf-type",
        "sf-duration",
        "sf-max-results",
        "sf-exclude-shorts",
        "sf-4k",
        "sf-hd",
        "sf-live",
        "sf-cc",
        "sf-creative-commons",
    ] {
        let st = store.clone();
        let q = query.to_string();
        let id_owned = id.to_string();
        dom::on_change_id(id, move |_| {
            if id_owned == "sf-date" {
                // Selecting a coarse preset clears custom date range inputs.
                if dom::by_id_select("sf-date").is_some_and(|s| s.value() != "any") {
                    set_input_val("sf-date-after", "");
                    set_input_val("sf-date-before", "");
                    sync_date_preset_disabled();
                }
            }
            if id_owned == "sf-duration" {
                // Selecting a coarse duration preset clears exact minute bounds.
                if dom::by_id_select("sf-duration").is_some_and(|s| s.value() != "any") {
                    set_input_val("sf-dur-min", "");
                    set_input_val("sf-dur-max", "");
                }
            }
            trigger_filter_search(&st, &q);
        });
    }

    // Custom date pickers sync the coarse Upload Date dropdown and apply on change.
    for id in ["sf-date-after", "sf-date-before"] {
        let st = store.clone();
        let q = query.to_string();
        dom::on_change_id(id, move |_| {
            sync_date_preset_disabled();
            trigger_filter_search(&st, &q);
        });
    }

    // Typing exact duration bounds clears conflicting coarse Duration preset; Enter applies.
    for id in ["sf-dur-min", "sf-dur-max", "sf-views-min", "sf-views-max"] {
        if let Some(el) = dom::by_id(id) {
            let st = store.clone();
            let q = query.to_string();
            let is_dur = id == "sf-dur-min" || id == "sf-dur-max";
            let cb = wasm_bindgen::closure::Closure::<dyn FnMut(KeyboardEvent)>::new(
                move |ev: KeyboardEvent| {
                    if is_dur {
                        if let Some(sel) = dom::by_id_select("sf-duration") {
                            if sel.value() != "any" {
                                sel.set_value("any");
                            }
                        }
                    }
                    if ev.key() == "Enter" {
                        ev.prevent_default();
                        trigger_filter_search(&st, &q);
                    }
                },
            );
            let _ = el.add_event_listener_with_callback("keydown", cb.as_ref().unchecked_ref());
            cb.forget();
        }
    }

    let st_apply = store.clone();
    let q_apply = query.to_string();
    dom::on_click_id("btn-apply-search-filters", move |_| {
        sync_date_preset_disabled();
        trigger_filter_search(&st_apply, &q_apply);
    });

    let st_clr = store.clone();
    let q_clr = query.to_string();
    dom::on_click_id("btn-clear-search-filters", move |_| {
        let def = SearchFilters::default();
        st_clr.borrow_mut().search_filters = def.clone();
        if let Some(s) = dom::by_id_select("sf-sort") {
            s.set_value("relevance");
        }
        if let Some(s) = dom::by_id_select("sf-date") {
            s.set_disabled(false);
            s.set_value("any");
        }
        if let Some(s) = dom::by_id_select("sf-type") {
            s.set_value("all");
        }
        if let Some(s) = dom::by_id_select("sf-duration") {
            s.set_value("any");
        }
        if let Some(s) = dom::by_id_select("sf-max-results") {
            s.set_value("0");
        }
        for id in [
            "sf-date-after",
            "sf-date-before",
            "sf-dur-min",
            "sf-dur-max",
            "sf-views-min",
            "sf-views-max",
        ] {
            set_input_val(id, "");
        }
        for id in [
            "sf-exclude-shorts",
            "sf-4k",
            "sf-hd",
            "sf-live",
            "sf-cc",
            "sf-creative-commons",
        ] {
            set_checked(id, false);
        }
        update_filter_toggle_button(&def);
        let st_in = st_clr.clone();
        let q_in = q_clr.clone();
        spawn_local(async move {
            execute_search(&st_in, &q_in, def).await;
        });
    });
}

fn update_filter_toggle_button(f: &SearchFilters) {
    if let Some(btn) = dom::by_id("btn-toggle-search-filters") {
        let cnt = f.active_count();
        let _ = btn.class_list().toggle_with_force("btn-active", cnt > 0);
        if cnt > 0 {
            btn.set_text_content(Some(&format!("⚙ Filters ({cnt})")));
        } else {
            btn.set_text_content(Some("⚙ Filters"));
        }
    }
}

fn read_non_empty_input(id: &str) -> Option<String> {
    dom::by_id_input(id).and_then(|i: HtmlInputElement| {
        let v = i.value().trim().to_string();
        if v.is_empty() { None } else { Some(v) }
    })
}

fn read_filters_from_dom() -> SearchFilters {
    let sort_by = match dom::by_id_select("sf-sort")
        .map(|s| s.value())
        .as_deref()
    {
        Some("uploadDate") => SearchSortBy::UploadDate,
        Some("viewCount") => SearchSortBy::ViewCount,
        Some("rating") => SearchSortBy::Rating,
        _ => SearchSortBy::Relevance,
    };
    let date_after = read_non_empty_input("sf-date-after");
    let date_before = read_non_empty_input("sf-date-before");
    let upload_date = if date_after.is_some() || date_before.is_some() {
        SearchUploadDate::Any
    } else {
        match dom::by_id_select("sf-date")
            .map(|s| s.value())
            .as_deref()
        {
            Some("lastHour") => SearchUploadDate::LastHour,
            Some("today") => SearchUploadDate::Today,
            Some("thisWeek") => SearchUploadDate::ThisWeek,
            Some("thisMonth") => SearchUploadDate::ThisMonth,
            Some("thisYear") => SearchUploadDate::ThisYear,
            _ => SearchUploadDate::Any,
        }
    };
    let result_type = match dom::by_id_select("sf-type")
        .map(|s| s.value())
        .as_deref()
    {
        Some("video") => SearchResultType::Video,
        Some("channel") => SearchResultType::Channel,
        Some("playlist") => SearchResultType::Playlist,
        _ => SearchResultType::All,
    };
    let min_duration_secs = read_non_empty_input("sf-dur-min")
        .as_deref()
        .and_then(parse_minutes_input);
    let max_duration_secs = read_non_empty_input("sf-dur-max")
        .as_deref()
        .and_then(parse_minutes_input);
    let duration = if min_duration_secs.is_some() || max_duration_secs.is_some() {
        SearchDuration::Any
    } else {
        match dom::by_id_select("sf-duration")
            .map(|s| s.value())
            .as_deref()
        {
            Some("short") => SearchDuration::Short,
            Some("medium") => SearchDuration::Medium,
            Some("long") => SearchDuration::Long,
            _ => SearchDuration::Any,
        }
    };
    let max_results = dom::by_id_select("sf-max-results")
        .and_then(|s| s.value().parse::<u32>().ok())
        .filter(|&v| v > 0);
    let min_views = read_non_empty_input("sf-views-min")
        .as_deref()
        .and_then(parse_views_input);
    let max_views = read_non_empty_input("sf-views-max")
        .as_deref()
        .and_then(parse_views_input);

    SearchFilters {
        sort_by,
        upload_date,
        result_type,
        duration,
        date_after,
        date_before,
        max_results,
        min_duration_secs,
        max_duration_secs,
        min_views,
        max_views,
        exclude_shorts: is_checked("sf-exclude-shorts"),
        hd_only: is_checked("sf-hd"),
        four_k_only: is_checked("sf-4k"),
        live_only: is_checked("sf-live"),
        subtitles_only: is_checked("sf-cc"),
        creative_commons_only: is_checked("sf-creative-commons"),
    }
}

async fn execute_search(store: &AppStore, query: &str, filters: SearchFilters) {
    let nav_gen = store.borrow().nav_generation;
    if let Some(body) = dom::by_id("search-body") {
        body.set_class_name("status-banner");
        let msg = if filters.effective_target_results().is_some() {
            "Searching YouTube and scanning pages for matching filters..."
        } else {
            "Searching YouTube..."
        };
        body.set_text_content(Some(msg));
    }

    let opt_filters = if filters.is_default() {
        None
    } else {
        Some(&filters)
    };
    match tauri_ipc::search_videos(query, opt_filters, None).await {
        Ok(res) => {
            if store.borrow().nav_generation != nav_gen {
                return;
            }
            store.borrow_mut().search_results = Some(res);
            paint_results(store);
        }
        Err(e) => {
            if store.borrow().nav_generation != nav_gen {
                return;
            }
            if let Some(body) = dom::by_id("search-body") {
                body.set_class_name("status-banner");
                body.set_text_content(Some(&format!("Search failed: {e}")));
            }
        }
    }
}

fn search_item_id(item: &SearchItem) -> String {
    match item {
        SearchItem::Video(v) => format!("v:{}", v.video_id),
        SearchItem::Channel(c) => format!("c:{}", c.channel_id),
        SearchItem::Playlist(p) => format!("p:{}", p.playlist_id),
    }
}

fn paint_results(store: &AppStore) {
    let Some(body) = dom::by_id("search-body") else {
        return;
    };
    let (res, filters) = {
        let st = store.borrow();
        let Some(r) = st.search_results.clone() else {
            return;
        };
        (r, st.search_filters.clone())
    };

    let mut videos = Vec::new();
    let mut channels = Vec::new();
    let mut playlists = Vec::new();

    for item in &res.items {
        match item {
            SearchItem::Video(v) => videos.push(v.clone()),
            SearchItem::Channel(c) => channels.push(c.clone()),
            SearchItem::Playlist(p) => playlists.push(p.clone()),
        }
    }

    let mut html = String::new();

    // Result summary bar when granular filters or multi-page scanning are active.
    let total_shown = res.items.len();
    if !filters.is_default() || res.pages_scanned > 1 {
        let pages_txt = if res.pages_scanned == 1 {
            "1 page".to_string()
        } else {
            format!("{} pages", res.pages_scanned)
        };
        let detail = if filters.has_client_side_filters() && res.raw_scanned > 0 {
            format!(
                "Showing <strong>{total_shown}</strong> matching results (scanned {pages_txt} • {} items checked)",
                res.raw_scanned
            )
        } else if res.pages_scanned > 1 {
            format!("Showing <strong>{total_shown}</strong> results (fetched {pages_txt})")
        } else {
            format!("Showing <strong>{total_shown}</strong> filtered results")
        };
        html.push_str(&format!(r#"<div class="search-summary-bar">{detail}</div>"#));
    }

    if !channels.is_empty() {
        html.push_str(r#"<div class="settings-grid" style="margin-bottom:18px">"#);
        for c in &channels {
            html.push_str(&format!(
                r#"<div class="card setting-row">
  <div>
    <strong>{name}</strong>
    <div class="video-meta">{subs} {handle}</div>
  </div>
  <button type="button" class="btn" data-channel-id="{cid}">View Channel</button>
</div>"#,
                name = escape_html(&c.name),
                subs = escape_html(c.subscriber_count_text.as_deref().unwrap_or("")),
                handle = escape_html(c.handle.as_deref().unwrap_or("")),
                cid = escape_html(&c.channel_id),
            ));
        }
        html.push_str("</div>");
    }

    if !playlists.is_empty() {
        html.push_str(r#"<div class="settings-grid" style="margin-bottom:18px">"#);
        for p in &playlists {
            let count_txt = p
                .video_count
                .map(|n| format!("{n} videos"))
                .unwrap_or_else(|| "Playlist".to_string());
            html.push_str(&format!(
                r#"<div class="card setting-row">
  <div>
    <strong>📑 {title}</strong>
    <div class="video-meta">{author} • {cnt}</div>
  </div>
  <button type="button" class="btn" data-remote-playlist="{pid}">Open Playlist</button>
</div>"#,
                title = escape_html(&p.title),
                author = escape_html(&p.author),
                cnt = escape_html(&count_txt),
                pid = escape_html(&p.playlist_id),
            ));
        }
        html.push_str("</div>");
    }

    if total_shown == 0 && filters.has_client_side_filters() {
        html.push_str(&format!(
            r#"<div class="status-banner">No videos matched your exact duration/view filters across {} scanned pages ({} items checked).{}</div>"#,
            res.pages_scanned.max(1),
            res.raw_scanned,
            if res.continuation.is_some() {
                " Click \"Scan More Pages\" below or widen your filter range."
            } else {
                " Try widening your filter range."
            }
        ));
    } else if !videos.is_empty() || (channels.is_empty() && playlists.is_empty()) {
        html.push_str(&render_video_collection(
            store,
            &videos,
            &VideoCardOptions::default(),
        ));
    }

    if res.continuation.is_some() {
        let more_label = if filters.has_client_side_filters() {
            "Scan More Pages"
        } else {
            "Load More Results"
        };
        html.push_str(&format!(
            r#"<div class="btn-row" style="justify-content:center;margin-top:20px">
  <button type="button" id="btn-load-more-search" class="btn">{more_label}</button>
</div>"#
        ));
    }

    body.set_class_name("");
    body.set_inner_html(&html);
    bind_video_cards(store, &body);

    for btn in dom::query_all(&body, "[data-channel-id]") {
        let st = store.clone();
        let btn_c = btn.clone();
        dom::on_click(&btn, move |ev| {
            ev.stop_propagation();
            if let Some(cid) = btn_c.get_attribute("data-channel-id") {
                if !cid.is_empty() {
                    navigate(
                        &st,
                        Route::Channel {
                            id_or_handle: cid,
                            sort: ChannelVideoSort::Newest,
                        },
                    );
                }
            }
        });
    }

    for btn in dom::query_all(&body, "[data-remote-playlist]") {
        let st = store.clone();
        let btn_c = btn.clone();
        dom::on_click(&btn, move |_| {
            if let Some(pid) = btn_c.get_attribute("data-remote-playlist") {
                navigate(&st, Route::RemotePlaylist(pid));
            }
        });
    }

    let st_more = store.clone();
    dom::on_click_id("btn-load-more-search", move |_| {
        if let Some(btn) = dom::by_id("btn-load-more-search") {
            let _ = btn.set_attribute("disabled", "true");
            btn.set_text_content(Some("Loading..."));
        }
        let (query, cont, active_filters, nav_gen) = {
            let st = st_more.borrow();
            let Some(ref r) = st.search_results else {
                return;
            };
            (
                r.query.clone(),
                r.continuation.clone(),
                st.search_filters.clone(),
                st.nav_generation,
            )
        };
        let st = st_more.clone();
        spawn_local(async move {
            let opt_f = if active_filters.is_default() {
                None
            } else {
                Some(&active_filters)
            };
            match tauri_ipc::search_videos(&query, opt_f, cont.as_deref()).await {
                Ok(next) => {
                    if st.borrow().nav_generation != nav_gen {
                        return;
                    }
                    if let Some(ref mut cur) = st.borrow_mut().search_results {
                        let mut existing: HashSet<String> =
                            cur.items.iter().map(search_item_id).collect();
                        for item in next.items {
                            if existing.insert(search_item_id(&item)) {
                                cur.items.push(item);
                            }
                        }
                        cur.continuation = next.continuation;
                        cur.pages_scanned = cur.pages_scanned.saturating_add(next.pages_scanned);
                        cur.raw_scanned = cur.raw_scanned.saturating_add(next.raw_scanned);
                    }
                    paint_results(&st);
                }
                Err(e) => {
                    if st.borrow().nav_generation != nav_gen {
                        return;
                    }
                    dom::toast(&format!("Failed to load more search results: {e}"));
                    paint_results(&st);
                }
            }
        });
    });
}
