//! Local Playlists view (create, rename, delete, sort, remove individual videos)
//! and Remote YouTube Playlist view (`get_playlist` with pagination).

use wasm_bindgen_futures::spawn_local;

use ot_domain::VideoSummary;

use crate::components::{bind_video_cards, render_video_collection, VideoCardOptions};
use crate::dom;
use crate::fmt::escape_html;
use crate::state::AppStore;
use crate::tauri_ipc;

pub async fn render_local_playlists(store: &AppStore) {
    match tauri_ipc::list_playlists().await {
        Ok(pls) => store.borrow_mut().playlists = pls,
        Err(e) => {
            dom::toast(&format!("Failed to load playlists: {e}"));
            return;
        }
    }

    let sort_order = store.borrow().settings.user_playlist_sort_order.clone();
    let main = dom::main_el();
    main.set_inner_html(&format!(
        r#"<div class="view-header">
  <h1>Your Playlists</h1>
  <div class="btn-row" style="margin:0">
    <select id="sel-pl-sort" class="sort-select" title="Sort playlist videos">
      <option value="date_added_descending" {s_desc}>Date Added (Newest)</option>
      <option value="date_added_ascending" {s_asc}>Date Added (Oldest)</option>
      <option value="title_asc" {s_title}>Title (A–Z)</option>
    </select>
    <button type="button" id="btn-new-playlist" class="btn-primary">New Playlist</button>
  </div>
</div>
<div id="playlists-list" class="settings-grid"></div>"#,
        s_desc = if sort_order == "date_added_descending" { "selected" } else { "" },
        s_asc = if sort_order == "date_added_ascending" { "selected" } else { "" },
        s_title = if sort_order == "title_asc" { "selected" } else { "" },
    ));

    let st_new = store.clone();
    dom::on_click_id("btn-new-playlist", move |_| {
        let st = st_new.clone();
        crate::components::show_prompt_modal(
            "New Playlist",
            "Enter a name for the new playlist:",
            "",
            "Playlist name...",
            "Create",
            move |name| {
                let trimmed = name.trim().to_string();
                if trimmed.is_empty() {
                    return;
                }
                spawn_local(async move {
                    match tauri_ipc::create_playlist(&trimmed, "").await {
                        Ok(pls) => {
                            st.borrow_mut().playlists = pls;
                            dom::toast(&format!("Created playlist \"{trimmed}\"."));
                            paint_local_playlists(&st);
                        }
                        Err(e) => dom::toast(&format!("Failed to create playlist: {e}")),
                    }
                });
            },
        );
    });

    let st_sort = store.clone();
    dom::on_change_id("sel-pl-sort", move |_| {
        if let Some(sel) = dom::by_id_select("sel-pl-sort") {
            let val = sel.value();
            let st = st_sort.clone();
            spawn_local(async move {
                let mut next = st.borrow().settings.clone();
                next.user_playlist_sort_order = val;
                if let Ok(saved) = tauri_ipc::save_settings(&next).await {
                    st.borrow_mut().settings = saved;
                }
                paint_local_playlists(&st);
            });
        }
    });

    paint_local_playlists(store);
}

