(() => {
  const invoke = window.__TAURI__.core.invoke;

  const state = {
    view: "subscriptions",
    settings: null,
    account: { enabled: false, signedIn: false, signInRunning: false },
    subscriptions: [],
    feedVideos: [],
    searchQuery: "",
    searchResults: null,
    channel: null,
    watch: null,
    shakaPlayer: null,
    usingFallback: false,
    fallbackResizeObserver: null,
    skippedSegments: new Set(),
    lastProgressSave: 0,
  };

  const mainEl = document.getElementById("main-content");
  const sidebarEl = document.getElementById("sidebar");
  const searchForm = document.getElementById("search-form");
  const searchInput = document.getElementById("search-input");
  const suggestionsEl = document.getElementById("search-suggestions");
  const accountPill = document.getElementById("account-pill");
  const toastContainer = document.getElementById("toast-container");

  // ---------------------------------------------------------------------------
  // Helpers
  // ---------------------------------------------------------------------------

  function toast(message, durationMs = 3600) {
    const el = document.createElement("div");
    el.className = "toast";
    el.textContent = message;
    toastContainer.appendChild(el);
    setTimeout(() => el.remove(), durationMs);
  }

  function escapeHtml(str) {
    return String(str ?? "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function formatDuration(secs) {
    const total = Math.max(0, Math.floor(Number(secs) || 0));
    if (!total) return "";
    const h = Math.floor(total / 3600);
    const m = Math.floor((total % 3600) / 60);
    const s = total % 60;
    const pad = (n) => String(n).padStart(2, "0");
    return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
  }

  function formatViews(n) {
    if (n == null) return "";
    return `${Number(n).toLocaleString()} views`;
  }

  function formatRelativeTime(timestampMs) {
    if (!timestampMs || !Number.isFinite(timestampMs)) return "";
    const diffSec = Math.floor((Date.now() - timestampMs) / 1000);
    if (diffSec < -60) return "Upcoming";
    if (diffSec < 60) return "just now";
    const mins = Math.floor(diffSec / 60);
    if (mins < 60) return mins === 1 ? "1 minute ago" : `${mins} minutes ago`;
    const hours = Math.floor(mins / 60);
    if (hours < 24) return hours === 1 ? "1 hour ago" : `${hours} hours ago`;
    const days = Math.floor(hours / 24);
    if (days < 7) return days === 1 ? "1 day ago" : `${days} days ago`;
    const weeks = Math.floor(days / 7);
    if (days < 30) return weeks === 1 ? "1 week ago" : `${weeks} weeks ago`;
    const months = Math.floor(days / 30);
    if (months < 12) return months === 1 ? "1 month ago" : `${months} months ago`;
    const years = Math.floor(days / 365);
    return years === 1 ? "1 year ago" : `${years} years ago`;
  }

  function extractVideoIdFromInput(text) {
    const trimmed = text.trim();
    const watchMatch = trimmed.match(/[?&]v=([a-zA-Z0-9_-]{11})/);
    if (watchMatch) return watchMatch[1];
    const shortMatch = trimmed.match(/youtu\.be\/([a-zA-Z0-9_-]{11})/);
    if (shortMatch) return shortMatch[1];
    return null;
  }

  function applyTheme() {
    if (!state.settings) return;
    let theme = state.settings.baseTheme || "dark";
    if (theme === "system") {
      theme = window.matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark";
    }
    document.documentElement.dataset.theme = theme;
  }

  function updateAccountPill() {
    if (state.account.signedIn && state.account.enabled) {
      accountPill.textContent = "YouTube Account: On";
      accountPill.classList.add("active");
    } else if (state.account.signedIn) {
      accountPill.textContent = "YouTube Account: Paused";
      accountPill.classList.remove("active");
    } else {
      accountPill.textContent = "Signed out";
      accountPill.classList.remove("active");
    }
  }

  function setActiveNav(viewName) {
    document.querySelectorAll(".nav-item").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.view === viewName);
    });
  }

  async function cleanupWatchView() {
    await invoke("set_prevent_sleep", { active: false }).catch(() => {});
    if (state.shakaPlayer) {
      const p = state.shakaPlayer;
      state.shakaPlayer = null;
      await p.destroy().catch(() => {});
    }
    if (state.usingFallback) {
      state.usingFallback = false;
      await invoke("close_youtube_fallback").catch(() => {});
    }
    if (state.fallbackResizeObserver) {
      state.fallbackResizeObserver.disconnect();
      state.fallbackResizeObserver = null;
    }
  }

  // ---------------------------------------------------------------------------
  // Navigation
  // ---------------------------------------------------------------------------

  async function navigate(view, payload = null) {
    await cleanupWatchView();
    state.view = view;
    setActiveNav(view);

    switch (view) {
      case "subscriptions":
        await renderSubscriptions(false);
        break;
      case "channels":
        await renderSubscribedChannels();
        break;
      case "playlists":
        await renderPlaylists();
        break;
      case "history":
        await renderHistory();
        break;
      case "settings":
        await renderSettings();
        break;
      case "search":
        await renderSearch(payload);
        break;
      case "channel":
        await renderChannel(payload);
        break;
      case "watch":
        await renderWatch(payload);
        break;
    }
  }

  function renderVideoGrid(videos, { showProgressMap = null } = {}) {
    if (!videos || videos.length === 0) {
      return `<div class="empty-state">No videos to display.</div>`;
    }
    const hideViews = state.settings?.hideVideoViews;
    return `<div class="video-grid">${videos
      .map((v) => {
        const dur = formatDuration(v.lengthSeconds);
        const thumb =
          v.thumbnailUrl || `https://i.ytimg.com/vi/${encodeURIComponent(v.videoId)}/hqdefault.jpg`;
        const progress = showProgressMap ? showProgressMap.get(v.videoId) : null;
        const pct =
          progress && v.lengthSeconds > 0
            ? Math.min(100, Math.round((progress / v.lengthSeconds) * 100))
            : 0;
        const uploaded = v.publishedText || formatRelativeTime(v.published);
        const metaParts = [
          `<a class="channel-link" data-channel-id="${escapeHtml(v.authorId)}">${escapeHtml(v.author)}</a>`,
        ];
        if (!hideViews && v.viewCount != null) {
          metaParts.push(`<span>${escapeHtml(formatViews(v.viewCount))}</span>`);
        }
        if (uploaded) {
          const exactDate = v.published ? new Date(v.published).toLocaleString() : "";
          metaParts.push(
            `<span${exactDate ? ` title="${escapeHtml(exactDate)}"` : ""}>${escapeHtml(uploaded)}</span>`
          );
        }
        return `
          <article class="video-card" data-watch-id="${escapeHtml(v.videoId)}">
            <div class="thumb-wrap">
              <img src="${escapeHtml(thumb)}" alt="" loading="lazy" />
              ${dur ? `<span class="duration-badge">${escapeHtml(dur)}</span>` : ""}
              ${pct > 0 ? `<div class="progress-strip"><div style="width:${pct}%"></div></div>` : ""}
            </div>
            <div class="video-card-body">
              <div class="video-title">${escapeHtml(v.title)}</div>
              <div class="video-meta">${metaParts.join(' <span class="meta-dot">•</span> ')}</div>
            </div>
          </article>
        `;
      })
      .join("")}</div>`;
  }

  function confirmUnsubscribe(channelName) {
    if (!state.settings?.unsubscriptionPopupStatus) return true;
    return confirm(`Unsubscribe from ${channelName || "this channel"}?`);
  }

  function bindGridClicks(container) {
    container.querySelectorAll("[data-channel-id]").forEach((el) => {
      el.addEventListener("click", (ev) => {
        ev.stopPropagation();
        const id = el.dataset.channelId;
        if (id) navigate("channel", id);
      });
    });
    container.querySelectorAll("[data-watch-id]").forEach((el) => {
      el.addEventListener("click", () => {
        const id = el.dataset.watchId;
        if (id) navigate("watch", { videoId: id });
      });
    });
  }

  // ---------------------------------------------------------------------------
  // Subscriptions View
  // ---------------------------------------------------------------------------

  async function renderSubscriptions(forceRefresh) {
    mainEl.innerHTML = `
      <div class="view-header">
        <h1>Subscriptions</h1>
        <div class="btn-row">
          <button id="btn-refresh-subs" class="btn">Refresh Feed</button>
          <button id="btn-import-file" class="btn-primary">Import File (.db / .csv / .json / .opml)</button>
          <button id="btn-import-ft" class="btn">Import FreeTube Folder</button>
        </div>
      </div>
      <div id="subs-body" class="status-banner">Loading subscriptions...</div>
    `;

    document.getElementById("btn-refresh-subs").onclick = () => renderSubscriptions(true);
    document.getElementById("btn-import-file").onclick = handleImportFile;
    document.getElementById("btn-import-ft").onclick = handleImportFreeTube;

    try {
      state.subscriptions = await invoke("list_subscriptions");
      const body = document.getElementById("subs-body");
      if (state.subscriptions.length === 0) {
        body.className = "empty-state";
        body.innerHTML = `
          <p>You have no subscribed channels yet.</p>
          <p>Search for a channel above, or click <strong>Import File</strong> to import a FreeTube <code>.db</code>, YouTube <code>.csv</code>, <code>.json</code>, or <code>.opml</code> file.</p>
        `;
        return;
      }

      body.textContent = forceRefresh
        ? `Refreshing all ${state.subscriptions.length} subscribed channels...`
        : `Loading feed for ${state.subscriptions.length} subscribed channels...`;

      const videos = await invoke("refresh_subscriptions", { force: forceRefresh });
      state.feedVideos = videos;
      const heading = mainEl.querySelector(".view-header h1");
      if (heading) heading.textContent = `Subscriptions (${state.subscriptions.length} channels)`;
      body.className = "";
      body.innerHTML = renderVideoGrid(videos.slice(0, 200));
      bindGridClicks(body);
    } catch (err) {
      toast(`Failed to load subscriptions: ${err}`);
    }
  }

  // ---------------------------------------------------------------------------
  // Subscribed Channels View
  // ---------------------------------------------------------------------------

  async function renderSubscribedChannels() {
    state.subscriptions = await invoke("list_subscriptions");
    mainEl.innerHTML = `
      <div class="view-header">
        <h1>Subscribed Channels (${state.subscriptions.length})</h1>
        <div class="btn-row">
          <button id="btn-ch-import-file" class="btn-primary">Import (.db / .csv / .json / .opml)</button>
          <button id="btn-export-csv" class="btn">Export CSV</button>
          <button id="btn-export-opml" class="btn">Export OPML</button>
        </div>
      </div>
      <div id="channels-list" class="settings-grid"></div>
    `;

    document.getElementById("btn-ch-import-file").onclick = handleImportFile;
    document.getElementById("btn-export-csv").onclick = async () => {
      if (await invoke("export_csv_dialog")) {
        toast("Exported subscriptions CSV.");
      }
    };
    document.getElementById("btn-export-opml").onclick = async () => {
      if (await invoke("export_opml_dialog")) {
        toast("Exported subscriptions OPML.");
      }
    };

    const listEl = document.getElementById("channels-list");
    if (state.subscriptions.length === 0) {
      listEl.innerHTML = `<div class="empty-state">No subscribed channels yet.</div>`;
      return;
    }

    listEl.innerHTML = state.subscriptions
      .map(
        (sub) => `
      <div class="card setting-row">
        <div>
          <strong class="channel-link" data-open-channel="${escapeHtml(sub.channelId)}">${escapeHtml(sub.name)}</strong>
          ${sub.tags.length ? `<div class="video-meta">Tags: ${escapeHtml(sub.tags.join(", "))}</div>` : ""}
        </div>
        <div class="btn-row" style="margin:0">
          <button class="btn" data-open-channel="${escapeHtml(sub.channelId)}">Open</button>
          <button class="btn-danger" data-unsub-id="${escapeHtml(sub.channelId)}">Unsubscribe</button>
        </div>
      </div>
    `
      )
      .join("");

    listEl.querySelectorAll("[data-open-channel]").forEach((el) => {
      el.onclick = () => navigate("channel", el.dataset.openChannel);
    });
    listEl.querySelectorAll("[data-unsub-id]").forEach((el) => {
      el.onclick = async () => {
        const sub = state.subscriptions.find((s) => s.channelId === el.dataset.unsubId);
        if (!confirmUnsubscribe(sub?.name)) return;
        await invoke("unsubscribe_channel", { channelId: el.dataset.unsubId });
        toast("Unsubscribed.");
        renderSubscribedChannels();
      };
    });
  }

  // ---------------------------------------------------------------------------
  // Search View
  // ---------------------------------------------------------------------------

  async function renderSearch(query) {
    state.searchQuery = query;
    mainEl.innerHTML = `
      <div class="view-header">
        <h1>Search: ${escapeHtml(query)}</h1>
      </div>
      <div id="search-body" class="status-banner">Searching YouTube...</div>
    `;

    try {
      const res = await invoke("search_videos", { query, continuation: null });
      state.searchResults = res;
      paintSearchResults();
    } catch (err) {
      document.getElementById("search-body").textContent = `Search failed: ${err}`;
    }
  }

  function paintSearchResults() {
    const body = document.getElementById("search-body");
    const res = state.searchResults;
    if (!res) return;

    const videos = [];
    const channels = [];
    for (const item of res.items) {
      if (item.kind === "video") videos.push(item);
      else if (item.kind === "channel") channels.push(item);
    }

    let html = "";
    if (channels.length > 0) {
      html += `<div class="settings-grid" style="margin-bottom:18px">${channels
        .map(
          (c) => `
        <div class="card setting-row">
          <div>
            <strong>${escapeHtml(c.name)}</strong>
            <div class="video-meta">${escapeHtml(c.subscriberCountText || "")} ${escapeHtml(c.handle || "")}</div>
          </div>
          <button class="btn" data-channel-id="${escapeHtml(c.channelId)}">View Channel</button>
        </div>
      `
        )
        .join("")}</div>`;
    }

    html += renderVideoGrid(videos);
    if (res.continuation) {
      html += `<div class="btn-row" style="justify-content:center;margin-top:20px"><button id="btn-load-more-search" class="btn">Load More Results</button></div>`;
    }

    body.className = "";
    body.innerHTML = html;
    bindGridClicks(body);

    const moreBtn = document.getElementById("btn-load-more-search");
    if (moreBtn) {
      moreBtn.onclick = async () => {
        moreBtn.disabled = true;
        moreBtn.textContent = "Loading...";
        const next = await invoke("search_videos", {
          query: state.searchQuery,
          continuation: res.continuation,
        });
        state.searchResults = {
          query: state.searchQuery,
          items: [...res.items, ...next.items],
          continuation: next.continuation,
        };
        paintSearchResults();
      };
    }
  }

  // ---------------------------------------------------------------------------
  // Channel View
  // ---------------------------------------------------------------------------

  async function renderChannel(idOrHandle, sort = "newest") {
    mainEl.innerHTML = `<div class="status-banner">Loading channel...</div>`;
    try {
      const ch = await invoke("get_channel", {
        idOrHandle,
        sort,
        continuation: null,
        channelName: null,
      });
      state.channel = ch;
      state.subscriptions = await invoke("list_subscriptions");
      paintChannelView();
    } catch (err) {
      mainEl.innerHTML = `<div class="status-banner">Failed to load channel: ${escapeHtml(err)}</div>`;
    }
  }

  function paintChannelView() {
    const ch = state.channel;
    if (!ch) return;
    const isSubbed = state.subscriptions.some((s) => s.channelId === ch.channelId);
    const currentSort = ch.sort || "newest";
    const metaBits = [];
    if (ch.handle) metaBits.push(`<span>${escapeHtml(ch.handle)}</span>`);
    if (!state.settings?.hideChannelSubscriptions && ch.subscriberCountText) {
      metaBits.push(`<span>${escapeHtml(ch.subscriberCountText)}</span>`);
    }

    mainEl.innerHTML = `
      <div class="view-header">
        <div class="channel-header-info">
          ${ch.avatarUrl ? `<img class="channel-avatar" src="${escapeHtml(ch.avatarUrl)}" alt="" />` : ""}
          <div>
            <h1>${escapeHtml(ch.name)}</h1>
            <div class="video-meta">${metaBits.join(' <span class="meta-dot">•</span> ')}</div>
          </div>
        </div>
        <button id="btn-sub-toggle" class="${isSubbed ? "btn-danger" : "btn-primary"}">
          ${isSubbed ? "Unsubscribe" : "Subscribe"}
        </button>
      </div>
      <div class="channel-controls-bar">
        <span class="channel-tab-title">Videos</span>
        <div class="channel-sort-control">
          <label for="sel-channel-sort" class="sort-label">⇅ Sort By</label>
          <select id="sel-channel-sort" class="sort-select">
            <option value="newest" ${currentSort === "newest" ? "selected" : ""}>Newest</option>
            <option value="mostPopular" ${currentSort === "mostPopular" ? "selected" : ""}>Most Popular</option>
            <option value="oldest" ${currentSort === "oldest" ? "selected" : ""}>Oldest</option>
          </select>
        </div>
      </div>
      <div id="channel-videos"></div>
    `;

    paintChannelVideos();

    document.getElementById("btn-sub-toggle").onclick = async () => {
      if (isSubbed) {
        if (!confirmUnsubscribe(ch.name)) return;
        state.subscriptions = await invoke("unsubscribe_channel", { channelId: ch.channelId });
        toast(`Unsubscribed from ${ch.name}`);
      } else {
        state.subscriptions = await invoke("subscribe_channel", {
          channelId: ch.channelId,
          name: ch.name,
          thumbnailUrl: ch.avatarUrl || null,
        });
        toast(`Subscribed to ${ch.name}`);
      }
      paintChannelView();
    };

    const sortSel = document.getElementById("sel-channel-sort");
    sortSel.onchange = async () => {
      const nextSort = sortSel.value;
      const container = document.getElementById("channel-videos");
      sortSel.disabled = true;
      container.innerHTML = `<div class="status-banner">Sorting videos...</div>`;

      try {
        const token = ch.sortTokens?.[nextSort] || null;
        const page = await invoke("get_channel", {
          idOrHandle: ch.channelId,
          sort: nextSort,
          continuation: token,
          channelName: ch.name,
        });

        ch.sort = nextSort;
        ch.videos = page.videos || [];
        ch.continuation = page.continuation || null;
        if (page.sortTokens) {
          ch.sortTokens = {
            newest: page.sortTokens.newest || ch.sortTokens?.newest || null,
            mostPopular: page.sortTokens.mostPopular || ch.sortTokens?.mostPopular || null,
            oldest: page.sortTokens.oldest || ch.sortTokens?.oldest || null,
          };
        }
        paintChannelVideos();
      } catch (err) {
        toast(`Failed to sort channel videos: ${err}`);
        sortSel.value = ch.sort || "newest";
        paintChannelVideos();
      } finally {
        sortSel.disabled = false;
      }
    };
  }

  function paintChannelVideos() {
    const ch = state.channel;
    const container = document.getElementById("channel-videos");
    if (!ch || !container) return;

    let html = renderVideoGrid(ch.videos);
    if (ch.continuation) {
      html += `<div class="btn-row" style="justify-content:center;margin-top:20px"><button id="btn-load-more-channel" class="btn">Load More Videos</button></div>`;
    }
    container.innerHTML = html;
    bindGridClicks(container);

    const moreBtn = document.getElementById("btn-load-more-channel");
    if (moreBtn) {
      moreBtn.onclick = async () => {
        moreBtn.disabled = true;
        moreBtn.textContent = "Loading...";
        try {
          const next = await invoke("get_channel", {
            idOrHandle: ch.channelId,
            sort: ch.sort || "newest",
            continuation: ch.continuation,
            channelName: ch.name,
          });
          ch.videos = [...ch.videos, ...(next.videos || [])];
          ch.continuation = next.continuation || null;
          paintChannelVideos();
        } catch (err) {
          toast(`Failed to load more videos: ${err}`);
          moreBtn.disabled = false;
          moreBtn.textContent = "Load More Videos";
        }
      };
    }
  }

  // ---------------------------------------------------------------------------
  // Watch View (Video Player + SponsorBlock + YouTube Fallback)
  // ---------------------------------------------------------------------------

  async function renderWatch({ videoId, startTime = 0 }) {
    state.skippedSegments.clear();
    mainEl.innerHTML = `<div class="watch-container"><div class="status-banner">Loading video ${escapeHtml(videoId)}...</div></div>`;

    try {
      const watch = await invoke("prepare_watch", { videoId });
      state.watch = watch;
      state.subscriptions = await invoke("list_subscriptions");
      const isSubbed = state.subscriptions.some((s) => s.channelId === watch.details.authorId);

      const defaultRate = state.settings?.defaultPlayback || 1.0;
      const defaultVol = state.settings?.defaultVolume ?? 1.0;

      const formatOptions = watch.formats
        .map(
          (f) =>
            `<option value="${escapeHtml(f.proxyUrl)}" ${
              f.proxyUrl === watch.muxedStreamUrl ? "selected" : ""
            }>${escapeHtml(f.label)} (${escapeHtml(f.mimeType.split(";")[0])})</option>`
        )
        .join("");

      const speedOptions = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 1.75, 2]
        .map(
          (r) =>
            `<option value="${r}" ${Math.abs(r - defaultRate) < 0.01 ? "selected" : ""}>${r}x</option>`
        )
        .join("");

      const captionTracks = watch.captions
        .map(
          (c, i) =>
            `<track kind="subtitles" srclang="${escapeHtml(c.languageCode)}" label="${escapeHtml(c.name)}" src="${escapeHtml(c.proxyUrl)}" ${
              i === 0 && state.settings?.enableSubtitlesByDefault ? "default" : ""
            } />`
        )
        .join("");

      const sbMarkers =
        watch.details.lengthSeconds > 0 && watch.sponsorSegments.length > 0
          ? `<div class="sb-bar" title="SponsorBlock segments">${watch.sponsorSegments
              .map((seg) => {
                const left = (seg.startSeconds / watch.details.lengthSeconds) * 100;
                const width = Math.max(
                  0.6,
                  ((seg.endSeconds - seg.startSeconds) / watch.details.lengthSeconds) * 100
                );
                return `<div class="sb-segment" style="left:${left}%;width:${width}%" title="${escapeHtml(seg.category)}: ${formatDuration(seg.startSeconds)}-${formatDuration(seg.endSeconds)}"></div>`;
              })
              .join("")}</div>`
          : "";

      mainEl.innerHTML = `
        <div class="watch-container">
          <div id="player-stage" class="player-stage">
            <video id="video-player" controls playsinline crossorigin="anonymous">
              ${captionTracks}
            </video>
          </div>
          ${sbMarkers}

          <div class="player-toolbar">
            <div class="toolbar-group">
              <label>Quality: <select id="sel-format"><option value="auto">Auto (DASH)</option></select></label>
              <label>Speed: <select id="sel-speed">${speedOptions}</select></label>
              <button id="btn-pip" class="btn">PiP</button>
              <button id="btn-reload-watch" class="btn">Reload</button>
            </div>
            <div class="toolbar-group">
              <button id="btn-yt-fallback" class="btn" title="Switch between OpenTube player and YouTube's own player">
                YouTube Player
              </button>
              <button id="btn-fav" class="btn">★ Favorite</button>
              <button id="btn-open-yt" class="btn">Open in Browser</button>
            </div>
          </div>

          <div class="watch-header">
            <h1 class="watch-title">${escapeHtml(watch.details.title)}</h1>
            <div class="watch-info-row">
              <div>
                <strong class="channel-link" id="watch-author">${escapeHtml(watch.details.author)}</strong>
                <div class="video-meta">
                  ${!state.settings?.hideChannelSubscriptions && watch.details.subscriberCountText ? `<span>${escapeHtml(watch.details.subscriberCountText)}</span>` : ""}
                  ${!state.settings?.hideVideoViews && watch.details.viewCount ? `<span>${escapeHtml(formatViews(watch.details.viewCount))}</span>` : ""}
                  <span>${watch.usesAccount ? "Signed-in session" : "Anonymous session"}</span>
                </div>
              </div>
              <button id="btn-watch-sub" class="${isSubbed ? "btn-danger" : "btn-primary"}">
                ${isSubbed ? "Unsubscribe" : "Subscribe"}
              </button>
            </div>
          </div>

          ${
            !state.settings?.hideVideoDescription
              ? `<div id="watch-desc" class="watch-description"></div>`
              : ""
          }
        </div>
      `;

      const videoEl = document.getElementById("video-player");
      const formatSel = document.getElementById("sel-format");
      const speedSel = document.getElementById("sel-speed");
      const fallbackBtn = document.getElementById("btn-yt-fallback");

      // Render description with clickable timestamps
      const descEl = document.getElementById("watch-desc");
      if (descEl) {
        const escaped = escapeHtml(watch.details.descriptionText || "No description.");
        descEl.innerHTML = escaped.replace(
          /\b(\d{1,2}:)?(\d{1,2}):(\d{2})\b/g,
          (match) => `<button class="timestamp-link" data-ts="${match}">${match}</button>`
        );
        descEl.querySelectorAll("[data-ts]").forEach((btn) => {
          btn.onclick = () => {
            const parts = btn.dataset.ts.split(":").map(Number);
            const secs =
              parts.length === 3
                ? parts[0] * 3600 + parts[1] * 60 + parts[2]
                : parts[0] * 60 + parts[1];
            if (videoEl && !state.usingFallback) {
              videoEl.currentTime = secs;
              videoEl.play().catch(() => {});
            }
          };
        });
      }

      // Wire adaptive DASH playback via Shaka Player (falls back to muxed MP4 if needed)
      videoEl.volume = defaultVol;
      videoEl.playbackRate = defaultRate;

      const hasAdaptiveDash = watch.formats.some((f) => f.hasVideo && !f.hasAudio) &&
        watch.formats.some((f) => f.hasAudio && !f.hasVideo);

      let loadedWithShaka = false;
      if (hasAdaptiveDash && window.shaka && shaka.Player.isBrowserSupported()) {
        try {
          shaka.polyfill.installAll();
          const player = new shaka.Player();
          await player.attach(videoEl);
          state.shakaPlayer = player;

          player.addEventListener("error", async (ev) => {
            console.error("Shaka error", ev.detail);
            if (state.settings?.useYoutubePlayerFallback && !state.usingFallback) {
              toast("OpenTube player error — switching to YouTube's player.");
              await toggleYoutubeFallback(true, Math.floor(videoEl.currentTime || 0));
            }
          });

          await player.load(watch.manifestUrl);
          loadedWithShaka = true;

          // Build deduplicated resolution list from Shaka variant tracks
          const tracks = player.getVariantTracks();
          const byHeight = new Map();
          for (const tr of tracks) {
            if (!tr.height) continue;
            const prev = byHeight.get(tr.height);
            if (!prev || (tr.bandwidth || 0) > (prev.bandwidth || 0)) {
              byHeight.set(tr.height, tr);
            }
          }
          const sortedHeights = Array.from(byHeight.keys()).sort((a, b) => b - a);
          formatSel.innerHTML =
            `<option value="auto">Auto (DASH)</option>` +
            sortedHeights
              .map((h) => `<option value="h:${h}">${h}p</option>`)
              .join("");

          // Select user's preferred default quality if available
          const targetH = parseInt(state.settings?.defaultQuality || "720", 10);
          if (!Number.isNaN(targetH) && sortedHeights.length > 0) {
            const bestMatch = sortedHeights.find((h) => h <= targetH) ?? sortedHeights[sortedHeights.length - 1];
            const chosen = byHeight.get(bestMatch);
            if (chosen) {
              player.configure({ abr: { enabled: false } });
              player.selectVariantTrack(chosen, true);
              formatSel.value = `h:${bestMatch}`;
            }
          }

          formatSel.onchange = () => {
            if (formatSel.value === "auto") {
              player.configure({ abr: { enabled: true } });
            } else if (formatSel.value.startsWith("h:")) {
              const h = parseInt(formatSel.value.slice(2), 10);
              const tr = byHeight.get(h);
              if (tr) {
                player.configure({ abr: { enabled: false } });
                player.selectVariantTrack(tr, true);
              }
            }
          };

          if (startTime > 0) {
            videoEl.currentTime = startTime;
          }
          if (state.settings?.autoplayVideos) {
            videoEl.play().catch(() => {});
          }
        } catch (shakaErr) {
          console.warn("Shaka DASH load failed, falling back to muxed stream:", shakaErr);
          if (state.shakaPlayer) {
            await state.shakaPlayer.destroy().catch(() => {});
            state.shakaPlayer = null;
          }
        }
      }

      if (!loadedWithShaka) {
        formatSel.innerHTML = formatOptions || `<option value="">No stream</option>`;
        const initialSrc = watch.muxedStreamUrl || watch.formats[0]?.proxyUrl || "";
        if (initialSrc) {
          videoEl.src = initialSrc;
          if (startTime > 0) {
            videoEl.addEventListener(
              "loadedmetadata",
              () => {
                videoEl.currentTime = startTime;
              },
              { once: true }
            );
          }
          if (state.settings?.autoplayVideos) {
            videoEl.play().catch(() => {});
          }
        }

        formatSel.onchange = () => {
          const cur = videoEl.currentTime;
          const wasPlaying = !videoEl.paused;
          videoEl.src = formatSel.value;
          videoEl.currentTime = cur;
          videoEl.playbackRate = Number(speedSel.value);
          if (wasPlaying) videoEl.play().catch(() => {});
        };
      }

      // Record watch history
      invoke("record_watch_history", {
        entry: {
          videoId: watch.details.videoId,
          title: watch.details.title,
          author: watch.details.author,
          authorId: watch.details.authorId,
          lengthSeconds: watch.details.lengthSeconds,
          published: watch.details.published,
          watchProgress: startTime,
          timeWatched: Date.now(),
          lastViewedPlaylistId: null,
          lastViewedPlaylistType: null,
          lastViewedPlaylistItemId: null,
        },
      }).catch(() => {});

      videoEl.addEventListener("play", () => invoke("set_prevent_sleep", { active: true }));
      videoEl.addEventListener("pause", () => invoke("set_prevent_sleep", { active: false }));
      videoEl.addEventListener("ended", () => invoke("set_prevent_sleep", { active: false }));

      // SponsorBlock auto-skip + watch progress persistence
      videoEl.addEventListener("timeupdate", () => {
        const t = videoEl.currentTime;
        if (state.settings?.useSponsorBlock && watch.sponsorSegments.length > 0) {
          for (const seg of watch.sponsorSegments) {
            if (
              !state.skippedSegments.has(seg.uuid) &&
              t >= seg.startSeconds &&
              t < seg.endSeconds - 0.5
            ) {
              state.skippedSegments.add(seg.uuid);
              videoEl.currentTime = seg.endSeconds;
              if (state.settings.sponsorBlockShowSkippedToast) {
                toast(`Skipped ${seg.category} segment`);
              }
              break;
            }
          }
        }

        const now = Date.now();
        if (now - state.lastProgressSave > 5000 && t > 2) {
          state.lastProgressSave = now;
          invoke("update_watch_progress", {
            videoId: watch.details.videoId,
            watchProgress: t,
          }).catch(() => {});
        }
      });

      // Automatic YouTube player fallback on playback failure
      videoEl.addEventListener("error", async () => {
        if (state.settings?.useYoutubePlayerFallback && !state.usingFallback) {
          toast("OpenTube player failed — switching to YouTube's player.");
          await toggleYoutubeFallback(true, Math.floor(videoEl.currentTime || 0));
        } else {
          toast("Video stream failed to load. Try another stream or enable YouTube Player Fallback.");
        }
      });

      speedSel.onchange = () => {
        videoEl.playbackRate = Number(speedSel.value);
      };

      document.getElementById("btn-pip").onclick = async () => {
        try {
          if (document.pictureInPictureElement) {
            await document.exitPictureInPicture();
          } else {
            await videoEl.requestPictureInPicture();
          }
        } catch (err) {
          toast(`PiP unavailable: ${err}`);
        }
      };

      document.getElementById("btn-reload-watch").onclick = () =>
        navigate("watch", { videoId, startTime: Math.floor(videoEl.currentTime || 0) });

      fallbackBtn.onclick = async () => {
        await toggleYoutubeFallback(!state.usingFallback, Math.floor(videoEl.currentTime || 0));
      };

      document.getElementById("btn-fav").onclick = async () => {
        await invoke("add_video_to_playlist", {
          playlistId: "favorites",
          video: {
            playlistItemId: `${watch.details.videoId}-${Date.now()}`,
            videoId: watch.details.videoId,
            title: watch.details.title,
            author: watch.details.author,
            authorId: watch.details.authorId,
            lengthSeconds: watch.details.lengthSeconds,
            published: watch.details.published,
            timeAdded: Date.now(),
          },
        });
        toast("Added to Favorites.");
      };

      document.getElementById("btn-open-yt").onclick = () =>
        invoke("open_external_url", {
          url: `https://www.youtube.com/watch?v=${watch.details.videoId}`,
        });

      document.getElementById("watch-author").onclick = () => {
        if (watch.details.authorId) navigate("channel", watch.details.authorId);
      };

      document.getElementById("btn-watch-sub").onclick = async () => {
        if (isSubbed) {
          if (!confirmUnsubscribe(watch.details.author)) return;
          await invoke("unsubscribe_channel", { channelId: watch.details.authorId });
          toast(`Unsubscribed from ${watch.details.author}`);
        } else {
          await invoke("subscribe_channel", {
            channelId: watch.details.authorId,
            name: watch.details.author,
            thumbnailUrl: watch.details.authorThumbnailUrl || null,
          });
          toast(`Subscribed to ${watch.details.author}`);
        }
        renderWatch({ videoId, startTime: Math.floor(videoEl.currentTime || 0) });
      };

      // Auto-switch immediately if InnerTube reported unplayable and fallback is enabled
      if (watch.shouldFallback && state.settings?.useYoutubePlayerFallback) {
        toast("Switching to YouTube's player (fallback).");
        await toggleYoutubeFallback(true, startTime);
      }
    } catch (err) {
      mainEl.innerHTML = `<div class="watch-container"><div class="status-banner">Failed to load video: ${escapeHtml(err)}</div></div>`;
    }
  }

  async function toggleYoutubeFallback(enable, startSeconds = 0) {
    const stage = document.getElementById("player-stage");
    const videoEl = document.getElementById("video-player");
    const btn = document.getElementById("btn-yt-fallback");
    if (!stage || !state.watch) return;

    if (enable) {
      if (videoEl) videoEl.pause();
      const rect = stage.getBoundingClientRect();
      try {
        await invoke("open_youtube_fallback", {
          videoId: state.watch.details.videoId,
          startSeconds,
          x: rect.left,
          y: rect.top,
          width: rect.width,
          height: rect.height,
        });
        state.usingFallback = true;
        if (btn) btn.textContent = "Back to OpenTube Player";

        const syncBounds = () => {
          if (!state.usingFallback) return;
          const r = stage.getBoundingClientRect();
          invoke("resize_youtube_fallback", {
            x: r.left,
            y: r.top,
            width: r.width,
            height: r.height,
          }).catch(() => {});
        };

        state.fallbackResizeObserver = new ResizeObserver(syncBounds);
        state.fallbackResizeObserver.observe(stage);
        mainEl.addEventListener("scroll", syncBounds, { passive: true });
      } catch (err) {
        toast(`Could not open YouTube player fallback: ${err}`);
      }
    } else {
      state.usingFallback = false;
      if (state.fallbackResizeObserver) {
        state.fallbackResizeObserver.disconnect();
        state.fallbackResizeObserver = null;
      }
      await invoke("close_youtube_fallback").catch(() => {});
      if (btn) btn.textContent = "YouTube Player";
    }
  }

  // ---------------------------------------------------------------------------
  // History & Playlists Views
  // ---------------------------------------------------------------------------

  async function renderHistory() {
    const entries = await invoke("list_history");
    const progressMap = new Map(entries.map((e) => [e.videoId, e.watchProgress]));
    mainEl.innerHTML = `
      <div class="view-header">
        <h1>Watch History (${entries.length})</h1>
        <button id="btn-clear-history" class="btn-danger">Clear Local History</button>
      </div>
      <div id="history-grid">${renderVideoGrid(entries, { showProgressMap: progressMap })}</div>
    `;
    bindGridClicks(document.getElementById("history-grid"));
    document.getElementById("btn-clear-history").onclick = async () => {
      await invoke("clear_history");
      toast("Local watch history cleared.");
      renderHistory();
    };
  }

  async function renderPlaylists() {
    const playlists = await invoke("list_playlists");
    mainEl.innerHTML = `
      <div class="view-header">
        <h1>Your Playlists</h1>
        <button id="btn-new-playlist" class="btn-primary">New Playlist</button>
      </div>
      <div id="playlists-list" class="settings-grid"></div>
    `;

    document.getElementById("btn-new-playlist").onclick = async () => {
      const name = prompt("Playlist name:");
      if (name && name.trim()) {
        await invoke("create_playlist", { name: name.trim(), description: "" });
        renderPlaylists();
      }
    };

    const listEl = document.getElementById("playlists-list");
    listEl.innerHTML = playlists
      .map(
        (pl) => `
      <div class="card">
        <div class="setting-row">
          <div>
            <strong>${escapeHtml(pl.name)}</strong>
            <div class="video-meta">${pl.videos.length} video(s)</div>
          </div>
          ${
            !pl.protected
              ? `<button class="btn-danger" data-del-pl="${escapeHtml(pl.id)}">Delete</button>`
              : `<span class="video-meta">Protected</span>`
          }
        </div>
        ${pl.videos.length > 0 ? renderVideoGrid(pl.videos) : ""}
      </div>
    `
      )
      .join("");

    bindGridClicks(listEl);
    listEl.querySelectorAll("[data-del-pl]").forEach((btn) => {
      btn.onclick = async () => {
        await invoke("delete_playlist", { playlistId: btn.dataset.delPl });
        toast("Playlist deleted.");
        renderPlaylists();
      };
    });
  }

  // ---------------------------------------------------------------------------
  // Settings View (YouTube Account + Data Import + Theme/Player/SponsorBlock)
  // ---------------------------------------------------------------------------

  async function handleImportFile() {
    try {
      const report = await invoke("import_file_dialog");
      if (!report) return;
      toast(
        `Imported ${report.subscriptionsImported} channels, ${report.playlistsImported} playlists, ${report.historyImported} history items, ${report.settingsImported} settings.`
      );
      state.settings = await invoke("get_settings");
      applyTheme();
      if (state.view === "subscriptions") renderSubscriptions(true);
      else if (state.view === "channels") renderSubscribedChannels();
    } catch (err) {
      toast(`Import failed: ${err}`);
    }
  }

  async function handleImportFreeTube() {
    try {
      const report = await invoke("import_freetube_dir_dialog");
      if (!report) return;
      toast(
        `Imported ${report.subscriptionsImported} channels, ${report.playlistsImported} playlists, ${report.historyImported} history items, ${report.settingsImported} settings.`
      );
      state.settings = await invoke("get_settings");
      applyTheme();
      if (state.view === "subscriptions") renderSubscriptions(true);
      else if (state.view === "channels") renderSubscribedChannels();
    } catch (err) {
      toast(`Import failed: ${err}`);
    }
  }

  async function renderSettings() {
    state.settings = await invoke("get_settings");
    state.account = await invoke("account_status");
    updateAccountPill();
    const s = state.settings;
    const acc = state.account;

    mainEl.innerHTML = `
      <div class="view-header"><h1>Settings</h1></div>
      <div class="settings-grid">
        <section class="card">
          <h2>YouTube Account (Optional)</h2>
          <p class="video-meta">
            Sign in through your real Chrome/Edge window (no automation flags). Cookies are captured over a private DevTools pipe and stored with OS encryption (DPAPI / Secret Service). Subscriptions, history, and playlists stay strictly local.
          </p>
          <div id="account-status-msg" class="status-banner">
            Status: <strong>${acc.signedIn ? (acc.enabled ? "Signed in (Active)" : "Signed in (Paused)") : "Not signed in"}</strong>
          </div>
          <div class="btn-row">
            <button id="btn-acc-signin" class="btn-primary">Sign in with Chrome / Edge</button>
            <button id="btn-acc-finish" class="btn">Finish sign in</button>
            <button id="btn-acc-import" class="btn">Import cookies.txt</button>
            <button id="btn-acc-clear-hist" class="btn" ${!acc.signedIn ? "disabled" : ""}>Delete YouTube Watch History</button>
            <button id="btn-acc-signout" class="btn-danger" ${!acc.signedIn ? "disabled" : ""}>Sign out</button>
          </div>
          <div class="setting-row" style="margin-top:12px">
            <label for="chk-acc-enabled">Use account for playback and requests</label>
            <input id="chk-acc-enabled" type="checkbox" ${acc.enabled ? "checked" : ""} ${!acc.signedIn ? "disabled" : ""} />
          </div>
          <div class="setting-row">
            <label for="chk-yt-fallback">Use YouTube's player when OpenTube's player fails</label>
            <input id="chk-yt-fallback" type="checkbox" ${s.useYoutubePlayerFallback ? "checked" : ""} />
          </div>
        </section>

        <section class="card">
          <h2>Subscription</h2>
          <div class="setting-row">
            <label for="chk-fetch-auto">Fetch Feed Automatically</label>
            <input id="chk-fetch-auto" type="checkbox" ${s.fetchSubscriptionsAutomatically ? "checked" : ""} />
          </div>
          <div class="setting-row">
            <label for="chk-use-rss">Fetch Feeds from RSS</label>
            <input id="chk-use-rss" type="checkbox" ${s.useRssFeeds ? "checked" : ""} />
          </div>
          <div class="setting-row">
            <label for="chk-confirm-unsub">Confirm Before Unsubscribing</label>
            <input id="chk-confirm-unsub" type="checkbox" ${s.unsubscriptionPopupStatus ? "checked" : ""} />
          </div>
          <div class="setting-row">
            <label for="chk-limit-per-channel">Limit the number of videos displayed for each channel</label>
            <input id="chk-limit-per-channel" type="checkbox" ${s.onlyShowLatestFromChannel ? "checked" : ""} />
          </div>
          <div id="row-limit-slider" class="setting-row ${s.onlyShowLatestFromChannel ? "" : "hidden"}">
            <label for="rng-limit-per-channel">To: <strong id="lbl-limit-per-channel">${s.onlyShowLatestFromChannelNumber || 1}</strong></label>
            <div class="slider-control">
              <input
                id="rng-limit-per-channel"
                type="range"
                min="1"
                max="15"
                step="1"
                value="${Math.min(15, Math.max(1, s.onlyShowLatestFromChannelNumber || 1))}"
              />
            </div>
          </div>
        </section>

        <section class="card">
          <h2>Data Migration & Backup</h2>
          <p class="video-meta">
            Pick an individual <code>.db</code> (e.g. <code>freetube-subscriptions-*.db</code>), YouTube <code>.csv</code>, <code>.json</code>, or <code>.opml</code> file — or import a whole FreeTube data folder at once.
          </p>
          <div class="btn-row">
            <button id="btn-set-import-file" class="btn-primary">Import File (.db / .csv / .json / .opml)</button>
            <button id="btn-set-import-ft" class="btn">Import Full FreeTube Folder</button>
            <button id="btn-set-export-csv" class="btn">Export CSV</button>
            <button id="btn-set-export-opml" class="btn">Export OPML</button>
          </div>
        </section>

        <section class="card">
          <h2>Appearance & General</h2>
          <div class="setting-row">
            <label for="sel-theme">Base Theme</label>
            <select id="sel-theme">
              ${["system", "dark", "light", "black", "nordic", "dracula"]
                .map((t) => `<option value="${t}" ${s.baseTheme === t ? "selected" : ""}>${t}</option>`)
                .join("")}
            </select>
          </div>
          <div class="setting-row">
            <label for="chk-tray">Hide to tray on minimize</label>
            <input id="chk-tray" type="checkbox" ${s.hideToTrayOnMinimize ? "checked" : ""} />
          </div>
          <div class="setting-row">
            <label for="chk-suggestions">Enable search suggestions</label>
            <input id="chk-suggestions" type="checkbox" ${s.enableSearchSuggestions ? "checked" : ""} />
          </div>
          <div class="setting-row">
            <label for="chk-updates">Check for updates</label>
            <input id="chk-updates" type="checkbox" ${s.checkForUpdates ? "checked" : ""} />
          </div>
        </section>

        <section class="card">
          <h2>Player & SponsorBlock</h2>
          <div class="setting-row">
            <label for="chk-autoplay">Autoplay videos</label>
            <input id="chk-autoplay" type="checkbox" ${s.autoplayVideos ? "checked" : ""} />
          </div>
          <div class="setting-row">
            <label for="sel-default-speed">Default playback rate</label>
            <select id="sel-default-speed">
              ${[0.25, 0.5, 0.75, 1, 1.25, 1.5, 1.75, 2]
                .map((r) => `<option value="${r}" ${Math.abs(s.defaultPlayback - r) < 0.01 ? "selected" : ""}>${r}x</option>`)
                .join("")}
            </select>
          </div>
          <div class="setting-row">
            <label for="chk-sb">Enable SponsorBlock segment skipping</label>
            <input id="chk-sb" type="checkbox" ${s.useSponsorBlock ? "checked" : ""} />
          </div>
        </section>

        <section class="card">
          <h2>Distraction Free</h2>
          <div class="setting-row">
            <label for="chk-hide-views">Hide video view counts</label>
            <input id="chk-hide-views" type="checkbox" ${s.hideVideoViews ? "checked" : ""} />
          </div>
          <div class="setting-row">
            <label for="chk-hide-subs">Hide subscriber counts</label>
            <input id="chk-hide-subs" type="checkbox" ${s.hideChannelSubscriptions ? "checked" : ""} />
          </div>
          <div class="setting-row">
            <label for="chk-hide-desc">Hide video description</label>
            <input id="chk-hide-desc" type="checkbox" ${s.hideVideoDescription ? "checked" : ""} />
          </div>
        </section>
      </div>
    `;

    const statusBanner = document.getElementById("account-status-msg");
    const savePatch = async (patch) => {
      state.settings = await invoke("save_settings", {
        settings: { ...state.settings, ...patch },
      });
      applyTheme();
      toast("Settings saved.");
    };

    document.getElementById("btn-acc-signin").onclick = async () => {
      const res = await invoke("account_sign_in");
      state.account = res.status;
      updateAccountPill();
      statusBanner.textContent = res.message;
    };

    document.getElementById("btn-acc-finish").onclick = async () => {
      statusBanner.textContent = "Closing browser and capturing YouTube cookies...";
      const res = await invoke("account_finish_sign_in");
      state.account = res.status;
      updateAccountPill();
      statusBanner.textContent = res.message;
      toast(res.message);
      if (res.status.signedIn) renderSettings();
    };

    document.getElementById("btn-acc-import").onclick = async () => {
      const res = await invoke("account_import_cookies_dialog");
      state.account = res.status;
      updateAccountPill();
      statusBanner.textContent = res.message;
      toast(res.message);
      if (res.status.signedIn) renderSettings();
    };

    document.getElementById("btn-acc-clear-hist").onclick = async () => {
      if (!confirm("Permanently clear watch history stored on your YouTube account? Local OpenTube history will not be touched.")) return;
      try {
        const msg = await invoke("account_clear_watch_history");
        toast(msg);
      } catch (err) {
        toast(`Failed: ${err}`);
      }
    };

    document.getElementById("btn-acc-signout").onclick = async () => {
      const res = await invoke("account_sign_out");
      state.account = res.status;
      updateAccountPill();
      toast(res.message);
      renderSettings();
    };

    document.getElementById("chk-acc-enabled").onchange = async (e) => {
      state.account = await invoke("account_set_enabled", { enabled: e.target.checked });
      updateAccountPill();
      toast(state.account.enabled ? "YouTube account enabled." : "YouTube account paused.");
    };

    document.getElementById("chk-fetch-auto").onchange = (e) =>
      savePatch({ fetchSubscriptionsAutomatically: e.target.checked });
    document.getElementById("chk-use-rss").onchange = (e) =>
      savePatch({ useRssFeeds: e.target.checked });
    document.getElementById("chk-confirm-unsub").onchange = (e) =>
      savePatch({ unsubscriptionPopupStatus: e.target.checked });

    const limitSliderRow = document.getElementById("row-limit-slider");
    const limitSlider = document.getElementById("rng-limit-per-channel");
    const limitLabel = document.getElementById("lbl-limit-per-channel");

    document.getElementById("chk-limit-per-channel").onchange = (e) => {
      limitSliderRow.classList.toggle("hidden", !e.target.checked);
      savePatch({ onlyShowLatestFromChannel: e.target.checked });
    };
    limitSlider.oninput = (e) => {
      limitLabel.textContent = e.target.value;
    };
    limitSlider.onchange = (e) => {
      const n = Math.max(1, Math.min(15, parseInt(e.target.value, 10) || 1));
      limitLabel.textContent = String(n);
      savePatch({ onlyShowLatestFromChannelNumber: n });
    };

    document.getElementById("chk-yt-fallback").onchange = (e) =>
      savePatch({ useYoutubePlayerFallback: e.target.checked });
    document.getElementById("sel-theme").onchange = (e) =>
      savePatch({ baseTheme: e.target.value });
    document.getElementById("chk-tray").onchange = (e) =>
      savePatch({ hideToTrayOnMinimize: e.target.checked });
    document.getElementById("chk-suggestions").onchange = (e) =>
      savePatch({ enableSearchSuggestions: e.target.checked });
    document.getElementById("chk-updates").onchange = (e) =>
      savePatch({ checkForUpdates: e.target.checked });
    document.getElementById("chk-autoplay").onchange = (e) =>
      savePatch({ autoplayVideos: e.target.checked });
    document.getElementById("sel-default-speed").onchange = (e) =>
      savePatch({ defaultPlayback: Number(e.target.value) });
    document.getElementById("chk-sb").onchange = (e) =>
      savePatch({ useSponsorBlock: e.target.checked });
    document.getElementById("chk-hide-views").onchange = (e) =>
      savePatch({ hideVideoViews: e.target.checked });
    document.getElementById("chk-hide-subs").onchange = (e) =>
      savePatch({ hideChannelSubscriptions: e.target.checked });
    document.getElementById("chk-hide-desc").onchange = (e) =>
      savePatch({ hideVideoDescription: e.target.checked });

    document.getElementById("btn-set-import-file").onclick = handleImportFile;
    document.getElementById("btn-set-import-ft").onclick = handleImportFreeTube;
    document.getElementById("btn-set-export-csv").onclick = async () => {
      if (await invoke("export_csv_dialog")) toast("Exported subscriptions CSV.");
    };
    document.getElementById("btn-set-export-opml").onclick = async () => {
      if (await invoke("export_opml_dialog")) toast("Exported OPML.");
    };
  }

  // ---------------------------------------------------------------------------
  // Global Events & Boot
  // ---------------------------------------------------------------------------

  document.getElementById("btn-toggle-sidebar").onclick = () => {
    sidebarEl.classList.toggle("collapsed");
  };

  document.getElementById("btn-home").onclick = () => navigate("subscriptions");
  accountPill.onclick = () => navigate("settings");

  document.querySelectorAll(".nav-item").forEach((btn) => {
    btn.addEventListener("click", () => navigate(btn.dataset.view));
  });

  searchForm.addEventListener("submit", (ev) => {
    ev.preventDefault();
    suggestionsEl.classList.add("hidden");
    const q = searchInput.value.trim();
    if (!q) return;
    const directVideoId = extractVideoIdFromInput(q);
    if (directVideoId) {
      navigate("watch", { videoId: directVideoId });
    } else {
      navigate("search", q);
    }
  });

  let suggestionTimer = null;
  searchInput.addEventListener("input", () => {
    clearTimeout(suggestionTimer);
    const q = searchInput.value.trim();
    if (!q || !state.settings?.enableSearchSuggestions || extractVideoIdFromInput(q)) {
      suggestionsEl.classList.add("hidden");
      return;
    }
    suggestionTimer = setTimeout(async () => {
      try {
        const items = await invoke("search_suggestions", { query: q });
        if (!items || items.length === 0) {
          suggestionsEl.classList.add("hidden");
          return;
        }
        suggestionsEl.innerHTML = items
          .slice(0, 8)
          .map((s) => `<button type="button" class="suggestion-item">${escapeHtml(s)}</button>`)
          .join("");
        suggestionsEl.classList.remove("hidden");
        suggestionsEl.querySelectorAll(".suggestion-item").forEach((b) => {
          b.onclick = () => {
            searchInput.value = b.textContent;
            suggestionsEl.classList.add("hidden");
            navigate("search", b.textContent);
          };
        });
      } catch {
        suggestionsEl.classList.add("hidden");
      }
    }, 180);
  });

  document.addEventListener("click", (ev) => {
    if (!searchForm.contains(ev.target)) {
      suggestionsEl.classList.add("hidden");
    }
  });

  // Video player keyboard shortcuts when Watch view is active
  document.addEventListener("keydown", (ev) => {
    if (
      state.view !== "watch" ||
      state.usingFallback ||
      ["INPUT", "TEXTAREA", "SELECT"].includes(document.activeElement?.tagName)
    ) {
      return;
    }
    const videoEl = document.getElementById("video-player");
    if (!videoEl) return;

    const skip = state.settings?.defaultSkipInterval || 5;
    switch (ev.key.toLowerCase()) {
      case "k":
      case " ":
        ev.preventDefault();
        videoEl.paused ? videoEl.play().catch(() => {}) : videoEl.pause();
        break;
      case "j":
        videoEl.currentTime = Math.max(0, videoEl.currentTime - 10);
        break;
      case "l":
        videoEl.currentTime = Math.min(videoEl.duration || 0, videoEl.currentTime + 10);
        break;
      case "arrowleft":
        videoEl.currentTime = Math.max(0, videoEl.currentTime - skip);
        break;
      case "arrowright":
        videoEl.currentTime = Math.min(videoEl.duration || 0, videoEl.currentTime + skip);
        break;
      case "m":
        videoEl.muted = !videoEl.muted;
        break;
      case "f":
        if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
        else videoEl.requestFullscreen().catch(() => {});
        break;
    }
  });

  async function boot() {
    try {
      state.settings = await invoke("get_settings");
      state.account = await invoke("account_status");
      applyTheme();
      updateAccountPill();
      await navigate("subscriptions");
    } catch (err) {
      mainEl.innerHTML = `<div class="status-banner">Failed to start OpenTube: ${escapeHtml(err)}</div>`;
    }
  }

  boot();
})();
