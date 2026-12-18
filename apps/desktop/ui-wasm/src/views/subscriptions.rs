//! Subscriptions Feed view: tag filter pills, Grid/List toggle, Load More pagination,
//! manual refresh, and unified File/Folder import actions.

use std::collections::{BTreeSet, HashSet};

use wasm_bindgen_futures::spawn_local;

use ot_domain::{VideoSummary, VideoViewType};

use crate::components::{bind_video_cards, render_video_collection, VideoCardOptions};
use crate::dom;
use crate::fmt::escape_html;
use crate::state::{apply_appearance, AppStore, Route};
use crate::tauri_ipc;

pub async fn render(store: &AppStore, force_refresh: bool) {
    let main = dom::main_el();
    let (list_type, hide_premieres, gen) = {
        let st = store.borrow();
        (
            st.settings.list_type,
            st.settings.hide_upcoming_premieres,
            st.nav_generation,
        )
    };

    let refresh_btn_lbl = if force_refresh {
        "Refreshing..."
    } else {
        "Refresh Feed"
    };
    let refresh_btn_dis = if force_refresh { " disabled" } else { "" };

    main.set_inner_html(&format!(
        r#"<div class="view-header">
  <h1 id="subs-heading">Subscriptions</h1>
  <div class="btn-row" style="margin:0">
    <button type="button" id="btn-subs-hide-premieres" class="btn{prem_cls}" title="Hide upcoming premieres that are not yet viewable">{prem_lbl}</button>
    <button type="button" id="btn-subs-view-toggle" class="btn" title="Toggle Grid / List layout">{view_lbl}</button>
    <button type="button" id="btn-refresh-subs" class="btn"{refresh_btn_dis}>{refresh_btn_lbl}</button>
    <button type="button" id="btn-import-file" class="btn-primary">Import File (.db / .csv / .json / .opml)</button>
    <button type="button" id="btn-import-ft" class="btn">Import FreeTube Folder</button>
  </div>
</div>
<div id="subs-tag-bar" class="tag-filter-bar hidden"></div>
<div id="subs-body" class="status-banner">Loading subscriptions...</div>"#,
        prem_cls = if hide_premieres { " btn-active" } else { "" },
        prem_lbl = if hide_premieres {
            "Premieres Hidden"
        } else {
            "Hide Premieres"
        },
        view_lbl = if list_type == VideoViewType::List {
            "⊞ Grid"
        } else {
            "☰ List"
        }
    ));

    let st_prem = store.clone();
    dom::on_click_id("btn-subs-hide-premieres", move |_| {
        let st = st_prem.clone();
        spawn_local(async move {
            let mut next = st.borrow().settings.clone();
            next.hide_upcoming_premieres = !next.hide_upcoming_premieres;
            if let Ok(saved) = tauri_ipc::save_settings(&next).await {
                let hidden = saved.hide_upcoming_premieres;
                st.borrow_mut().settings = saved;
                if let Some(btn) = dom::by_id("btn-subs-hide-premieres") {
                    let _ = btn.class_list().toggle_with_force("btn-active", hidden);
                    btn.set_text_content(Some(if hidden {
                        "Premieres Hidden"
                    } else {
                        "Hide Premieres"
                    }));
                }
                if let Ok(videos) = tauri_ipc::refresh_subscriptions(false).await {
                    st.borrow_mut().feed_videos = videos;
                }
                paint_feed(&st);
            }
        });
    });

    let st_ref = store.clone();
    dom::on_click_id("btn-refresh-subs", move |_| {
        let st = st_ref.clone();
        spawn_local(async move {
            render(&st, true).await;
        });
    });

    let st_imp = store.clone();
    dom::on_click_id("btn-import-file", move |_| {
        handle_import_file(st_imp.clone());
    });

    let st_ft = store.clone();
    dom::on_click_id("btn-import-ft", move |_| {
        handle_import_freetube(st_ft.clone());
    });

    let st_toggle = store.clone();
    dom::on_click_id("btn-subs-view-toggle", move |_| {
        let st = st_toggle.clone();
        spawn_local(async move {
            let mut next = st.borrow().settings.clone();
            next.list_type = if next.list_type == VideoViewType::List {
                VideoViewType::Grid
            } else {
                VideoViewType::List
            };
            if let Ok(saved) = tauri_ipc::save_settings(&next).await {
                st.borrow_mut().settings = saved;
            }
            if let Some(btn) = dom::by_id("btn-subs-view-toggle") {
                btn.set_text_content(Some(if st.borrow().settings.list_type == VideoViewType::List {
                    "⊞ Grid"
                } else {
                    "☰ List"
                }));
            }
            paint_feed(&st);
        });
    });

    match tauri_ipc::list_subscriptions().await {
        Ok(subs) => {
            store.borrow_mut().subscriptions = subs;
        }
        Err(e) => {
            dom::toast(&format!("Failed to load subscriptions: {e}"));
            return;
        }
    }

    let sub_count = store.borrow().subscriptions.len();
    let Some(body) = dom::by_id("subs-body") else {
        return;
    };

    if sub_count == 0 {
        body.set_class_name("empty-state");
        body.set_inner_html(
            r#"<p>You have no subscribed channels yet.</p>
<p>Search for a channel above, or click <strong>Import File</strong> to import a FreeTube <code>.db</code>, YouTube <code>.csv</code>, <code>.json</code>, or <code>.opml</code> file.</p>"#,
        );
        return;
    }

    body.set_text_content(Some(&if force_refresh {
        format!("Refreshing all {sub_count} subscribed channels...")
    } else {
        format!("Loading feed for {sub_count} subscribed channels...")
    }));

    match tauri_ipc::refresh_subscriptions(force_refresh).await {
        Ok(videos) => {
            if store.borrow().nav_generation != gen {
                return;
            }
            {
                let mut st = store.borrow_mut();
                st.feed_videos = videos;
                st.feed_visible_count = 100;
            }
            if let Some(h) = dom::by_id("subs-heading") {
                h.set_text_content(Some(&format!("Subscriptions ({sub_count} channels)")));
            }
            if let Some(btn) = dom::by_id("btn-refresh-subs") {
                btn.set_text_content(Some("Refresh Feed"));
                let _ = btn.remove_attribute("disabled");
            }
            paint_tag_bar(store);
            paint_feed(store);
            if force_refresh {
                dom::toast("Subscriptions feed refreshed.");
            }
        }
        Err(e) => {
            if let Some(btn) = dom::by_id("btn-refresh-subs") {
                btn.set_text_content(Some("Refresh Feed"));
                let _ = btn.remove_attribute("disabled");
            }
            dom::toast(&format!("Failed to load subscriptions: {e}"));
            body.set_text_content(Some(&format!("Failed to load subscriptions: {e}")));
        }
    }
}

