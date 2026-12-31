//! Shared UI components: Video Grid/List cards, context menu, Keyboard Shortcuts modal,
//! and Add-to-Playlist modal.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use wasm_bindgen_futures::spawn_local;
use web_sys::Element;

use ot_domain::{ChannelVideoSort, PlaylistVideo, VideoSummary, VideoViewType};

use crate::dom;
use crate::fmt::{
    escape_html, format_duration, format_exact_date, format_relative_time, format_views,
    now_millis, thumbnail_url_for,
};
use crate::state::{AppStore, Route};
use crate::tauri_ipc;
use crate::views::navigate;

pub struct VideoCardOptions<'a> {
    pub progress_map: Option<&'a HashMap<String, f64>>,
    pub remove_attr: Option<&'a str>,
    pub remove_label: &'a str,
    pub dim_watched: bool,
}

impl Default for VideoCardOptions<'_> {
    fn default() -> Self {
        Self {
            progress_map: None,
            remove_attr: None,
            remove_label: "Remove",
            dim_watched: true,
        }
    }
}

pub fn render_video_collection(
    store: &AppStore,
    videos: &[VideoSummary],
    opts: &VideoCardOptions<'_>,
) -> String {
    if videos.is_empty() {
        return r#"<div class="empty-state">No videos to display.</div>"#.to_string();
    }
    let (s, watched_map, age_restricted_set, signed_in_active) = {
        let st = store.borrow();
        (
            st.settings.clone(),
            st.watched_videos.clone(),
            st.age_restricted_videos.clone(),
            st.account.signed_in && st.account.enabled,
        )
    };
    let visible_videos: Vec<&VideoSummary> = videos
        .iter()
        .filter(|v| !(s.hide_upcoming_premieres && v.is_upcoming))
        .collect();
    if visible_videos.is_empty() {
        return r#"<div class="empty-state">No videos to display.</div>"#.to_string();
    }
    let is_list = s.list_type == VideoViewType::List;
    let blur_class = if s.blur_thumbnails { " thumb-blurred" } else { "" };
    let container_class = if is_list { "video-list" } else { "video-grid" };

    let mut html = format!("<div class=\"{container_class}\">");
    for v in visible_videos {
        let dur = format_duration(v.length_seconds);
        let thumb = thumbnail_url_for(&v.video_id, v.thumbnail_url.as_deref(), &s.thumbnail_preference);
        let is_age_restricted = !v.is_upcoming && age_restricted_set.contains(&v.video_id);
        let watched_progress = watched_map.get(&v.video_id).copied();
        let is_watched = watched_progress.is_some();
        let progress = opts
            .progress_map
            .and_then(|m| m.get(&v.video_id).copied())
            .or(watched_progress);
        let pct = match progress {
            Some(p) if v.length_seconds > 0 && p > 0.0 => {
                ((p / v.length_seconds as f64) * 100.0).round().clamp(4.0, 100.0) as u32
            }
            Some(_) if is_watched && !is_age_restricted => 8,
            _ => 0,
        };
        let resume_attr = match progress {
            Some(p)
                if p > 3.0
                    && (v.length_seconds <= 15 || p < (v.length_seconds as f64 - 5.0)) =>
            {
                format!(" data-start-time=\"{}\"", p.floor() as u64)
            }
            _ => String::new(),
        };

        let uploaded = v
            .published_text
            .clone()
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| v.published.map(format_relative_time).unwrap_or_default());

        let mut meta_parts = Vec::new();
        meta_parts.push(format!(
            "<a class=\"channel-link\" data-channel-id=\"{}\">{}</a>",
            escape_html(&v.author_id),
            escape_html(&v.author)
        ));
        if !s.hide_video_views && !v.is_upcoming {
            if let Some(views) = v.view_count {
                meta_parts.push(format!("<span>{}</span>", escape_html(&format_views(views))));
            }
        }
        if v.is_upcoming {
            let sched = v
                .published_text
                .as_deref()
                .filter(|t| !t.is_empty())
                .unwrap_or("Upcoming Premiere");
            meta_parts.push(format!(
                "<span class=\"upcoming-meta-text\">{}</span>",
                escape_html(sched)
            ));
        } else if !uploaded.is_empty() {
            let exact = v.published.map(format_exact_date).unwrap_or_default();
            if exact.is_empty() {
                meta_parts.push(format!("<span>{}</span>", escape_html(&uploaded)));
            } else {
                meta_parts.push(format!(
                    "<span title=\"{}\">{}</span>",
                    escape_html(&exact),
                    escape_html(&uploaded)
                ));
            }
        }

        if is_age_restricted && !signed_in_active {
            meta_parts.push(
                r#"<span class="age-restricted-meta-text" title="YouTube requires signing in to confirm your age to stream this video">Sign in required</span>"#
                    .to_string(),
            );
        }

        let remove_btn = if let Some(attr) = opts.remove_attr {
            format!(
                "<button type=\"button\" class=\"card-remove-btn\" {attr}=\"{}\" title=\"{}\">✕</button>",
                escape_html(&v.video_id),
                escape_html(opts.remove_label)
            )
        } else {
            String::new()
        };

        let show_watched = is_watched && opts.dim_watched && !v.is_upcoming && !is_age_restricted;
        let mut classes = vec!["video-card"];
        if is_list {
            classes.push("video-card-list");
        }
        if show_watched {
            classes.push("video-card-watched");
        }
        if v.is_upcoming {
            classes.push("video-card-upcoming");
        } else if is_age_restricted {
            classes.push("video-card-age-restricted");
        }
        let card_class = classes.join(" ");
        let top_left_badge = if v.is_upcoming {
            r#"<span class="upcoming-badge">Premiere</span>"#
        } else if is_age_restricted {
            r#"<span class="age-restricted-badge" title="Age-restricted on YouTube — sign in via Settings → Account to stream">18+ Age-Restricted</span>"#
        } else if show_watched {
            r#"<span class="watched-badge">Watched</span>"#
        } else {
            ""
        };
        let dur_badge = if v.is_upcoming {
            r#"<span class="duration-badge duration-badge-upcoming">UPCOMING</span>"#.to_string()
        } else if v.is_live {
            r#"<span class="duration-badge duration-badge-live">LIVE</span>"#.to_string()
        } else if dur.is_empty() {
            String::new()
        } else {
            format!("<span class=\"duration-badge\">{}</span>", escape_html(&dur))
        };

        html.push_str(&format!(
            r#"<article class="{card_class}" data-watch-id="{vid}" data-video-title="{title}" data-video-author="{author}" data-video-author-id="{aid}" data-video-len="{len}"{resume_attr}>
  <div class="thumb-wrap{blur_class}">
    <img src="{thumb}" alt="" loading="lazy" />
    {top_left_badge}
    {dur_badge}
    {prog_strip}
  </div>
  <div class="video-card-body">
    <div class="video-title-row">
      <div class="video-title">{title}</div>
      {remove_btn}
    </div>
    <div class="video-meta">{meta}</div>
  </div>
</article>"#,
            vid = escape_html(&v.video_id),
            title = escape_html(&v.title),
            author = escape_html(&v.author),
            aid = escape_html(&v.author_id),
            len = v.length_seconds,
            thumb = escape_html(&thumb),
            prog_strip = if pct > 0 && !v.is_upcoming {
                format!("<div class=\"progress-strip\"><div style=\"width:{pct}%\"></div></div>")
            } else {
                String::new()
            },
            meta = meta_parts.join(" <span class=\"meta-dot\">•</span> "),
        ));
    }
    html.push_str("</div>");
    html
}

