// Minimal browser-API bridge for OpenTube's Rust WASM frontend (ot-ui-wasm).
// Handles Shaka Player adaptive DASH (video+audio, audio-only, multi-language audio),
// WebVTT caption rendering, offscreen canvas screenshot capture, fallback ResizeObserver
// syncing, clipboard copy, and fullscreen/PiP.
(() => {
  let activeShaka = null;
  let activeVideoEl = null;
  let variantByHeight = new Map();
  let currentAudioLang = "";
  let currentAudioRole = "";
  let fallbackObserver = null;
  let fallbackScrollEl = null;
  let fallbackScrollHandler = null;

  // Live video rotation state (0, 90, 180, 270 deg) + responsive contain-fit observer
  let activeRotationDeg = 0;
  let rotationVideoEl = null;
  let rotationStageEl = null;
  let rotationObserver = null;
  let rotationMetaHandler = null;

  // In-memory caption cache and active renderer state
  const captionCache = new Map();
  let activeCaptionUrl = "";
  let activeCaptionCues = [];
  let captionVideoEl = null;
  let captionTimeHandler = null;

  function matchesAudioTrack(tr, lang, role, allowLangPrefix = false) {
    if (!lang && !role) return true;
    const trLang = (tr.audioLanguage || tr.language || "").toLowerCase();
    const wantLang = (lang || "").toLowerCase();
    const trRoles = Array.isArray(tr.audioRoles)
      ? tr.audioRoles
      : Array.isArray(tr.roles)
        ? tr.roles
        : [];
    const langOk =
      !wantLang ||
      trLang === wantLang ||
      (allowLangPrefix && trLang.split("-")[0] === wantLang.split("-")[0]);
    const roleOk = !role || trRoles.length === 0 || trRoles.includes(role);
    return langOk && roleOk;
  }

  function rebuildVariantMap(player) {
    const tracks = player.getVariantTracks();
    let pool = tracks.filter((tr) => matchesAudioTrack(tr, currentAudioLang, currentAudioRole, false));
    if (pool.length === 0 && currentAudioLang) {
      pool = tracks.filter((tr) => matchesAudioTrack(tr, currentAudioLang, currentAudioRole, true));
    }
    if (pool.length === 0 && currentAudioLang) {
      pool = tracks.filter((tr) => matchesAudioTrack(tr, currentAudioLang, "", true));
    }
    if (pool.length === 0 && currentAudioRole) {
      pool = tracks.filter((tr) => matchesAudioTrack(tr, "", currentAudioRole, false));
    }
    if (pool.length === 0) {
      pool = tracks;
    }

    variantByHeight = new Map();
    for (const tr of pool) {
      if (!tr.height) continue;
      const prev = variantByHeight.get(tr.height);
      if (!prev || (tr.bandwidth || 0) > (prev.bandwidth || 0)) {
        variantByHeight.set(tr.height, tr);
      }
    }
    return pool;
  }

  function detachCaptionListener() {
    if (captionVideoEl && captionTimeHandler) {
      captionVideoEl.removeEventListener("timeupdate", captionTimeHandler);
      captionVideoEl.removeEventListener("seeked", captionTimeHandler);
      captionVideoEl.removeEventListener("loadeddata", captionTimeHandler);
      captionVideoEl.removeEventListener("playing", captionTimeHandler);
    }
    captionVideoEl = null;
    captionTimeHandler = null;
  }

  function renderActiveCaption(videoEl) {
    const box = document.getElementById("player-captions");
    if (!box) return;
    if (!videoEl || !activeCaptionUrl || activeCaptionCues.length === 0) {
      box.textContent = "";
      box.classList.add("hidden");
      return;
    }
    const t = videoEl.currentTime || 0;
    const lines = [];
    for (let i = 0; i < activeCaptionCues.length; i++) {
      const cue = activeCaptionCues[i];
      if (t >= cue.start && t < cue.end) {
        const cueLines = cue.text.split("\n");
        for (const ln of cueLines) {
          const trimmed = ln.trim();
          if (trimmed && lines[lines.length - 1] !== trimmed) {
            lines.push(trimmed);
          }
        }
      }
    }
    if (lines.length === 0) {
      box.textContent = "";
      box.classList.add("hidden");
    } else {
      box.textContent = lines.join("\n");
      box.classList.remove("hidden");
    }
  }

  function parseVttTimestamp(raw) {
    const clean = raw.trim().replace(",", ".");
    const parts = clean.split(":");
    if (parts.length === 3) {
      return Number(parts[0]) * 3600 + Number(parts[1]) * 60 + Number(parts[2]);
    }
    if (parts.length === 2) {
      return Number(parts[0]) * 60 + Number(parts[1]);
    }
    return NaN;
  }

  function decodeHtmlEntities(str) {
    return str
      .replace(/&amp;/g, "&")
      .replace(/&lt;/g, "<")
      .replace(/&gt;/g, ">")
      .replace(/&quot;/g, "\"")
      .replace(/&#39;/g, "'")
      .replace(/&apos;/g, "'")
      .replace(/&nbsp;/g, " ");
  }

  function parseWebVtt(rawText) {
    const text = (rawText || "").replace(/^\uFEFF/, "").replace(/\r\n/g, "\n").replace(/\r/g, "\n");
    const blocks = text.split(/\n{2,}/);
    const cues = [];
    for (const block of blocks) {
      const lines = block.split("\n").map((l) => l.trimEnd());
      const arrowIdx = lines.findIndex((l) => l.includes("-->"));
      if (arrowIdx < 0) continue;
      const timing = lines[arrowIdx];
      const [startPart, rest] = timing.split("-->");
      if (!startPart || !rest) continue;
      const endPart = rest.trim().split(/\s+/)[0];
      const start = parseVttTimestamp(startPart);
      const end = parseVttTimestamp(endPart);
      if (!Number.isFinite(start) || !Number.isFinite(end) || end <= start) continue;

      const bodyLines = lines
        .slice(arrowIdx + 1)
        .map((l) => decodeHtmlEntities(l.replace(/<[^>]+>/g, "")).trim())
        .filter((l) => l.length > 0);
      if (bodyLines.length === 0) continue;
      cues.push({ start, end, text: bodyLines.join("\n") });
    }
    return cues;
  }

  function normalizeRotationDeg(deg) {
    const n = Math.round(Number(deg) || 0);
    const snapped = Math.round(n / 90) * 90;
    return ((snapped % 360) + 360) % 360;
  }

  function applyVideoRotationTransform() {
    if (!rotationVideoEl) return;
    const deg = activeRotationDeg;
    if (deg === 0) {
      rotationVideoEl.style.transform = "";
      return;
    }
    if (deg === 180) {
      rotationVideoEl.style.transform = "rotate(180deg)";
      return;
    }
    // For 90° / 270°, compute exact contain-fit scale so the rotated frame fills the stage
    // cleanly with zero clipping across normal, theater, fullscreen, and portrait displays.
    const stageRect = (rotationStageEl || rotationVideoEl).getBoundingClientRect();
    const sw = Math.max(1, stageRect.width);
    const sh = Math.max(1, stageRect.height);
    const vw = rotationVideoEl.videoWidth || sw;
    const vh = rotationVideoEl.videoHeight || sh;
    const baseFit = Math.min(sw / vw, sh / vh);
    const rw = vw * baseFit;
    const rh = vh * baseFit;
    const scale = Math.min(sw / Math.max(1, rh), sh / Math.max(1, rw));
    rotationVideoEl.style.transform = `rotate(${deg}deg) scale(${scale.toFixed(6)})`;
  }

  function detachRotationObserver() {
    if (rotationObserver) {
      rotationObserver.disconnect();
      rotationObserver = null;
    }
    if (rotationVideoEl && rotationMetaHandler) {
      rotationVideoEl.removeEventListener("loadedmetadata", rotationMetaHandler);
      rotationVideoEl.removeEventListener("resize", rotationMetaHandler);
    }
    rotationMetaHandler = null;
    rotationVideoEl = null;
    rotationStageEl = null;
  }

  function setVideoRotation(videoEl, stageEl, deg) {
    activeRotationDeg = normalizeRotationDeg(deg);
    if (!videoEl) {
      detachRotationObserver();
      return activeRotationDeg;
    }
    if (rotationVideoEl !== videoEl || rotationStageEl !== stageEl) {
      detachRotationObserver();
      rotationVideoEl = videoEl;
      rotationStageEl = stageEl || videoEl.parentElement;
      rotationMetaHandler = () => applyVideoRotationTransform();
      videoEl.addEventListener("loadedmetadata", rotationMetaHandler);
      videoEl.addEventListener("resize", rotationMetaHandler);
      if (rotationStageEl && typeof ResizeObserver === "function") {
        rotationObserver = new ResizeObserver(() => applyVideoRotationTransform());
        rotationObserver.observe(rotationStageEl);
      }
    }
    applyVideoRotationTransform();
    return activeRotationDeg;
  }

  async function destroyPlayer() {
    detachRotationObserver();
    activeRotationDeg = 0;
    if (activeVideoEl) {
      activeVideoEl.dispatchEvent(
        new CustomEvent("ot-buffering", { detail: { buffering: false } })
      );
    }
    if (activeShaka) {
      const p = activeShaka;
      activeShaka = null;
      activeVideoEl = null;
      variantByHeight = new Map();
      currentAudioLang = "";
      currentAudioRole = "";
      await p.destroy().catch(() => {});
    }
  }

  // Target MSE SourceBuffer byte budget (~72 MiB, safely under Chromium/WebView2's ~150 MiB
  // and WebKitGTK's ~300 MiB quotas) so normal 720p/1080p/1440p streams keep a deep 30-90s
  // instant-seek MSE buffer from Rust's RAM DVR while 100+ Mbps 4K60 stays lean (10s/5s).
  const MSE_TARGET_BUFFER_BYTES = 72 * 1024 * 1024;

  function computeAdaptiveMseBuffer(bandwidthBps) {
    const bps = Number(bandwidthBps);
    const bytesPerSec = Math.max((Number.isFinite(bps) && bps > 0 ? bps : 4_000_000) / 8, 125_000);
    const totalSecs = Math.floor(MSE_TARGET_BUFFER_BYTES / bytesPerSec);
    const bufferingGoal = Math.max(10, Math.min(90, Math.round(totalSecs * 0.78)));
    const bufferBehind = Math.max(5, Math.min(30, Math.round(totalSecs * 0.22)));
    const segmentPrefetchLimit = bufferingGoal >= 20 ? 2 : 1;
    return { bufferingGoal, bufferBehind, segmentPrefetchLimit };
  }

  function applyAdaptiveMseBuffer(player, fallbackBps) {
    if (!player) return;
    const active = player.getVariantTracks().find((t) => t.active);
    const trackBps = active
      ? (active.videoBandwidth || 0) + (active.audioBandwidth || 0) || active.bandwidth || 0
      : 0;
    const next = computeAdaptiveMseBuffer(trackBps || fallbackBps);
    const cur = player.getConfiguration()?.streaming;
    if (
      !cur ||
      cur.bufferingGoal !== next.bufferingGoal ||
      cur.bufferBehind !== next.bufferBehind ||
      cur.segmentPrefetchLimit !== next.segmentPrefetchLimit
    ) {
      player.configure({ streaming: next });
    }
  }

  async function mountDash(
    videoEl,
    manifestUrl,
    defaultQuality,
    preferredAudioLang,
    preferredAudioRole,
    startTime,
    onErrorCb
  ) {
    await destroyPlayer();
    if (!window.shaka || !shaka.Player.isBrowserSupported()) {
      return { ok: false, heights: [], selectedHeight: null };
    }
    try {
      shaka.polyfill.installAll();
      const player = new shaka.Player();
      await player.attach(videoEl);
      const parsedTargetH = parseInt(defaultQuality || "720", 10);
      const hasNumericTarget = !Number.isNaN(parsedTargetH) && parsedTargetH > 0;
      const initialBwEstimate = !hasNumericTarget
        ? 8_000_000
        : parsedTargetH >= 2000
          ? 30_000_000
          : parsedTargetH >= 1300
            ? 15_000_000
            : parsedTargetH >= 1000
              ? 8_000_000
              : parsedTargetH >= 700
                ? 4_000_000
                : 2_000_000;

      const initialMse = computeAdaptiveMseBuffer(initialBwEstimate);

      const cfg = {
        abr: {
          defaultBandwidthEstimate: initialBwEstimate,
          restrictions: hasNumericTarget ? { maxHeight: parsedTargetH } : {},
        },
        manifest: {
          retryParameters: {
            maxAttempts: 4,
            baseDelay: 400,
            backoffFactor: 1.5,
            fuzzFactor: 0.3,
            timeout: 45000,
          },
        },
        streaming: {
          // Keep a compact 0.25s rebuffer cushion after seeks/stalls so playback does not starve
          // on 1-frame readiness while minimizing extra segment fetches when seeking near a
          // segment tail inside the local RAM/Disk DVR buffer.
          rebufferingGoal: 0.25,
          // Dynamically sized from the active stream bitrate (10s..90s ahead / 5s..30s behind)
          // to stay well within MSE SourceBuffer quotas (~72 MiB target) while giving instant
          // zero-refetch scrubbing on 720p/1080p/1440p and safe lean buffering on 100+ Mbps 4K60.
          bufferingGoal: initialMse.bufferingGoal,
          bufferBehind: initialMse.bufferBehind,
          segmentPrefetchLimit: initialMse.segmentPrefetchLimit,
          gapDetectionThreshold: 0.5,
          gapJumpTimerTime: 0.25,
          stallEnabled: true,
          stallThreshold: 1.5,
          stallSkip: 0.1,
          safeSeekOffset: 5,
          retryParameters: {
            maxAttempts: 5,
            baseDelay: 400,
            backoffFactor: 1.5,
            fuzzFactor: 0.3,
            timeout: 120000,
          },
        },
      };
      if (preferredAudioLang || preferredAudioRole) {
        cfg.preferredAudio = [
          {
            language: preferredAudioLang || "",
            role: preferredAudioRole || "",
            label: "",
            channelCount: 2,
            codec: "",
          },
        ];
      }
      if (preferredAudioLang) {
        cfg.preferredAudioLanguage = preferredAudioLang;
      }
      if (preferredAudioRole) {
        cfg.preferredAudioRole = preferredAudioRole;
      }
      player.configure(cfg);
      activeShaka = player;
      activeVideoEl = videoEl;
      currentAudioLang = preferredAudioLang || "";
      currentAudioRole = preferredAudioRole || "";

      const notifyQuality = () => {
        applyAdaptiveMseBuffer(player, initialBwEstimate);
        if (activeVideoEl) {
          activeVideoEl.dispatchEvent(new Event("ot-quality-change"));
        }
      };
      player.addEventListener("adaptation", notifyQuality);
      player.addEventListener("variantchanged", notifyQuality);
      player.addEventListener("buffering", (ev) => {
        if (activeVideoEl) {
          activeVideoEl.dispatchEvent(
            new CustomEvent("ot-buffering", {
              detail: { buffering: Boolean(ev?.buffering) },
            })
          );
        }
      });

      player.addEventListener("error", (ev) => {
        console.error("Shaka player error:", ev.detail);
        if (typeof onErrorCb === "function") {
          onErrorCb(String(ev.detail?.message || ev.detail?.code || "Shaka playback error"));
        }
      });

      const resumeAt =
        typeof startTime === "number" && Number.isFinite(startTime) && startTime > 0 ? startTime : null;
      await player.load(manifestUrl, resumeAt);

      if (currentAudioLang) {
        try {
          player.selectAudioLanguage(currentAudioLang, currentAudioRole || undefined);
        } catch (err) {
          console.warn("selectAudioLanguage warning:", err);
        }
      }

      const pool = rebuildVariantMap(player);
      const heights = Array.from(variantByHeight.keys()).sort((a, b) => b - a);
      let selectedHeight = null;

      if (heights.length > 0) {
        if (hasNumericTarget) {
          const bestMatch = heights.find((h) => h <= parsedTargetH) ?? heights[heights.length - 1];
          const chosen = variantByHeight.get(bestMatch);
          if (chosen) {
            const curActive = player.getVariantTracks().find((t) => t.active);
            player.configure({
              abr: { enabled: false, restrictions: { maxHeight: Infinity } },
            });
            // Keep the already-buffered startup segment when Shaka already loaded the chosen track.
            if (!curActive || curActive.id !== chosen.id) {
              player.selectVariantTrack(chosen, true);
            }
            selectedHeight = bestMatch;
          }
        }
      } else if (pool.length > 0) {
        // Audio-only DASH MPD: select the highest-bitrate variant for the preferred language.
        const bestAudio = pool.reduce((a, b) =>
          (b.audioBandwidth || b.bandwidth || 0) > (a.audioBandwidth || a.bandwidth || 0) ? b : a
        );
        player.configure({ abr: { enabled: false } });
        const curActive = player.getVariantTracks().find((t) => t.active);
        if (!curActive || curActive.id !== bestAudio.id) {
          player.selectVariantTrack(bestAudio, true);
        }
      }

      applyAdaptiveMseBuffer(player, initialBwEstimate);
      return { ok: true, heights, selectedHeight };
    } catch (err) {
      console.warn("Shaka DASH mount failed:", err);
      await destroyPlayer();
      return { ok: false, heights: [], selectedHeight: null };
    }
  }

  function selectDashQuality(value) {
    if (!activeShaka) return false;
    let changed = false;
    if (value === "auto") {
      activeShaka.configure({
        abr: { enabled: true, restrictions: { maxHeight: Infinity } },
      });
      changed = true;
    } else if (typeof value === "string" && value.startsWith("h:")) {
      const h = parseInt(value.slice(2), 10);
      const tr = variantByHeight.get(h);
      if (tr) {
        activeShaka.configure({
          abr: { enabled: false, restrictions: { maxHeight: Infinity } },
        });
        // Preserve 0.5s of currently playing buffer for a seamless transition into the new resolution.
        activeShaka.selectVariantTrack(tr, true, 0.5);
        changed = true;
      }
    }
    if (changed) {
      applyAdaptiveMseBuffer(activeShaka);
      if (activeVideoEl) {
        activeVideoEl.dispatchEvent(new Event("ot-quality-change"));
      }
    }
    return changed;
  }

  function selectDashAudioTrack(language, role) {
    if (!activeShaka) return false;
    const prevTracks = activeShaka.getVariantTracks();
    const curActive = prevTracks.find((t) => t.active);
    const abrEnabled = Boolean(activeShaka.getConfiguration()?.abr?.enabled);
    const lockedHeight = !abrEnabled && curActive && curActive.height ? curActive.height : null;

    currentAudioLang = language || "";
    currentAudioRole = role || "";

    try {
      activeShaka.selectAudioLanguage(currentAudioLang, currentAudioRole || undefined);
    } catch (err) {
      console.warn("selectAudioLanguage failed:", err);
    }

    const pool = rebuildVariantMap(activeShaka);
    if (lockedHeight && variantByHeight.has(lockedHeight)) {
      activeShaka.selectVariantTrack(variantByHeight.get(lockedHeight), true);
    } else if (variantByHeight.size === 0 && pool.length > 0) {
      const bestAudio = pool.reduce((a, b) =>
        (b.audioBandwidth || b.bandwidth || 0) > (a.audioBandwidth || a.bandwidth || 0) ? b : a
      );
      activeShaka.selectVariantTrack(bestAudio, true);
    } else if (!abrEnabled && variantByHeight.size > 0 && curActive?.height) {
      const heights = Array.from(variantByHeight.keys()).sort((a, b) => b - a);
      const nearest = heights.find((h) => h <= curActive.height) ?? heights[heights.length - 1];
      const chosen = variantByHeight.get(nearest);
      if (chosen) {
        activeShaka.selectVariantTrack(chosen, true);
      }
    }

    applyAdaptiveMseBuffer(activeShaka);
    if (activeVideoEl) {
      activeVideoEl.dispatchEvent(new Event("ot-quality-change"));
    }
    return true;
  }

  function getActiveDashHeight() {
    if (!activeShaka) return 0;
    const tracks = activeShaka.getVariantTracks();
    const active = tracks.find((t) => t.active && t.height);
    return active ? Number(active.height) || 0 : 0;
  }

  function setCaptionTrack(videoEl, trackUrl) {
    const url = (trackUrl || "").trim();
    activeCaptionUrl = url;

    if (!videoEl || !url) {
      activeCaptionCues = [];
      detachCaptionListener();
      renderActiveCaption(videoEl);
      return;
    }

    if (captionVideoEl !== videoEl) {
      detachCaptionListener();
      captionVideoEl = videoEl;
      captionTimeHandler = () => renderActiveCaption(videoEl);
      videoEl.addEventListener("timeupdate", captionTimeHandler);
      videoEl.addEventListener("seeked", captionTimeHandler);
      videoEl.addEventListener("loadeddata", captionTimeHandler);
      videoEl.addEventListener("playing", captionTimeHandler);
    }

    const applyCues = (cues) => {
      if (activeCaptionUrl !== url) return;
      activeCaptionCues = cues;
      renderActiveCaption(videoEl);
    };

    if (captionCache.has(url)) {
      applyCues(captionCache.get(url));
      return;
    }

    activeCaptionCues = [];
    renderActiveCaption(videoEl);

    fetch(url)
      .then((resp) => (resp.ok ? resp.text() : ""))
      .then((vttText) => {
        const cues = parseWebVtt(vttText);
        if (cues.length > 0) {
          captionCache.set(url, cues);
        }
        applyCues(cues);
      })
      .catch((err) => {
        console.warn("Caption fetch failed:", err);
      });
  }

  async function captureScreenshot(videoEl, format, qualityPct, toClipboard) {
    if (!videoEl || !videoEl.videoWidth || !videoEl.videoHeight) {
      return { ok: false, error: "Video frame is not ready yet." };
    }
    const vw = videoEl.videoWidth;
    const vh = videoEl.videoHeight;
    const deg = rotationVideoEl === videoEl ? activeRotationDeg : 0;
    const quarterTurn = deg === 90 || deg === 270;
    const canvas = document.createElement("canvas");
    canvas.width = quarterTurn ? vh : vw;
    canvas.height = quarterTurn ? vw : vh;
    const ctx = canvas.getContext("2d");
    if (deg !== 0) {
      ctx.translate(canvas.width / 2, canvas.height / 2);
      ctx.rotate((deg * Math.PI) / 180);
      ctx.drawImage(videoEl, -vw / 2, -vh / 2, vw, vh);
    } else {
      ctx.drawImage(videoEl, 0, 0, vw, vh);
    }

    const fmt = (format || "png").toLowerCase();
    const mime =
      fmt === "jpg" || fmt === "jpeg"
        ? "image/jpeg"
        : fmt === "webp"
          ? "image/webp"
          : "image/png";
    const q = Math.max(0.1, Math.min(1.0, (Number(qualityPct) || 95) / 100));

    const blob = await new Promise((resolve) => canvas.toBlob(resolve, mime, q));
    if (!blob) {
      return { ok: false, error: "Could not encode video frame." };
    }

    if (toClipboard && navigator.clipboard && window.ClipboardItem) {
      try {
        const pngBlob =
          mime === "image/png"
            ? blob
            : await new Promise((resolve) => canvas.toBlob(resolve, "image/png"));
        await navigator.clipboard.write([new ClipboardItem({ "image/png": pngBlob })]);
        return { ok: true, copiedToClipboard: true, bytes: [] };
      } catch (err) {
        console.warn("Clipboard image write unavailable, falling back to file save:", err);
      }
    }

    const buf = await blob.arrayBuffer();
    return {
      ok: true,
      copiedToClipboard: false,
      bytes: Array.from(new Uint8Array(buf)),
    };
  }

  function observeFallbackBounds(stageEl, scrollEl, onRectCb) {
    stopFallbackObserver();
    if (!stageEl) return;
    const emit = () => {
      const r = stageEl.getBoundingClientRect();
      onRectCb(r.left, r.top, r.width, r.height);
    };
    fallbackObserver = new ResizeObserver(emit);
    fallbackObserver.observe(stageEl);
    fallbackScrollEl = scrollEl;
    fallbackScrollHandler = emit;
    if (scrollEl) {
      scrollEl.addEventListener("scroll", emit, { passive: true });
    }
  }

  function stopFallbackObserver() {
    if (fallbackObserver) {
      fallbackObserver.disconnect();
      fallbackObserver = null;
    }
    if (fallbackScrollEl && fallbackScrollHandler) {
      fallbackScrollEl.removeEventListener("scroll", fallbackScrollHandler);
    }
    fallbackScrollEl = null;
    fallbackScrollHandler = null;
  }

  async function togglePip(videoEl) {
    if (!videoEl) return;
    if (document.pictureInPictureElement) {
      await document.exitPictureInPicture();
    } else {
      await videoEl.requestPictureInPicture();
    }
  }

  async function toggleFullscreen(el) {
    if (!el) return;
    if (document.fullscreenElement) {
      await document.exitFullscreen();
    } else {
      await el.requestFullscreen();
    }
  }

  async function copyText(text) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(text);
    }
  }

  async function fetchDvrStatus(url) {
    if (!url) return null;
    try {
      const resp = await fetch(url, { cache: "no-store" });
      if (!resp.ok) return null;
      return await resp.json();
    } catch {
      return null;
    }
  }

  async function invokeTauri(cmd, args) {
    return window.__TAURI__.core.invoke(cmd, args || {});
  }

  function listenTauriEvent(eventName, cb) {
    if (window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen) {
      window.__TAURI__.event
        .listen(eventName, (ev) => {
          if (typeof cb === "function") cb(ev.payload);
        })
        .catch((err) => console.warn("Event listen failed:", eventName, err));
    }
  }

  window.otBridge = {
    invokeTauri,
    listenTauriEvent,
    mountDash,
    destroyPlayer,
    selectDashQuality,
    selectDashAudioTrack,
    getActiveDashHeight,
    setCaptionTrack,
    setVideoRotation,
    fetchDvrStatus,
    captureScreenshot,
    observeFallbackBounds,
    stopFallbackObserver,
    togglePip,
    toggleFullscreen,
    copyText,
  };
})();
