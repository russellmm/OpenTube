//! Search view: YouTube search with Sort By / Upload Date / Type / Duration filters,
//! Channels, clickable YouTube Playlists, and Videos with pagination.

use wasm_bindgen_futures::spawn_local;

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

fn count_active_filters(f: &SearchFilters) -> usize {
    let mut n = 0;
    if f.sort_by != SearchSortBy::Relevance {
        n += 1;
    }
    if f.upload_date != SearchUploadDate::Any {
        n += 1;
    }
    if f.result_type != SearchResultType::All {
        n += 1;
    }
    if f.duration != SearchDuration::Any {
        n += 1;
    }
    n
}

pub async fn render(store: &AppStore, query: String) {
    let (filters, filters_open) = {
        let st = store.borrow();
        (st.search_filters, st.search_filters_open || !st.search_filters.is_default())
    };
    let active_cnt = count_active_filters(&filters);
    let badge = if active_cnt > 0 {
        format!(" ({active_cnt})")
    } else {
        String::new()
    };

    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div class="view-header">
  <h1>Search: {q}</h1>
  <div class="btn-row" style="margin:0">
    <button type="button" id="btn-toggle-search-filters" class="btn{btn_act}">⚙ Filters{badge}</button>
  </div>
</div>
<div id="search-filters-panel" class="search-filters-panel{panel_cls}">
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
    <label for="sf-duration">Duration</label>
    <select id="sf-duration" class="sort-select">
      <option value="any" {l_any}>Any</option>
      <option value="short" {l_sh}>Under 4 minutes</option>
      <option value="medium" {l_md}>4 – 20 minutes</option>
      <option value="long" {l_lg}>Over 20 minutes</option>
    </select>
  </div>
  <div class="search-filter-actions">
    <button type="button" id="btn-clear-search-filters" class="btn">Clear Filters</button>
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
    ));

    wire_filter_controls(store, &query);
    execute_search(store, &query, filters).await;
}

fn wire_filter_controls(store: &AppStore, query: &str) {
    let st_tog = store.clone();
    dom::on_click_id("btn-toggle-search-filters", move |_| {
        if let Some(panel) = dom::by_id("search-filters-panel") {
            let now_hidden = panel.class_list().toggle("hidden").unwrap_or(false);
            st_tog.borrow_mut().search_filters_open = !now_hidden;
        }
    });

    for id in ["sf-sort", "sf-date", "sf-type", "sf-duration"] {
        let st = store.clone();
        let q = query.to_string();
        dom::on_change_id(id, move |_| {
            let next = read_filters_from_dom();
            st.borrow_mut().search_filters = next;
            update_filter_toggle_button(&next);
            let st_in = st.clone();
            let q_in = q.clone();
            spawn_local(async move {
                execute_search(&st_in, &q_in, next).await;
            });
        });
    }

    let st_clr = store.clone();
    let q_clr = query.to_string();
    dom::on_click_id("btn-clear-search-filters", move |_| {
        let def = SearchFilters::default();
        st_clr.borrow_mut().search_filters = def;
        if let Some(s) = dom::by_id_select("sf-sort") {
            s.set_value("relevance");
        }
        if let Some(s) = dom::by_id_select("sf-date") {
            s.set_value("any");
        }
        if let Some(s) = dom::by_id_select("sf-type") {
            s.set_value("all");
        }
        if let Some(s) = dom::by_id_select("sf-duration") {
            s.set_value("any");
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
        let cnt = count_active_filters(f);
        let _ = btn.class_list().toggle_with_force("btn-active", cnt > 0);
        if cnt > 0 {
            btn.set_text_content(Some(&format!("⚙ Filters ({cnt})")));
        } else {
            btn.set_text_content(Some("⚙ Filters"));
        }
    }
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
    let upload_date = match dom::by_id_select("sf-date")
        .map(|s| s.value())
        .as_deref()
    {
        Some("lastHour") => SearchUploadDate::LastHour,
        Some("today") => SearchUploadDate::Today,
        Some("thisWeek") => SearchUploadDate::ThisWeek,
        Some("thisMonth") => SearchUploadDate::ThisMonth,
        Some("thisYear") => SearchUploadDate::ThisYear,
        _ => SearchUploadDate::Any,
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
    let duration = match dom::by_id_select("sf-duration")
        .map(|s| s.value())
        .as_deref()
    {
        Some("short") => SearchDuration::Short,
        Some("medium") => SearchDuration::Medium,
        Some("long") => SearchDuration::Long,
        _ => SearchDuration::Any,
    };
    SearchFilters {
        sort_by,
        upload_date,
        result_type,
        duration,
    }
}

async fn execute_search(store: &AppStore, query: &str, filters: SearchFilters) {
    if let Some(body) = dom::by_id("search-body") {
        body.set_class_name("status-banner");
        body.set_text_content(Some("Searching YouTube..."));
    }

    let opt_filters = if filters.is_default() {
        None
    } else {
        Some(&filters)
    };
    match tauri_ipc::search_videos(query, opt_filters, None).await {
        Ok(res) => {
            store.borrow_mut().search_results = Some(res);
            paint_results(store);
        }
        Err(e) => {
            if let Some(body) = dom::by_id("search-body") {
                body.set_class_name("status-banner");
                body.set_text_content(Some(&format!("Search failed: {e}")));
            }
        }
    }
}

fn paint_results(store: &AppStore) {
    let Some(body) = dom::by_id("search-body") else {
        return;
    };
    let Some(res) = store.borrow().search_results.clone() else {
        return;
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

    if !videos.is_empty() || (channels.is_empty() && playlists.is_empty()) {
        html.push_str(&render_video_collection(
            store,
            &videos,
            &VideoCardOptions::default(),
        ));
    }

    if res.continuation.is_some() {
        html.push_str(
            r#"<div class="btn-row" style="justify-content:center;margin-top:20px">
  <button type="button" id="btn-load-more-search" class="btn">Load More Results</button>
</div>"#,
        );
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
        let (query, cont) = {
            let st = st_more.borrow();
            let Some(ref r) = st.search_results else {
                return;
            };
            (r.query.clone(), r.continuation.clone())
        };
        let st = st_more.clone();
        spawn_local(async move {
            match tauri_ipc::search_videos(&query, None, cont.as_deref()).await {
                Ok(next) => {
                    if let Some(ref mut cur) = st.borrow_mut().search_results {
                        cur.items.extend(next.items);
                        cur.continuation = next.continuation;
                    }
                    paint_results(&st);
                }
                Err(e) => {
                    dom::toast(&format!("Failed to load more search results: {e}"));
                    paint_results(&st);
                }
            }
        });
    });
}