/// Binds click (watch, channel) and right-click context menu handlers inside `container`.
pub fn bind_video_cards(store: &AppStore, container: &Element) {
    for el in dom::query_all(container, "[data-channel-id]") {
        let st = store.clone();
        let el_c = el.clone();
        dom::on_click(&el, move |ev| {
            ev.stop_propagation();
            if let Some(id) = el_c.get_attribute("data-channel-id") {
                if !id.is_empty() {
                    navigate(
                        &st,
                        Route::Channel {
                            id_or_handle: id,
                            sort: ChannelVideoSort::Newest,
                        },
                    );
                }
            }
        });
    }

    for el in dom::query_all(container, "[data-watch-id]") {
        let st = store.clone();
        let el_c = el.clone();
        dom::on_click(&el, move |_| {
            if let Some(id) = el_c.get_attribute("data-watch-id") {
                let start = el_c
                    .get_attribute("data-start-time")
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0);
                navigate(
                    &st,
                    Route::Watch {
                        video_id: id,
                        start_time: start,
                    },
                );
            }
        });

        let st_ctx = store.clone();
        let el_ctx = el.clone();
        dom::on_contextmenu(&el, move |ev| {
            ev.prevent_default();
            let Some(vid) = el_ctx.get_attribute("data-watch-id") else {
                return;
            };
            let title = el_ctx.get_attribute("data-video-title").unwrap_or_default();
            let author = el_ctx.get_attribute("data-video-author").unwrap_or_default();
            let author_id = el_ctx
                .get_attribute("data-video-author-id")
                .unwrap_or_default();
            let len = el_ctx
                .get_attribute("data-video-len")
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            show_video_context_menu(
                &st_ctx,
                ev.client_x(),
                ev.client_y(),
                vid,
                title,
                author,
                author_id,
                len,
            );
        });
    }
}