/// Re-renders the Subscriptions feed in place if the user is currently viewing Subscriptions.
pub fn paint_feed_if_visible(store: &AppStore) {
    if store.borrow().route == Route::Subscriptions {
        let sub_count = store.borrow().subscriptions.len();
        if let Some(h) = dom::by_id("subs-heading") {
            if sub_count > 0 {
                h.set_text_content(Some(&format!("Subscriptions ({sub_count} channels)")));
            }
        }
        paint_tag_bar(store);
        paint_feed(store);
    }
}

fn paint_tag_bar(store: &AppStore) {
    let Some(bar) = dom::by_id("subs-tag-bar") else {
        return;
    };
    let (tags, active_tag) = {
        let st = store.borrow();
        let mut set = BTreeSet::new();
        for sub in &st.subscriptions {
            for t in &sub.tags {
                if !t.trim().is_empty() {
                    set.insert(t.trim().to_string());
                }
            }
        }
        (set, st.selected_sub_tag.clone())
    };

    if tags.is_empty() {
        let _ = bar.class_list().add_1("hidden");
        return;
    }

    let mut html = format!(
        "<button type=\"button\" class=\"tag-pill{}\" data-sub-tag=\"\">All</button>",
        if active_tag.is_none() { " active" } else { "" }
    );
    for t in &tags {
        let is_act = active_tag.as_deref() == Some(t.as_str());
        html.push_str(&format!(
            "<button type=\"button\" class=\"tag-pill{}\" data-sub-tag=\"{}\">{}</button>",
            if is_act { " active" } else { "" },
            escape_html(t),
            escape_html(t)
        ));
    }
    bar.set_inner_html(&html);
    let _ = bar.class_list().remove_1("hidden");

    for btn in dom::query_all(&bar, "[data-sub-tag]") {
        let st = store.clone();
        let btn_c = btn.clone();
        dom::on_click(&btn, move |_| {
            let tag = btn_c.get_attribute("data-sub-tag").unwrap_or_default();
            {
                let mut s = st.borrow_mut();
                s.selected_sub_tag = if tag.is_empty() { None } else { Some(tag) };
                s.feed_visible_count = 100;
            }
            paint_tag_bar(&st);
            paint_feed(&st);
        });
    }
}