fn paint_local_playlists(store: &AppStore) {
    let Some(list_el) = dom::by_id("playlists-list") else {
        return;
    };
    let (playlists, sort_order) = {
        let st = store.borrow();
        (st.playlists.clone(), st.settings.user_playlist_sort_order.clone())
    };

    if playlists.is_empty() {
        list_el.set_inner_html(r#"<div class="empty-state">No playlists yet.</div>"#);
        return;
    }

    let mut html = String::new();
    for pl in &playlists {
        let mut vids = pl.videos.clone();
        match sort_order.as_str() {
            "date_added_ascending" => vids.sort_by_key(|v| v.time_added),
            "title_asc" => vids.sort_by_key(|a| a.title.to_lowercase()),
            _ => vids.sort_by_key(|v| std::cmp::Reverse(v.time_added)),
        }

        let summaries: Vec<VideoSummary> = vids
            .iter()
            .map(|v| VideoSummary {
                video_id: v.video_id.clone(),
                title: v.title.clone(),
                author: v.author.clone(),
                author_id: v.author_id.clone(),
                length_seconds: v.length_seconds,
                view_count: None,
                published: v.published,
                published_text: None,
                thumbnail_url: None,
                is_live: false,
                is_upcoming: false,
            })
            .collect();

        let actions = if pl.protected {
            r#"<span class="video-meta">Protected</span>"#.to_string()
        } else {
            format!(
                r#"<div class="btn-row" style="margin:0">
  <button type="button" class="btn" data-ren-pl="{id}">Rename</button>
  <button type="button" class="btn-danger" data-del-pl="{id}">Delete</button>
</div>"#,
                id = escape_html(&pl.id)
            )
        };

        let remove_attr = format!("data-pl-remove-vid=\"{}\" data-rem-item", escape_html(&pl.id));
        let grid_html = if summaries.is_empty() {
            String::new()
        } else {
            render_video_collection(
                store,
                &summaries,
                &VideoCardOptions {
                    progress_map: None,
                    remove_attr: Some(&remove_attr),
                    remove_label: "Remove from playlist",
                    dim_watched: true,
                },
            )
        };

        html.push_str(&format!(
            r#"<div class="card">
  <div class="setting-row">
    <div>
      <strong>{name}</strong>
      <div class="video-meta">{cnt} video(s)</div>
    </div>
    {actions}
  </div>
  {grid_html}
</div>"#,
            name = escape_html(&pl.name),
            cnt = pl.videos.len(),
        ));
    }

    list_el.set_inner_html(&html);
    bind_video_cards(store, &list_el);

    for btn in dom::query_all(&list_el, "[data-ren-pl]") {
        let st = store.clone();
        let btn_c = btn.clone();
        dom::on_click(&btn, move |_| {
            let Some(pid) = btn_c.get_attribute("data-ren-pl") else {
                return;
            };
            let cur_name = st
                .borrow()
                .playlists
                .iter()
                .find(|p| p.id == pid)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            let st_in = st.clone();
            crate::components::show_prompt_modal(
                "Rename Playlist",
                "Enter a new name for this playlist:",
                &cur_name,
                "Playlist name...",
                "Rename",
                move |new_name| {
                    let trimmed = new_name.trim().to_string();
                    if trimmed.is_empty() {
                        return;
                    }
                    spawn_local(async move {
                        match tauri_ipc::rename_playlist(&pid, &trimmed, "").await {
                            Ok(pls) => {
                                st_in.borrow_mut().playlists = pls;
                                dom::toast("Playlist renamed.");
                                paint_local_playlists(&st_in);
                            }
                            Err(e) => dom::toast(&format!("Rename failed: {e}")),
                        }
                    });
                },
            );
        });
    }

    for btn in dom::query_all(&list_el, "[data-del-pl]") {
        let st = store.clone();
        let btn_c = btn.clone();
        dom::on_click(&btn, move |_| {
            let Some(pid) = btn_c.get_attribute("data-del-pl") else {
                return;
            };
            let st_in = st.clone();
            crate::components::show_confirm_modal(
                "Delete Playlist",
                "Are you sure you want to permanently delete this playlist?",
                "Delete",
                true,
                move || {
                    spawn_local(async move {
                        match tauri_ipc::delete_playlist(&pid).await {
                            Ok(pls) => {
                                st_in.borrow_mut().playlists = pls;
                                dom::toast("Playlist deleted.");
                                paint_local_playlists(&st_in);
                            }
                            Err(e) => dom::toast(&format!("Delete failed: {e}")),
                        }
                    });
                },
            );
        });
    }

    for btn in dom::query_all(&list_el, "[data-pl-remove-vid]") {
        let st = store.clone();
        let btn_c = btn.clone();
        dom::on_click(&btn, move |ev| {
            ev.stop_propagation();
            let Some(pid) = btn_c.get_attribute("data-pl-remove-vid") else {
                return;
            };
            let Some(vid) = btn_c.get_attribute("data-rem-item") else {
                return;
            };
            let item_id = st
                .borrow()
                .playlists
                .iter()
                .find(|p| p.id == pid)
                .and_then(|p| p.videos.iter().find(|v| v.video_id == vid))
                .map(|v| v.playlist_item_id.clone());
            let Some(item_id) = item_id else {
                return;
            };
            let st_in = st.clone();
            spawn_local(async move {
                match tauri_ipc::remove_video_from_playlist(&pid, &item_id).await {
                    Ok(pls) => {
                        st_in.borrow_mut().playlists = pls;
                        dom::toast("Removed video from playlist.");
                        paint_local_playlists(&st_in);
                    }
                    Err(e) => dom::toast(&format!("Remove failed: {e}")),
                }
            });
        });
    }
}

// -----------------------------------------------------------------------------
// Remote YouTube Playlist View
// -----------------------------------------------------------------------------

pub async fn render_remote_playlist(store: &AppStore, playlist_id: String) {
    let main = dom::main_el();
    main.set_inner_html(r#"<div class="status-banner">Loading YouTube playlist...</div>"#);

    match tauri_ipc::get_playlist(&playlist_id, None).await {
        Ok(page) => {
            store.borrow_mut().remote_playlist = Some(page);
            paint_remote_playlist(store);
        }
        Err(e) => {
            main.set_inner_html(&format!(
                "<div class=\"status-banner\">Failed to load playlist: {}</div>",
                escape_html(&e)
            ));
        }
    }
}

fn paint_remote_playlist(store: &AppStore) {
    let Some(page) = store.borrow().remote_playlist.clone() else {
        return;
    };
    let main = dom::main_el();
    let mut html = format!(
        r#"<div class="view-header">
  <div>
    <h1>📑 {title}</h1>
    <div class="video-meta">{author} • {cnt} video(s) loaded</div>
  </div>
</div>"#,
        title = escape_html(&page.summary.title),
        author = escape_html(&page.summary.author),
        cnt = page.videos.len(),
    );

    html.push_str(&render_video_collection(
        store,
        &page.videos,
        &VideoCardOptions::default(),
    ));

    if page.continuation.is_some() {
        html.push_str(
            r#"<div class="btn-row" style="justify-content:center;margin-top:20px">
  <button type="button" id="btn-load-more-rpl" class="btn">Load More Videos</button>
</div>"#,
        );
    }

    main.set_inner_html(&html);
    bind_video_cards(store, &main);

    let st_more = store.clone();
    dom::on_click_id("btn-load-more-rpl", move |_| {
        if let Some(btn) = dom::by_id("btn-load-more-rpl") {
            let _ = btn.set_attribute("disabled", "true");
            btn.set_text_content(Some("Loading..."));
        }
        let (pid, cont) = {
            let st = st_more.borrow();
            let Some(ref p) = st.remote_playlist else {
                return;
            };
            (p.summary.playlist_id.clone(), p.continuation.clone())
        };
        let st = st_more.clone();
        spawn_local(async move {
            match tauri_ipc::get_playlist(&pid, cont.as_deref()).await {
                Ok(next) => {
                    if let Some(ref mut cur) = st.borrow_mut().remote_playlist {
                        cur.videos.extend(next.videos);
                        cur.continuation = next.continuation;
                    }
                    paint_remote_playlist(&st);
                }
                Err(e) => {
                    dom::toast(&format!("Failed to load more playlist videos: {e}"));
                    paint_remote_playlist(&st);
                }
            }
        });
    });
}