pub fn hide_context_menu() {
    if let Some(el) = dom::by_id("context-menu") {
        let _ = el.class_list().add_1("hidden");
    }
}

#[allow(clippy::too_many_arguments)]
fn show_video_context_menu(
    store: &AppStore,
    x: i32,
    y: i32,
    video_id: String,
    title: String,
    author: String,
    author_id: String,
    length_seconds: i64,
) {
    let Some(menu) = dom::by_id_html("context-menu") else {
        return;
    };
    let is_watched = store.borrow().watched_videos.contains_key(&video_id);
    let watched_item_html = if is_watched {
        r#"<button type="button" class="ctx-item" id="ctx-toggle-watched">👁 Mark as Unwatched</button>"#
    } else {
        r#"<button type="button" class="ctx-item" id="ctx-toggle-watched">✓ Mark as Watched</button>"#
    };
    let yt_url = format!("https://www.youtube.com/watch?v={video_id}");
    menu.set_inner_html(&format!(
        r#"<button type="button" class="ctx-item" id="ctx-download">⬇ Download Video / MP3...</button>
<button type="button" class="ctx-item" id="ctx-copy-link">📋 Copy YouTube Link</button>
<button type="button" class="ctx-item" id="ctx-open-browser">🌐 Open in Browser</button>
<button type="button" class="ctx-item" id="ctx-add-playlist">📑 Add to Playlist...</button>
{watched_item_html}
<button type="button" class="ctx-item" id="ctx-open-channel">👤 Open Channel</button>"#
    ));

    let style = menu.style();
    let _ = style.set_property("left", &format!("{x}px"));
    let _ = style.set_property("top", &format!("{y}px"));
    let _ = menu.class_list().remove_1("hidden");

    let st_dl = store.clone();
    let vid_dl = video_id.clone();
    let title_dl = title.clone();
    dom::on_click_id("ctx-download", move |_| {
        hide_context_menu();
        crate::views::downloads::show_download_modal(&st_dl, vid_dl.clone(), None, title_dl.clone());
    });

    let url_copy = yt_url.clone();
    dom::on_click_id("ctx-copy-link", move |_| {
        hide_context_menu();
        let u = url_copy.clone();
        spawn_local(async move {
            match tauri_ipc::copy_text(&u).await {
                Ok(()) => dom::toast("Copied YouTube URL to clipboard."),
                Err(e) => dom::toast(&format!("Copy failed: {e}")),
            }
        });
    });

    let url_open = yt_url;
    dom::on_click_id("ctx-open-browser", move |_| {
        hide_context_menu();
        let u = url_open.clone();
        spawn_local(async move {
            if let Err(e) = tauri_ipc::open_external_url(&u).await {
                dom::toast(&format!("Could not open URL: {e}"));
            }
        });
    });

    let st_pl = store.clone();
    let vid_pl = video_id.clone();
    let title_pl = title.clone();
    let author_pl = author.clone();
    let aid_pl = author_id.clone();
    dom::on_click_id("ctx-add-playlist", move |_| {
        hide_context_menu();
        show_playlist_picker_modal(
            &st_pl,
            PlaylistVideo {
                playlist_item_id: format!("{}-{}", vid_pl, now_millis()),
                video_id: vid_pl.clone(),
                title: title_pl.clone(),
                author: author_pl.clone(),
                author_id: aid_pl.clone(),
                length_seconds,
                published: None,
                time_added: now_millis(),
            },
        );
    });

    let st_wt = store.clone();
    let vid_wt = video_id;
    let title_wt = title;
    let author_wt = author;
    let aid_wt = author_id.clone();
    dom::on_click_id("ctx-toggle-watched", move |_| {
        hide_context_menu();
        let st = st_wt.clone();
        let vid = vid_wt.clone();
        let title_c = title_wt.clone();
        let author_c = author_wt.clone();
        let aid_c = aid_wt.clone();
        spawn_local(async move {
            if is_watched {
                if let Ok(updated) = tauri_ipc::remove_history_item(&vid).await {
                    crate::state::sync_watched_from_history(&st, &updated);
                    dom::toast("Marked as unwatched.");
                    let route = st.borrow().route.clone();
                    crate::views::navigate_replace(&st, route);
                }
            } else {
                let entry = ot_domain::HistoryEntry {
                    video_id: vid.clone(),
                    title: title_c,
                    author: author_c,
                    author_id: aid_c,
                    length_seconds,
                    published: None,
                    watch_progress: length_seconds.max(0) as f64,
                    time_watched: now_millis(),
                    last_viewed_playlist_id: None,
                    last_viewed_playlist_type: None,
                    last_viewed_playlist_item_id: None,
                };
                if tauri_ipc::record_watch_history(&entry).await.is_ok() {
                    crate::state::mark_video_watched(&st, &vid, entry.watch_progress);
                    dom::toast("Marked as watched.");
                    let route = st.borrow().route.clone();
                    crate::views::navigate_replace(&st, route);
                }
            }
        });
    });

    let st_ch = store.clone();
    dom::on_click_id("ctx-open-channel", move |_| {
        hide_context_menu();
        if !author_id.is_empty() {
            navigate(
                &st_ch,
                Route::Channel {
                    id_or_handle: author_id.clone(),
                    sort: ChannelVideoSort::Newest,
                },
            );
        }
    });
}

