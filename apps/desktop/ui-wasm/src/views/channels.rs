//! Subscribed Channels management view (circular-avatar tile grid, search, tag filter,
//! edit tags, automatic avatar backfill, export) and individual Channel view
//! (Home, Videos with Sort By Newest/Most Popular/Oldest + Load More, and About tabs).

use std::collections::BTreeSet;

use wasm_bindgen_futures::spawn_local;

use ot_domain::{ChannelTab, ChannelVideoSort};

use crate::components::{
    bind_video_cards, render_video_collection, show_prompt_modal, VideoCardOptions,
};
use crate::dom;
use crate::fmt::escape_html;
use crate::state::{confirm_unsubscribe_then, AppStore, Route};
use crate::tauri_ipc;
use crate::views::navigate;
use crate::views::subscriptions::handle_import_file;

// -----------------------------------------------------------------------------
// Subscribed Channels List View
// -----------------------------------------------------------------------------

pub async fn render_subscribed_channels(store: &AppStore) {
    match tauri_ipc::list_subscriptions().await {
        Ok(subs) => store.borrow_mut().subscriptions = subs,
        Err(e) => {
            dom::toast(&format!("Failed to load channels: {e}"));
            return;
        }
    }

    let count = store.borrow().subscriptions.len();
    let filter_val = store.borrow().channel_filter_query.clone();

    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div class="view-header">
  <h1>Subscribed Channels ({count})</h1>
  <div class="btn-row" style="margin:0">
    <button type="button" id="btn-ch-import-file" class="btn-primary">Import (.db / .csv / .json / .opml)</button>
    <button type="button" id="btn-refresh-avatars" class="btn" title="Fetch missing channel pictures from YouTube">Refresh Avatars</button>
    <button type="button" id="btn-export-csv" class="btn">Export CSV</button>
    <button type="button" id="btn-export-opml" class="btn">Export OPML</button>
  </div>
</div>
<div class="channels-search-wrap">
  <input id="inp-ch-filter" type="search" placeholder="Search Channels..." value="{filter}" />
  <div id="ch-tag-pills" class="tag-filter-bar" style="margin:0"></div>
</div>
<div id="channels-count" class="channels-count-label"></div>
<div id="channels-list" class="channel-tile-grid"></div>"#,
        filter = escape_html(&filter_val)
    ));

    let st_imp = store.clone();
    dom::on_click_id("btn-ch-import-file", move |_| {
        handle_import_file(st_imp.clone());
    });

    let st_av = store.clone();
    dom::on_click_id("btn-refresh-avatars", move |_| {
        trigger_avatar_backfill(st_av.clone(), false, true);
    });

    dom::on_click_id("btn-export-csv", |_| {
        spawn_local(async move {
            if let Ok(true) = tauri_ipc::export_csv_dialog().await {
                dom::toast("Exported subscriptions CSV.");
            }
        });
    });

    dom::on_click_id("btn-export-opml", |_| {
        spawn_local(async move {
            if let Ok(true) = tauri_ipc::export_opml_dialog().await {
                dom::toast("Exported subscriptions OPML.");
            }
        });
    });

    let st_inp = store.clone();
    dom::on_input_id("inp-ch-filter", move |_| {
        if let Some(inp) = dom::by_id_input("inp-ch-filter") {
            st_inp.borrow_mut().channel_filter_query = inp.value();
            paint_subscribed_channels_list(&st_inp);
        }
    });

    paint_channel_tag_pills(store);
    paint_subscribed_channels_list(store);

    // Automatically backfill any missing avatars (e.g. from CSV/OPML imports) silently in background.
    let missing = store
        .borrow()
        .subscriptions
        .iter()
        .filter(|s| s.thumbnail_url.as_deref().is_none_or(|u| u.trim().is_empty()))
        .count();
    if missing > 0 {
        trigger_avatar_backfill(store.clone(), false, false);
    }
}

pub fn refresh_subscribed_channels_grid(store: &AppStore) {
    paint_channel_tag_pills(store);
    paint_subscribed_channels_list(store);
}

