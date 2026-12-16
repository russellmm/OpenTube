//! Search view: displays Channels, clickable YouTube Playlists, and Videos with pagination.

use wasm_bindgen_futures::spawn_local;

use ot_domain::{ChannelVideoSort, SearchItem};

use crate::components::{bind_video_cards, render_video_collection, VideoCardOptions};
use crate::dom;
use crate::fmt::escape_html;
use crate::state::{AppStore, Route};
use crate::tauri_ipc;
use crate::views::navigate;

pub async fn render(store: &AppStore, query: String) {
    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div class="view-header">
  <h1>Search: {q}</h1>
</div>
<div id="search-body" class="status-banner">Searching YouTube...</div>"#,
        q = escape_html(&query)
    ));

    match tauri_ipc::search_videos(&query, None).await {
        Ok(res) => {
            store.borrow_mut().search_results = Some(res);
            paint_results(store);
        }
        Err(e) => {
            if let Some(body) = dom::by_id("search-body") {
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

    html.push_str(&render_video_collection(
        store,
        &videos,
        &VideoCardOptions::default(),
    ));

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
            match tauri_ipc::search_videos(&query, cont.as_deref()).await {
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