fn paint_feed(store: &AppStore) {
    let Some(body) = dom::by_id("subs-body") else {
        return;
    };

    let (filtered, visible_count) = {
        let st = store.borrow();
        let filtered: Vec<VideoSummary> = if let Some(ref tag) = st.selected_sub_tag {
            let allowed: HashSet<&str> = st
                .subscriptions
                .iter()
                .filter(|sub| sub.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)))
                .map(|sub| sub.channel_id.as_str())
                .collect();
            st.feed_videos
                .iter()
                .filter(|v| allowed.contains(v.author_id.as_str()))
                .cloned()
                .collect()
        } else {
            st.feed_videos.clone()
        };
        (filtered, st.feed_visible_count)
    };

    let total = filtered.len();
    let shown = visible_count.min(total);
    let mut html = render_video_collection(store, &filtered[..shown], &VideoCardOptions::default());

    if shown < total {
        let remaining = total - shown;
        html.push_str(&format!(
            r#"<div class="btn-row" style="justify-content:center;margin-top:20px">
  <button type="button" id="btn-subs-load-more" class="btn">Load More ({remaining} more)</button>
</div>"#
        ));
    }

    body.set_class_name("");
    body.set_inner_html(&html);
    bind_video_cards(store, &body);

    let st_more = store.clone();
    dom::on_click_id("btn-subs-load-more", move |_| {
        st_more.borrow_mut().feed_visible_count += 100;
        paint_feed(&st_more);
    });
}

pub fn handle_import_file(store: AppStore) {
    spawn_local(async move {
        match tauri_ipc::import_file_dialog().await {
            Ok(Some(report)) => {
                dom::toast(&format!(
                    "Imported {} channels, {} playlists, {} history items, {} settings.",
                    report.subscriptions_imported,
                    report.playlists_imported,
                    report.history_imported,
                    report.settings_imported
                ));
                if let Ok(settings) = tauri_ipc::get_settings().await {
                    apply_appearance(&settings);
                    store.borrow_mut().settings = settings;
                }
                if let Ok(hist) = tauri_ipc::list_history().await {
                    crate::state::sync_watched_from_history(&store, &hist);
                }
                // Silently backfill missing channel avatars (e.g. from CSV/OPML imports).
                if report.subscriptions_imported > 0 {
                    let st_bg = store.clone();
                    spawn_local(async move {
                        if let Ok(subs) = tauri_ipc::backfill_channel_avatars(false).await {
                            st_bg.borrow_mut().subscriptions = subs;
                            if st_bg.borrow().route == Route::Channels {
                                crate::views::channels::refresh_subscribed_channels_grid(&st_bg);
                            }
                        }
                    });
                }
                let route = store.borrow().route.clone();
                if route == Route::Subscriptions {
                    render(&store, true).await;
                } else if route == Route::Channels {
                    crate::views::channels::render_subscribed_channels(&store).await;
                }
            }
            Ok(None) => {}
            Err(e) => dom::toast(&format!("Import failed: {e}")),
        }
    });
}

pub fn handle_import_freetube(store: AppStore) {
    spawn_local(async move {
        match tauri_ipc::import_freetube_dir_dialog().await {
            Ok(Some(report)) => {
                dom::toast(&format!(
                    "Imported {} channels, {} playlists, {} history items, {} settings.",
                    report.subscriptions_imported,
                    report.playlists_imported,
                    report.history_imported,
                    report.settings_imported
                ));
                if let Ok(settings) = tauri_ipc::get_settings().await {
                    apply_appearance(&settings);
                    store.borrow_mut().settings = settings;
                }
                if let Ok(hist) = tauri_ipc::list_history().await {
                    crate::state::sync_watched_from_history(&store, &hist);
                }
                // Silently backfill missing channel avatars (e.g. from CSV/OPML imports).
                if report.subscriptions_imported > 0 {
                    let st_bg = store.clone();
                    spawn_local(async move {
                        if let Ok(subs) = tauri_ipc::backfill_channel_avatars(false).await {
                            st_bg.borrow_mut().subscriptions = subs;
                            if st_bg.borrow().route == Route::Channels {
                                crate::views::channels::refresh_subscribed_channels_grid(&st_bg);
                            }
                        }
                    });
                }
                let route = store.borrow().route.clone();
                if route == Route::Subscriptions {
                    render(&store, true).await;
                } else if route == Route::Channels {
                    crate::views::channels::render_subscribed_channels(&store).await;
                }
            }
            Ok(None) => {}
            Err(e) => dom::toast(&format!("Import failed: {e}")),
        }
    });
}