fn trigger_avatar_backfill(store: AppStore, force: bool, notify: bool) {
    if store.borrow().avatar_backfill_running {
        if notify {
            dom::toast("Channel avatar refresh is already running...");
        }
        return;
    }

    let missing_before = store
        .borrow()
        .subscriptions
        .iter()
        .filter(|s| s.thumbnail_url.as_deref().is_none_or(|u| u.trim().is_empty()))
        .count();

    // If user clicked the manual button when all channels already have avatars, force a fresh pass.
    let effective_force = force || (notify && missing_before == 0);
    store.borrow_mut().avatar_backfill_running = true;

    if let Some(btn) = dom::by_id("btn-refresh-avatars") {
        let _ = btn.set_attribute("disabled", "true");
        btn.set_text_content(Some("Fetching Avatars..."));
    }
    if notify {
        if effective_force {
            dom::toast("Refreshing channel avatars...");
        } else {
            dom::toast(&format!("Fetching {missing_before} missing channel avatar(s)..."));
        }
    }

    spawn_local(async move {
        let res = tauri_ipc::backfill_channel_avatars(effective_force).await;
        store.borrow_mut().avatar_backfill_running = false;
        if let Some(btn) = dom::by_id("btn-refresh-avatars") {
            let _ = btn.remove_attribute("disabled");
            btn.set_text_content(Some("Refresh Avatars"));
        }
        match res {
            Ok(subs) => {
                let missing_after = subs
                    .iter()
                    .filter(|s| s.thumbnail_url.as_deref().is_none_or(|u| u.trim().is_empty()))
                    .count();
                store.borrow_mut().subscriptions = subs;
                if store.borrow().route == Route::Channels {
                    paint_subscribed_channels_list(&store);
                }
                if notify {
                    let filled = missing_before.saturating_sub(missing_after);
                    if effective_force {
                        dom::toast("Channel avatars refreshed.");
                    } else if filled > 0 {
                        dom::toast(&format!("Updated {filled} channel avatar(s)."));
                    } else {
                        dom::toast("All channel avatars are up to date.");
                    }
                }
            }
            Err(e) => {
                if notify {
                    dom::toast(&format!("Avatar refresh failed: {e}"));
                }
            }
        }
    });
}

fn paint_channel_tag_pills(store: &AppStore) {
    let Some(bar) = dom::by_id("ch-tag-pills") else {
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
        (set, st.channel_filter_tag.clone())
    };

    if tags.is_empty() {
        bar.set_inner_html("");
        return;
    }

    let mut html = format!(
        "<button type=\"button\" class=\"tag-pill{}\" data-ch-tag=\"\">All</button>",
        if active_tag.is_none() { " active" } else { "" }
    );
    for t in &tags {
        let active = active_tag.as_deref() == Some(t.as_str());
        html.push_str(&format!(
            "<button type=\"button\" class=\"tag-pill{}\" data-ch-tag=\"{}\">{}</button>",
            if active { " active" } else { "" },
            escape_html(t),
            escape_html(t)
        ));
    }
    bar.set_inner_html(&html);

    for btn in dom::query_all(&bar, "[data-ch-tag]") {
        let st = store.clone();
        let btn_c = btn.clone();
        dom::on_click(&btn, move |_| {
            let tag = btn_c.get_attribute("data-ch-tag").unwrap_or_default();
            st.borrow_mut().channel_filter_tag = if tag.is_empty() { None } else { Some(tag) };
            paint_channel_tag_pills(&st);
            paint_subscribed_channels_list(&st);
        });
    }
}