pub fn close_modal() {
    if let Some(modal) = dom::by_id("modal-overlay") {
        let _ = modal.class_list().add_1("hidden");
        modal.set_inner_html("");
    }
}

type ConfirmCallback = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;
type PromptCallback = Rc<RefCell<Option<Box<dyn FnOnce(String)>>>>;

/// Shows an in-app confirmation modal (replacing `window.confirm`, which is blocked in Tauri WebViews).
pub fn show_confirm_modal(
    title: &str,
    message: &str,
    confirm_label: &str,
    is_danger: bool,
    on_confirm: impl FnOnce() + 'static,
) {
    let Some(modal) = dom::by_id("modal-overlay") else {
        return;
    };
    let confirm_cls = if is_danger { "btn-danger" } else { "btn-primary" };
    modal.set_inner_html(&format!(
        r#"<div class="modal-card" style="max-width:440px">
  <div class="modal-header">
    <h2>{title}</h2>
    <button type="button" id="btn-close-modal" class="icon-btn">✕</button>
  </div>
  <p style="margin:4px 0 18px;line-height:1.5;color:var(--text)">{message}</p>
  <div class="btn-row" style="justify-content:flex-end;margin:0">
    <button type="button" id="btn-modal-cancel" class="btn">Cancel</button>
    <button type="button" id="btn-modal-confirm" class="{confirm_cls}">{confirm_label}</button>
  </div>
</div>"#,
        title = escape_html(title),
        message = escape_html(message),
        confirm_label = escape_html(confirm_label),
    ));
    let _ = modal.class_list().remove_1("hidden");
    dom::on_click_id("btn-close-modal", |_| close_modal());
    dom::on_click_id("btn-modal-cancel", |_| close_modal());

    let cb_slot: ConfirmCallback = Rc::new(RefCell::new(Some(Box::new(on_confirm))));
    dom::on_click_id("btn-modal-confirm", move |_| {
        close_modal();
        if let Some(cb) = cb_slot.borrow_mut().take() {
            cb();
        }
    });
    if let Some(btn) = dom::by_id_html("btn-modal-confirm") {
        let _ = btn.focus();
    }
}

