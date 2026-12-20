//! Watch History view: sort modes, instant search filter, resume-at-progress,
//! per-video removal, and Clear Local History.

use std::collections::HashMap;

use wasm_bindgen_futures::spawn_local;

use ot_domain::{HistoryEntry, VideoSummary};

use crate::components::{bind_video_cards, render_video_collection, VideoCardOptions};
use crate::dom;
use crate::fmt::escape_html;
use crate::state::{sync_watched_from_history, AppStore};
use crate::tauri_ipc;

pub async fn render(store: &AppStore) {
    let entries = match tauri_ipc::list_history().await {
        Ok(e) => {
            sync_watched_from_history(store, &e);
            e
        }
        Err(err) => {
            dom::toast(&format!("Failed to load history: {err}"));
            return;
        }
    };

    let sort_by = store.borrow().settings.user_history_sort_by.clone();
    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div class="view-header">
  <h1 id="history-heading">Watch History ({cnt})</h1>
  <div class="btn-row" style="margin:0">
    <select id="sel-history-sort" class="sort-select">
      <option value="latest_played_first" {s_lat}>Latest Watched</option>
      <option value="oldest_played_first" {s_old}>Oldest Watched</option>
      <option value="title_asc" {s_title}>Title (A–Z)</option>
    </select>
    <button type="button" id="btn-clear-history" class="btn-danger">Clear Local History</button>
  </div>
</div>
<div class="filter-bar">
  <input id="inp-history-filter" type="search" placeholder="Filter watch history..." />
</div>
<div id="history-grid"></div>"#,
        cnt = entries.len(),
        s_lat = if sort_by == "latest_played_first" { "selected" } else { "" },
        s_old = if sort_by == "oldest_played_first" { "selected" } else { "" },
        s_title = if sort_by == "title_asc" { "selected" } else { "" },
    ));

    let entries_rc = std::rc::Rc::new(std::cell::RefCell::new(entries));

    paint_history(store, &entries_rc.borrow(), "");

    let st_filter = store.clone();
    let ent_filter = entries_rc.clone();
    dom::on_input_id("inp-history-filter", move |_| {
        let q = dom::by_id_input("inp-history-filter")
            .map(|i| i.value())
            .unwrap_or_default();
        paint_history(&st_filter, &ent_filter.borrow(), &q);
    });

    let st_sort = store.clone();
    let ent_sort = entries_rc.clone();
    dom::on_change_id("sel-history-sort", move |_| {
        if let Some(sel) = dom::by_id_select("sel-history-sort") {
            let val = sel.value();
            let st = st_sort.clone();
            let ent = ent_sort.clone();
            spawn_local(async move {
                let mut next = st.borrow().settings.clone();
                next.user_history_sort_by = val;
                if let Ok(saved) = tauri_ipc::save_settings(&next).await {
                    st.borrow_mut().settings = saved;
                }
                let q = dom::by_id_input("inp-history-filter")
                    .map(|i| i.value())
                    .unwrap_or_default();
                paint_history(&st, &ent.borrow(), &q);
            });
        }
    });

    let st_clr = store.clone();
    dom::on_click_id("btn-clear-history", move |_| {
        let st = st_clr.clone();
        crate::components::show_confirm_modal(
            "Clear Watch History",
            "Clear all local OpenTube watch history?",
            "Clear History",
            true,
            move || {
                spawn_local(async move {
                    if tauri_ipc::clear_history().await.is_ok() {
                        st.borrow_mut().watched_videos.clear();
                        dom::toast("Local watch history cleared.");
                        render(&st).await;
                    }
                });
            },
        );
    });
}

fn paint_history(store: &AppStore, entries: &[HistoryEntry], query: &str) {
    let Some(container) = dom::by_id("history-grid") else {
        return;
    };
    let q = query.trim().to_ascii_lowercase();
    let sort_by = store.borrow().settings.user_history_sort_by.clone();

    let mut filtered: Vec<HistoryEntry> = entries
        .iter()
        .filter(|e| {
            q.is_empty()
                || e.title.to_ascii_lowercase().contains(&q)
                || e.author.to_ascii_lowercase().contains(&q)
        })
        .cloned()
        .collect();

    match sort_by.as_str() {
        "oldest_played_first" => filtered.sort_by_key(|e| e.time_watched),
        "title_asc" => filtered.sort_by_key(|a| a.title.to_lowercase()),
        _ => filtered.sort_by_key(|e| std::cmp::Reverse(e.time_watched)),
    }

    let progress_map: HashMap<String, f64> = filtered
        .iter()
        .map(|e| (e.video_id.clone(), e.watch_progress))
        .collect();

    let summaries: Vec<VideoSummary> = filtered
        .iter()
        .map(|e| VideoSummary {
            video_id: e.video_id.clone(),
            title: e.title.clone(),
            author: e.author.clone(),
            author_id: e.author_id.clone(),
            length_seconds: e.length_seconds,
            view_count: None,
            published: e.published,
            published_text: None,
            thumbnail_url: None,
            is_live: false,
            is_upcoming: false,
        })
        .collect();

    container.set_inner_html(&render_video_collection(
        store,
        &summaries,
        &VideoCardOptions {
            progress_map: Some(&progress_map),
            remove_attr: Some("data-rem-history"),
            remove_label: "Remove from history",
            dim_watched: false,
        },
    ));
    bind_video_cards(store, &container);

    for btn in dom::query_all(&container, "[data-rem-history]") {
        let st = store.clone();
        let btn_c = btn.clone();
        dom::on_click(&btn, move |ev| {
            ev.stop_propagation();
            let Some(vid) = btn_c.get_attribute("data-rem-history") else {
                return;
            };
            let st_in = st.clone();
            spawn_local(async move {
                match tauri_ipc::remove_history_item(&vid).await {
                    Ok(updated) => {
                        sync_watched_from_history(&st_in, &updated);
                        if let Some(h) = dom::by_id("history-heading") {
                            h.set_text_content(Some(&format!(
                                "Watch History ({})",
                                updated.len()
                            )));
                        }
                        let q = dom::by_id_input("inp-history-filter")
                            .map(|i| i.value())
                            .unwrap_or_default();
                        paint_history(&st_in, &updated, &q);
                        dom::toast(&format!("Removed {} from history.", escape_html(&vid)));
                    }
                    Err(e) => dom::toast(&format!("Could not remove item: {e}")),
                }
            });
        });
    }
}