fn paint_subscribed_channels_list(store: &AppStore) {
    let Some(list_el) = dom::by_id("channels-list") else {
        return;
    };
    let filtered = {
        let st = store.borrow();
        let q = st.channel_filter_query.trim().to_ascii_lowercase();
        let tag = st.channel_filter_tag.clone();
        st.subscriptions
            .iter()
            .filter(|sub| {
                let tag_ok = tag.as_deref().is_none_or(|t| {
                    sub.tags.iter().any(|x| x.eq_ignore_ascii_case(t))
                });
                let q_ok = q.is_empty()
                    || sub.name.to_ascii_lowercase().contains(&q)
                    || sub.tags.iter().any(|x| x.to_ascii_lowercase().contains(&q));
                tag_ok && q_ok
            })
            .cloned()
            .collect::<Vec<_>>()
    };

    if let Some(cnt_el) = dom::by_id("channels-count") {
        cnt_el.set_text_content(Some(&format!("{} channel(s) found.", filtered.len())));
    }

    if filtered.is_empty() {
        list_el.set_inner_html(
            r#"<div class="empty-state" style="grid-column:1/-1">No subscribed channels match.</div>"#,
        );
        return;
    }

    let html: String = filtered
        .iter()
        .map(|sub| {
            let initial = sub
                .name
                .trim()
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".to_string());
            let avatar_html = match sub.thumbnail_url.as_deref().filter(|u| !u.is_empty()) {
                Some(url) => format!(
                    r#"<img class="channel-tile-img" src="{url}" alt="{name}" loading="lazy" />"#,
                    url = escape_html(url),
                    name = escape_html(&sub.name),
                ),
                None => format!(
                    r#"<div class="channel-tile-fallback">{init}</div>"#,
                    init = escape_html(&initial),
                ),
            };
            let tags_html = if sub.tags.is_empty() {
                String::new()
            } else {
                format!(
                    "<div class=\"channel-tile-tags\">{}</div>",
                    sub.tags
                        .iter()
                        .map(|t| format!(
                            "<span class=\"channel-tile-tag\">{}</span>",
                            escape_html(t)
                        ))
                        .collect::<String>()
                )
            };
            format!(
                r#"<article class="channel-tile">
  <div class="channel-tile-avatar" data-open-channel="{id}" title="Open {name}">
    {avatar_html}
  </div>
  <div class="channel-tile-name" data-open-channel="{id}" title="{name}">{name}</div>
  {tags_html}
  <div class="channel-tile-actions">
    <button type="button" class="tile-unsub-btn" data-unsub-id="{id}">Unsubscribe</button>
    <button type="button" class="tile-tags-btn" data-edit-tags="{id}" title="Edit channel tags">▾</button>
  </div>
</article>"#,
                id = escape_html(&sub.channel_id),
                name = escape_html(&sub.name),
            )
        })
        .collect();

    list_el.set_inner_html(&html);

    for el in dom::query_all(&list_el, "[data-open-channel]") {
        let st = store.clone();
        let el_c = el.clone();
        dom::on_click(&el, move |_| {
            if let Some(id) = el_c.get_attribute("data-open-channel") {
                navigate(
                    &st,
                    Route::Channel {
                        id_or_handle: id,
                        sort: ChannelVideoSort::Newest,
                    },
                );
            }
        });
    }

    for el in dom::query_all(&list_el, "[data-edit-tags]") {
        let st = store.clone();
        let el_c = el.clone();
        dom::on_click(&el, move |_| {
            let Some(cid) = el_c.get_attribute("data-edit-tags") else {
                return;
            };
            let current = st
                .borrow()
                .subscriptions
                .iter()
                .find(|s| s.channel_id == cid)
                .map(|s| s.tags.join(", "))
                .unwrap_or_default();
            let st_in = st.clone();
            show_prompt_modal(
                "Edit Channel Tags",
                "Comma-separated tags for this channel:",
                &current,
                "e.g. Tech, Music, Tutorials",
                "Save Tags",
                move |input| {
                    let tags: Vec<String> = input
                        .split(',')
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .collect();
                    spawn_local(async move {
                        match tauri_ipc::update_subscription_tags(&cid, &tags).await {
                            Ok(subs) => {
                                st_in.borrow_mut().subscriptions = subs;
                                dom::toast("Updated channel tags.");
                                paint_channel_tag_pills(&st_in);
                                paint_subscribed_channels_list(&st_in);
                            }
                            Err(e) => dom::toast(&format!("Failed to update tags: {e}")),
                        }
                    });
                },
            );
        });
    }

    for el in dom::query_all(&list_el, "[data-unsub-id]") {
        let st = store.clone();
        let el_c = el.clone();
        dom::on_click(&el, move |_| {
            let Some(cid) = el_c.get_attribute("data-unsub-id") else {
                return;
            };
            let name = st
                .borrow()
                .subscriptions
                .iter()
                .find(|s| s.channel_id == cid)
                .map(|s| s.name.clone())
                .unwrap_or_default();
            let st_in = st.clone();
            let name_toast = name.clone();
            confirm_unsubscribe_then(&st, &name, move || {
                spawn_local(async move {
                    match tauri_ipc::unsubscribe_channel(&cid).await {
                        Ok(subs) => {
                            st_in.borrow_mut().subscriptions = subs;
                            if name_toast.is_empty() {
                                dom::toast("Unsubscribed.");
                            } else {
                                dom::toast(&format!("Unsubscribed from {name_toast}"));
                            }
                            render_subscribed_channels(&st_in).await;
                        }
                        Err(e) => dom::toast(&format!("Unsubscribe failed: {e}")),
                    }
                });
            });
        });
    }
}