/// Shows an in-app text input modal (replacing `window.prompt`, which is blocked in Tauri WebViews).
pub fn show_prompt_modal(
    title: &str,
    message: &str,
    initial_value: &str,
    placeholder: &str,
    confirm_label: &str,
    on_submit: impl FnOnce(String) + 'static,
) {
    let Some(modal) = dom::by_id("modal-overlay") else {
        return;
    };
    modal.set_inner_html(&format!(
        r#"<div class="modal-card" style="max-width:460px">
  <div class="modal-header">
    <h2>{title}</h2>
    <button type="button" id="btn-close-modal" class="icon-btn">✕</button>
  </div>
  <form id="form-modal-prompt">
    <p class="video-meta" style="margin:0 0 10px">{message}</p>
    <input id="inp-modal-prompt" type="text" value="{val}" placeholder="{ph}" style="width:100%;box-sizing:border-box;margin-bottom:16px" />
    <div class="btn-row" style="justify-content:flex-end;margin:0">
      <button type="button" id="btn-modal-cancel" class="btn">Cancel</button>
      <button type="submit" id="btn-modal-submit" class="btn-primary">{confirm_label}</button>
    </div>
  </form>
</div>"#,
        title = escape_html(title),
        message = escape_html(message),
        val = escape_html(initial_value),
        ph = escape_html(placeholder),
        confirm_label = escape_html(confirm_label),
    ));
    let _ = modal.class_list().remove_1("hidden");
    dom::on_click_id("btn-close-modal", |_| close_modal());
    dom::on_click_id("btn-modal-cancel", |_| close_modal());

    let cb_slot: PromptCallback = Rc::new(RefCell::new(Some(Box::new(on_submit))));
    if let Some(form) = dom::by_id("form-modal-prompt") {
        dom::on_event(&form, "submit", move |ev| {
            ev.prevent_default();
            let val = dom::by_id_input("inp-modal-prompt")
                .map(|i| i.value())
                .unwrap_or_default();
            close_modal();
            if let Some(cb) = cb_slot.borrow_mut().take() {
                cb(val);
            }
        });
    }
    if let Some(inp) = dom::by_id_input("inp-modal-prompt") {
        let _ = inp.focus();
        inp.select();
    }
}

pub fn show_shortcuts_modal() {
    let Some(modal) = dom::by_id("modal-overlay") else {
        return;
    };
    modal.set_inner_html(
        r#"<div class="modal-card">
  <div class="modal-header">
    <h2>Keyboard Shortcuts</h2>
    <button type="button" id="btn-close-modal" class="icon-btn">✕</button>
  </div>
  <table class="shortcuts-table">
    <tbody>
      <tr><td><kbd>Space</kbd> / <kbd>K</kbd></td><td>Play / Pause video</td></tr>
      <tr><td><kbd>J</kbd> / <kbd>L</kbd></td><td>Seek backward / forward 10 seconds</td></tr>
      <tr><td><kbd>←</kbd> / <kbd>→</kbd></td><td>Seek backward / forward by configured skip interval</td></tr>
      <tr><td><kbd>↑</kbd> / <kbd>↓</kbd></td><td>Volume up / down by 2% (Fullscreen)</td></tr>
      <tr><td><kbd>M</kbd></td><td>Mute / Unmute audio</td></tr>
      <tr><td><kbd>F</kbd></td><td>Toggle Fullscreen</td></tr>
      <tr><td><kbd>T</kbd></td><td>Toggle Full-Window Theater Mode</td></tr>
      <tr><td><kbd>R</kbd> / <kbd>Shift+R</kbd></td><td>Rotate video 90° right / left</td></tr>
      <tr><td><kbd>C</kbd></td><td>Toggle Captions</td></tr>
      <tr><td><kbd>I</kbd> / <kbd>O</kbd></td><td>Set Clip Mark In / Mark Out at current playhead</td></tr>
      <tr><td><kbd>&lt;</kbd> / <kbd>&gt;</kbd></td><td>Decrease / Increase playback speed (0.25x steps)</td></tr>
      <tr><td><kbd>/</kbd></td><td>Focus Search bar</td></tr>
      <tr><td><kbd>Alt+←</kbd> / <kbd>Alt+→</kbd></td><td>Navigate Back / Forward</td></tr>
      <tr><td><kbd>?</kbd></td><td>Show / Hide Keyboard Shortcuts</td></tr>
      <tr><td><kbd>Esc</kbd></td><td>Close modals or menus</td></tr>
    </tbody>
  </table>
</div>"#,
    );
    let _ = modal.class_list().remove_1("hidden");
    dom::on_click_id("btn-close-modal", |_| close_modal());
}

