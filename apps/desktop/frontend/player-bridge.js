// Minimal browser-API bridge for OpenTube's Rust WASM frontend (ot-ui-wasm).
// Handles only Shaka Player adaptive DASH, offscreen canvas screenshot capture,
// fallback ResizeObserver syncing, clipboard copy, and fullscreen/PiP.
(() => {
  let activeShaka = null;
  let activeVideoEl = null;
  let variantByHeight = new Map();
  let fallbackObserver = null;
  let fallbackScrollEl = null;
  let fallbackScrollHandler = null;

  async function destroyPlayer() {
    if (activeShaka) {
      const p = activeShaka;
      activeShaka = null;
      activeVideoEl = null;
      variantByHeight = new Map();
      await p.destroy().catch(() => {});
    }
  }

  async function mountDash(videoEl, manifestUrl, defaultQuality, startTime, onErrorCb) {
    await destroyPlayer();
    if (!window.shaka || !shaka.Player.isBrowserSupported()) {
      return { ok: false, heights: [], selectedHeight: null };
    }
    try {
      shaka.polyfill.installAll();
      const player = new shaka.Player();
      await player.attach(videoEl);
      player.configure({
        manifest: {
          retryParameters: {
            maxAttempts: 4,
            baseDelay: 500,
            backoffFactor: 1.5,
            fuzzFactor: 0.3,
            timeout: 45000,
          },
        },
        streaming: {
          bufferingGoal: 20,
          rebufferingGoal: 2,
          bufferBehind: 30,
          retryParameters: {
            maxAttempts: 5,
            baseDelay: 500,
            backoffFactor: 1.5,
            fuzzFactor: 0.3,
            timeout: 60000,
          },
        },
      });
      activeShaka = player;
      activeVideoEl = videoEl;

      const notifyQuality = () => {
        if (activeVideoEl) {
          activeVideoEl.dispatchEvent(new Event("ot-quality-change"));
        }
      };
      player.addEventListener("adaptation", notifyQuality);
      player.addEventListener("variantchanged", notifyQuality);

      player.addEventListener("error", (ev) => {
        console.error("Shaka player error:", ev.detail);
        if (typeof onErrorCb === "function") {
          onErrorCb(String(ev.detail?.message || ev.detail?.code || "Shaka playback error"));
        }
      });

      const resumeAt = typeof startTime === "number" && Number.isFinite(startTime) && startTime > 0 ? startTime : null;
      await player.load(manifestUrl, resumeAt);

      const tracks = player.getVariantTracks();
      variantByHeight = new Map();
      for (const tr of tracks) {
        if (!tr.height) continue;
        const prev = variantByHeight.get(tr.height);
        if (!prev || (tr.bandwidth || 0) > (prev.bandwidth || 0)) {
          variantByHeight.set(tr.height, tr);
        }
      }

      const heights = Array.from(variantByHeight.keys()).sort((a, b) => b - a);
      let selectedHeight = null;
      const targetH = parseInt(defaultQuality || "720", 10);
      if (!Number.isNaN(targetH) && heights.length > 0) {
        const bestMatch = heights.find((h) => h <= targetH) ?? heights[heights.length - 1];
        const chosen = variantByHeight.get(bestMatch);
        if (chosen) {
          player.configure({ abr: { enabled: false } });
          player.selectVariantTrack(chosen, true);
          selectedHeight = bestMatch;
        }
      }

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
      activeShaka.configure({ abr: { enabled: true } });
      changed = true;
    } else if (typeof value === "string" && value.startsWith("h:")) {
      const h = parseInt(value.slice(2), 10);
      const tr = variantByHeight.get(h);
      if (tr) {
        activeShaka.configure({ abr: { enabled: false } });
        activeShaka.selectVariantTrack(tr, true);
        changed = true;
      }
    }
    if (changed && activeVideoEl) {
      activeVideoEl.dispatchEvent(new Event("ot-quality-change"));
    }
    return changed;
  }

  function getActiveDashHeight() {
    if (!activeShaka) return 0;
    const tracks = activeShaka.getVariantTracks();
    const active = tracks.find((t) => t.active && t.height);
    return active ? Number(active.height) || 0 : 0;
  }

  function setCaptionTrack(videoEl, langCode) {
    if (!videoEl || !videoEl.textTracks) return;
    for (let i = 0; i < videoEl.textTracks.length; i++) {
      const tt = videoEl.textTracks[i];
      tt.mode = langCode && tt.language === langCode ? "showing" : "disabled";
    }
  }

  async function captureScreenshot(videoEl, format, qualityPct, toClipboard) {
    if (!videoEl || !videoEl.videoWidth || !videoEl.videoHeight) {
      return { ok: false, error: "Video frame is not ready yet." };
    }
    const canvas = document.createElement("canvas");
    canvas.width = videoEl.videoWidth;
    canvas.height = videoEl.videoHeight;
    const ctx = canvas.getContext("2d");
    ctx.drawImage(videoEl, 0, 0, canvas.width, canvas.height);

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
    getActiveDashHeight,
    setCaptionTrack,
    captureScreenshot,
    observeFallbackBounds,
    stopFallbackObserver,
    togglePip,
    toggleFullscreen,
    copyText,
  };
})();