// -----------------------------------------------------------------------------
// Individual Channel View (Home / Videos / About Tabs)
// -----------------------------------------------------------------------------

pub async fn render_channel(store: &AppStore, id_or_handle: String, sort: ChannelVideoSort) {
    {
        let mut st = store.borrow_mut();
        st.channel_tab = ChannelTab::Videos;
        st.channel_home = None;
        st.channel_about = None;
    }

    let main = dom::main_el();
    main.set_inner_html(r#"<div class="status-banner">Loading channel...</div>"#);

    match tauri_ipc::get_channel(&id_or_handle, sort, None, None).await {
        Ok(ch) => {
            store.borrow_mut().channel = Some(ch);
            if let Ok(subs) = tauri_ipc::list_subscriptions().await {
                store.borrow_mut().subscriptions = subs;
            }
            paint_channel_view(store);
        }
        Err(e) => {
            main.set_inner_html(&format!(
                "<div class=\"status-banner\">Failed to load channel: {}</div>",
                escape_html(&e)
            ));
        }
    }
}

fn sort_to_str(s: ChannelVideoSort) -> &'static str {
    match s {
        ChannelVideoSort::Newest => "newest",
        ChannelVideoSort::MostPopular => "mostPopular",
        ChannelVideoSort::Oldest => "oldest",
    }
}

fn str_to_sort(s: &str) -> ChannelVideoSort {
    match s {
        "mostPopular" => ChannelVideoSort::MostPopular,
        "oldest" => ChannelVideoSort::Oldest,
        _ => ChannelVideoSort::Newest,
    }
}