pub fn show_playlist_picker_modal(store: &AppStore, video: PlaylistVideo) {
    let st = store.clone();
    spawn_local(async move {
        let playlists = match tauri_ipc::list_playlists().await {
            Ok(p) => {
                st.borrow_mut().playlists = p.clone();
                p
            }
            Err(e) => {
                dom::toast(&format!("Could not load playlists: {e}"));
                return;
            }
        };

        let Some(modal) = dom::by_id("modal-overlay") else {
            return;
        };

        let items_html: String = playlists
            .iter()
            .map(|pl| {
                format!(
                    r#"<button type="button" class="playlist-pick-item" data-pick-pl="{id}">
  <span>{name}</span>
  <span class="video-meta">{cnt} video(s)</span>
</button>"#,
                    id = escape_html(&pl.id),
                    name = escape_html(&pl.name),
                    cnt = pl.videos.len()
                )
            })
            .collect();

        modal.set_inner_html(&format!(
            r#"<div class="modal-card">
  <div class="modal-header">
    <h2>Add to Playlist</h2>
    <button type="button" id="btn-close-modal" class="icon-btn">✕</button>
  </div>
  <p class="video-meta" style="margin:0 0 12px">{title}</p>
  <div id="pl-pick-list" class="pl-pick-list">{items_html}</div>
  <div class="btn-row" style="margin-top:14px">
    <input id="inp-quick-pl-name" type="text" placeholder="Or create new playlist..." style="flex:1" />
    <button type="button" id="btn-quick-pl-create" class="btn-primary">Create &amp; Add</button>
  </div>
</div>"#,
            title = escape_html(&video.title)
        ));
        let _ = modal.class_list().remove_1("hidden");
        dom::on_click_id("btn-close-modal", |_| close_modal());

        if let Some(list_el) = dom::by_id("pl-pick-list") {
            for btn in dom::query_all(&list_el, "[data-pick-pl]") {
                let vid_c = video.clone();
                let st_c = st.clone();
                let btn_c = btn.clone();
                dom::on_click(&btn, move |_| {
                    if let Some(pid) = btn_c.get_attribute("data-pick-pl") {
                        let vid = vid_c.clone();
                        let store_in = st_c.clone();
                        spawn_local(async move {
                            match tauri_ipc::add_video_to_playlist(&pid, &vid).await {
                                Ok(updated) => {
                                    store_in.borrow_mut().playlists = updated;
                                    close_modal();
                                    dom::toast("Added video to playlist.");
                                }
                                Err(e) => dom::toast(&format!("Failed to add video: {e}")),
                            }
                        });
                    }
                });
            }
        }

        let vid_new = video;
        let st_new = st;
        dom::on_click_id("btn-quick-pl-create", move |_| {
            let name = dom::by_id_input("inp-quick-pl-name")
                .map(|i| i.value().trim().to_string())
                .unwrap_or_default();
            if name.is_empty() {
                return;
            }
            let vid = vid_new.clone();
            let store_in = st_new.clone();
            spawn_local(async move {
                match tauri_ipc::create_playlist(&name, "").await {
                    Ok(pls) => {
                        if let Some(created) = pls.iter().find(|p| p.name == name) {
                            let pid = created.id.clone();
                            match tauri_ipc::add_video_to_playlist(&pid, &vid).await {
                                Ok(updated) => {
                                    store_in.borrow_mut().playlists = updated;
                                    close_modal();
                                    dom::toast(&format!("Created \"{name}\" and added video."));
                                }
                                Err(e) => dom::toast(&format!("Failed to add video: {e}")),
                            }
                        }
                    }
                    Err(e) => dom::toast(&format!("Could not create playlist: {e}")),
                }
            });
        });
    });
}