fn paint_channel_view(store: &AppStore) {
    let (ch, active_tab, is_subbed, hide_subs) = {
        let st = store.borrow();
        let Some(ch) = st.channel.clone() else {
            return;
        };
        let is_subbed = st
            .subscriptions
            .iter()
            .any(|s| s.channel_id == ch.channel_id);
        (
            ch,
            st.channel_tab,
            is_subbed,
            st.settings.hide_channel_subscriptions,
        )
    };

    let mut meta_bits = Vec::new();
    if let Some(ref handle) = ch.handle {
        meta_bits.push(format!("<span>{}</span>", escape_html(handle)));
    }
    if !hide_subs {
        if let Some(ref subs) = ch.subscriber_count_text {
            meta_bits.push(format!("<span>{}</span>", escape_html(subs)));
        }
    }

    let avatar_html = ch
        .avatar_url
        .as_deref()
        .map(|u| {
            format!(
                "<img class=\"channel-avatar\" src=\"{}\" alt=\"\" />",
                escape_html(u)
            )
        })
        .unwrap_or_default();

    let cur_sort = sort_to_str(ch.sort);
    let sort_control_html = if active_tab == ChannelTab::Videos {
        format!(
            r#"<div class="channel-sort-control">
    <label for="sel-channel-sort" class="sort-label">⇅ Sort By</label>
    <select id="sel-channel-sort" class="sort-select">
      <option value="newest" {sel_n}>Newest</option>
      <option value="mostPopular" {sel_p}>Most Popular</option>
      <option value="oldest" {sel_o}>Oldest</option>
    </select>
  </div>"#,
            sel_n = if cur_sort == "newest" { "selected" } else { "" },
            sel_p = if cur_sort == "mostPopular" { "selected" } else { "" },
            sel_o = if cur_sort == "oldest" { "selected" } else { "" },
        )
    } else {
        String::new()
    };

    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div class="view-header">
  <div class="channel-header-info">
    {avatar_html}
    <div>
      <h1>{name}</h1>
      <div class="video-meta">{meta}</div>
    </div>
  </div>
  <button type="button" id="btn-sub-toggle" class="{sub_cls}">{sub_lbl}</button>
</div>
<div class="channel-controls-bar">
  <nav class="channel-tabs" role="tablist">
    <button type="button" class="channel-tab{t_home}" data-ch-tab="home">Home</button>
    <button type="button" class="channel-tab{t_videos}" data-ch-tab="videos">Videos</button>
    <button type="button" class="channel-tab{t_about}" data-ch-tab="about">About</button>
  </nav>
  {sort_control_html}
</div>
<div id="channel-tab-body"></div>"#,
        name = escape_html(&ch.name),
        meta = meta_bits.join(" <span class=\"meta-dot\">•</span> "),
        sub_cls = if is_subbed { "btn-danger" } else { "btn-primary" },
        sub_lbl = if is_subbed { "Unsubscribe" } else { "Subscribe" },
        t_home = if active_tab == ChannelTab::Home { " active" } else { "" },
        t_videos = if active_tab == ChannelTab::Videos { " active" } else { "" },
        t_about = if active_tab == ChannelTab::About { " active" } else { "" },
    ));

    // Wire tab buttons
    for btn in dom::query_all(&main, "[data-ch-tab]") {
        let st = store.clone();
        let btn_c = btn.clone();
        dom::on_click(&btn, move |_| {
            let next_tab = match btn_c.get_attribute("data-ch-tab").as_deref() {
                Some("home") => ChannelTab::Home,
                Some("about") => ChannelTab::About,
                _ => ChannelTab::Videos,
            };
            if st.borrow().channel_tab != next_tab {
                st.borrow_mut().channel_tab = next_tab;
                paint_channel_view(&st);
            }
        });
    }

    // Wire subscribe toggle
    let st_sub = store.clone();
    let cid = ch.channel_id.clone();
    let cname = ch.name.clone();
    let cavatar = ch.avatar_url.clone();
    dom::on_click_id("btn-sub-toggle", move |_| {
        let st = st_sub.clone();
        let cid = cid.clone();
        let cname = cname.clone();
        let cavatar = cavatar.clone();
        let currently_subbed = st
            .borrow()
            .subscriptions
            .iter()
            .any(|s| s.channel_id == cid);
        if currently_subbed {
            let st_unsub = st.clone();
            let cname_unsub = cname.clone();
            confirm_unsubscribe_then(&st, &cname, move || {
                spawn_local(async move {
                    match tauri_ipc::unsubscribe_channel(&cid).await {
                        Ok(subs) => {
                            st_unsub.borrow_mut().subscriptions = subs;
                            dom::toast(&format!("Unsubscribed from {cname_unsub}"));
                            paint_channel_view(&st_unsub);
                        }
                        Err(e) => dom::toast(&format!("Unsubscribe failed: {e}")),
                    }
                });
            });
        } else {
            spawn_local(async move {
                match tauri_ipc::subscribe_channel(&cid, &cname, cavatar.as_deref()).await {
                    Ok(subs) => {
                        st.borrow_mut().subscriptions = subs;
                        dom::toast(&format!("Subscribed to {cname}"));
                        paint_channel_view(&st);
                    }
                    Err(e) => dom::toast(&format!("Subscribe failed: {e}")),
                }
            });
        }
    });

    match active_tab {
        ChannelTab::Home => paint_channel_home_tab(store),
        ChannelTab::Videos => {
            wire_channel_sort_dropdown(store);
            paint_channel_videos_tab(store);
        }
        ChannelTab::About => paint_channel_about_tab(store),
    }
}

fn wire_channel_sort_dropdown(store: &AppStore) {
    let st_sort = store.clone();
    dom::on_change_id("sel-channel-sort", move |_| {
        let Some(sel) = dom::by_id_select("sel-channel-sort") else {
            return;
        };
        let next_sort = str_to_sort(&sel.value());
        sel.set_disabled(true);
        if let Some(v_el) = dom::by_id("channel-tab-body") {
            v_el.set_inner_html(r#"<div class="status-banner">Sorting videos...</div>"#);
        }

        let (cid, cname, token) = {
            let st = st_sort.borrow();
            let Some(ref ch) = st.channel else {
                return;
            };
            (
                ch.channel_id.clone(),
                ch.name.clone(),
                ch.sort_tokens.token_for(next_sort).map(ToString::to_string),
            )
        };

        let st = st_sort.clone();
        spawn_local(async move {
            match tauri_ipc::get_channel(&cid, next_sort, token.as_deref(), Some(&cname)).await {
                Ok(page) => {
                    if let Some(ref mut ch) = st.borrow_mut().channel {
                        ch.sort = next_sort;
                        ch.videos = page.videos;
                        ch.continuation = page.continuation;
                        ch.sort_tokens.merge_from(page.sort_tokens);
                    }
                    if st.borrow().channel_tab == ChannelTab::Videos {
                        paint_channel_videos_tab(&st);
                    }
                }
                Err(e) => {
                    dom::toast(&format!("Failed to sort channel videos: {e}"));
                    if let Some(sel) = dom::by_id_select("sel-channel-sort") {
                        if let Some(ref ch) = st.borrow().channel {
                            sel.set_value(sort_to_str(ch.sort));
                        }
                    }
                    if st.borrow().channel_tab == ChannelTab::Videos {
                        paint_channel_videos_tab(&st);
                    }
                }
            }
            if let Some(sel) = dom::by_id_select("sel-channel-sort") {
                sel.set_disabled(false);
            }
        });
    });
}

fn paint_channel_videos_tab(store: &AppStore) {
    let Some(container) = dom::by_id("channel-tab-body") else {
        return;
    };
    let (videos, has_more) = {
        let st = store.borrow();
        let Some(ref ch) = st.channel else {
            return;
        };
        (ch.videos.clone(), ch.continuation.is_some())
    };

    let mut html = render_video_collection(store, &videos, &VideoCardOptions::default());
    if has_more {
        html.push_str(
            r#"<div class="btn-row" style="justify-content:center;margin-top:20px">
  <button type="button" id="btn-load-more-channel" class="btn">Load More Videos</button>
</div>"#,
        );
    }
    container.set_inner_html(&html);
    bind_video_cards(store, &container);

    let st_more = store.clone();
    dom::on_click_id("btn-load-more-channel", move |_| {
        if let Some(btn) = dom::by_id("btn-load-more-channel") {
            let _ = btn.set_attribute("disabled", "true");
            btn.set_text_content(Some("Loading..."));
        }
        let (cid, cname, sort, cont) = {
            let st = st_more.borrow();
            let Some(ref ch) = st.channel else {
                return;
            };
            (
                ch.channel_id.clone(),
                ch.name.clone(),
                ch.sort,
                ch.continuation.clone(),
            )
        };
        let st = st_more.clone();
        spawn_local(async move {
            match tauri_ipc::get_channel(&cid, sort, cont.as_deref(), Some(&cname)).await {
                Ok(next) => {
                    if let Some(ref mut ch) = st.borrow_mut().channel {
                        ch.videos.extend(next.videos);
                        ch.continuation = next.continuation;
                    }
                    if st.borrow().channel_tab == ChannelTab::Videos {
                        paint_channel_videos_tab(&st);
                    }
                }
                Err(e) => {
                    dom::toast(&format!("Failed to load more videos: {e}"));
                    if st.borrow().channel_tab == ChannelTab::Videos {
                        paint_channel_videos_tab(&st);
                    }
                }
            }
        });
    });
}

fn paint_channel_home_tab(store: &AppStore) {
    let Some(container) = dom::by_id("channel-tab-body") else {
        return;
    };

    let cached = store.borrow().channel_home.clone();
    if let Some(home) = cached {
        render_channel_home_content(store, &container, &home);
        return;
    }

    container.set_inner_html(r#"<div class="status-banner">Loading channel home...</div>"#);

    let (cid, cname) = {
        let st = store.borrow();
        let Some(ref ch) = st.channel else {
            return;
        };
        (ch.channel_id.clone(), ch.name.clone())
    };

    let st = store.clone();
    spawn_local(async move {
        match tauri_ipc::get_channel_home(&cid, Some(&cname)).await {
            Ok(home) => {
                st.borrow_mut().channel_home = Some(home.clone());
                if st.borrow().channel_tab == ChannelTab::Home {
                    if let Some(el) = dom::by_id("channel-tab-body") {
                        render_channel_home_content(&st, &el, &home);
                    }
                }
            }
            Err(e) => {
                if st.borrow().channel_tab == ChannelTab::Home {
                    if let Some(el) = dom::by_id("channel-tab-body") {
                        el.set_inner_html(&format!(
                            "<div class=\"status-banner\">Failed to load Home tab: {}</div>",
                            escape_html(&e)
                        ));
                    }
                }
            }
        }
    });
}

fn render_channel_home_content(
    store: &AppStore,
    container: &web_sys::Element,
    home: &ot_domain::ChannelHome,
) {
    if home.featured_video.is_none() && home.shelves.is_empty() {
        container.set_inner_html(
            r#"<div class="empty-state">This channel has no featured home shelves. Check the Videos tab.</div>"#,
        );
        return;
    }

    let mut html = String::new();
    if let Some(ref feat) = home.featured_video {
        html.push_str(r#"<section class="channel-home-shelf">
  <h2 class="shelf-title">Featured</h2>"#);
        html.push_str(&render_video_collection(
            store,
            std::slice::from_ref(feat),
            &VideoCardOptions::default(),
        ));
        html.push_str("</section>");
    }

    for shelf in &home.shelves {
        let sub_html = shelf
            .subtitle
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| format!("<p class=\"shelf-subtitle\">{}</p>", escape_html(s)))
            .unwrap_or_default();
        html.push_str(&format!(
            r#"<section class="channel-home-shelf">
  <h2 class="shelf-title">{title}</h2>
  {sub_html}"#,
            title = escape_html(&shelf.title),
        ));
        html.push_str(&render_video_collection(
            store,
            &shelf.videos,
            &VideoCardOptions::default(),
        ));
        html.push_str("</section>");
    }

    container.set_inner_html(&html);
    bind_video_cards(store, container);
}

fn paint_channel_about_tab(store: &AppStore) {
    let Some(container) = dom::by_id("channel-tab-body") else {
        return;
    };

    let cached = store.borrow().channel_about.clone();
    if let Some(about) = cached {
        render_channel_about_content(store, &container, &about);
        return;
    }

    container.set_inner_html(r#"<div class="status-banner">Loading channel info...</div>"#);

    let (cid, about_token) = {
        let st = store.borrow();
        let Some(ref ch) = st.channel else {
            return;
        };
        (ch.channel_id.clone(), ch.about_token.clone())
    };

    let st = store.clone();
    spawn_local(async move {
        match tauri_ipc::get_channel_about(&cid, about_token.as_deref()).await {
            Ok(about) => {
                st.borrow_mut().channel_about = Some(about.clone());
                if st.borrow().channel_tab == ChannelTab::About {
                    if let Some(el) = dom::by_id("channel-tab-body") {
                        render_channel_about_content(&st, &el, &about);
                    }
                }
            }
            Err(e) => {
                if st.borrow().channel_tab == ChannelTab::About {
                    if let Some(el) = dom::by_id("channel-tab-body") {
                        el.set_inner_html(&format!(
                            "<div class=\"status-banner\">Failed to load About tab: {}</div>",
                            escape_html(&e)
                        ));
                    }
                }
            }
        }
    });
}

fn render_channel_about_content(
    store: &AppStore,
    container: &web_sys::Element,
    about: &ot_domain::ChannelAbout,
) {
    let hide_subs = store.borrow().settings.hide_channel_subscriptions;
    let desc_text = about
        .description
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("No channel description provided.");

    let mut stat_rows = Vec::new();
    if let Some(ref joined) = about.joined_date_text {
        stat_rows.push(format!("<div class=\"about-stat-row\">📅 {}</div>", escape_html(joined)));
    }
    if !hide_subs {
        if let Some(ref subs) = about.subscriber_count_text {
            stat_rows.push(format!("<div class=\"about-stat-row\">👥 {}</div>", escape_html(subs)));
        }
    }
    if let Some(ref videos) = about.video_count_text {
        stat_rows.push(format!("<div class=\"about-stat-row\">🎬 {}</div>", escape_html(videos)));
    }
    if let Some(ref views) = about.view_count_text {
        stat_rows.push(format!("<div class=\"about-stat-row\">👁 {}</div>", escape_html(views)));
    }
    if let Some(ref country) = about.country {
        stat_rows.push(format!("<div class=\"about-stat-row\">🌍 {}</div>", escape_html(country)));
    }

    let url_display = about
        .canonical_url
        .clone()
        .unwrap_or_else(|| format!("https://www.youtube.com/channel/{}", about.channel_id));

    let links_html = if about.links.is_empty() {
        String::new()
    } else {
        let items: String = about
            .links
            .iter()
            .map(|l| {
                let disp = l.display_url.as_deref().unwrap_or(&l.url);
                format!(
                    r#"<button type="button" class="about-link-item" data-ext-url="{url}">
  <strong>{title}</strong>
  <span class="video-meta">{disp}</span>
</button>"#,
                    url = escape_html(&l.url),
                    title = escape_html(&l.title),
                    disp = escape_html(disp),
                )
            })
            .collect();
        format!(
            r#"<div class="card about-section">
  <h3>Links</h3>
  <div class="channel-about-links">{items}</div>
</div>"#
        )
    };

    container.set_inner_html(&format!(
        r#"<div class="channel-about-grid">
  <div class="channel-about-main">
    <div class="card about-section">
      <h3>Description</h3>
      <div class="channel-about-desc">{desc}</div>
    </div>
    {links_html}
  </div>
  <aside class="channel-about-sidebar">
    <div class="card about-section">
      <h3>Channel Details</h3>
      <div class="channel-about-stats">{stats}</div>
      <div class="btn-row" style="margin-top:14px">
        <button type="button" id="btn-copy-ch-url" class="btn">Copy Channel URL</button>
        <button type="button" id="btn-open-ch-yt" class="btn">Open on YouTube</button>
      </div>
    </div>
  </aside>
</div>"#,
        desc = escape_html(desc_text),
        stats = if stat_rows.is_empty() {
            "<div class=\"video-meta\">No additional details available.</div>".to_string()
        } else {
            stat_rows.join("")
        },
    ));

    let url_copy = url_display.clone();
    dom::on_click_id("btn-copy-ch-url", move |_| {
        let u = url_copy.clone();
        spawn_local(async move {
            match tauri_ipc::copy_text(&u).await {
                Ok(()) => dom::toast("Copied channel URL."),
                Err(e) => dom::toast(&format!("Copy failed: {e}")),
            }
        });
    });

    let url_open = url_display;
    dom::on_click_id("btn-open-ch-yt", move |_| {
        let u = url_open.clone();
        spawn_local(async move {
            if let Err(e) = tauri_ipc::open_external_url(&u).await {
                dom::toast(&format!("Could not open URL: {e}"));
            }
        });
    });

    for btn in dom::query_all(container, "[data-ext-url]") {
        let btn_c = btn.clone();
        dom::on_click(&btn, move |_| {
            if let Some(u) = btn_c.get_attribute("data-ext-url") {
                spawn_local(async move {
                    if let Err(e) = tauri_ipc::open_external_url(&u).await {
                        dom::toast(&format!("Could not open link: {e}"));
                    }
                });
            }
        });
    }
}
