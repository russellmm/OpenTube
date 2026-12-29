# OpenTube Security Audit, Packaging & Parity Sign-Off (Phase 6)

## Security Audit Checklist

| Guarantee | Implementation & Verification | Status |
| --- | --- | --- |
| **Zero plaintext cookies on disk** | Windows uses Win32 DPAPI (`CryptProtectData` with app entropy) to `account-cookies.bin`; Linux uses OS Secret Service (`keyring` `sync-secret-service`). Both refuse plaintext fallback. Verified by `dpapi_round_trip_encrypts_cookies_on_disk` unit test. | Verified |
| **Zero open TCP ports during browser sign-in** | Sign-in launches a normal Chromium window with zero debugging flags (`browser.rs`). Cookie capture launches headless Chromium with `--remote-debugging-pipe` over anonymous OS pipes on fd 3 / fd 4 (`cdp_pipe.rs`, Win32 `lpReserved2` / Unix `dup2`). Verified live with `ot-cli account test-cdp-pipe`. | Verified |
| **Strict `youtube.com` cookie scoping** | `is_youtube_domain` rejects all non-YouTube domains before persisting cookies; `sign_out()` clears memory, deletes encrypted cookies, and removes `account-browser-profile/`. | Verified |
| **Loopback-only authenticated media proxy & ephemeral DVR container** | `ot-sabr::MediaProxyServer` binds strictly to `127.0.0.1:0`, enforces a random per-launch UUID v4 token via constant-time comparison across `/manifest`, `/stream`, `/caption`, and `/dvr-status`, anchors DASH MPD segment URLs strictly to the bound loopback address (ignoring untrusted `Host` headers), includes CORS headers on all responses (including errors), and returns `X-Content-Type-Options: nosniff` and `Cache-Control: no-store`. In Disk DVR mode, ephemeral `<temp_dir>/opentube-dvr/sabr-<pid>-<uuid>.dvr` files are deleted automatically on session drop and orphaned files from prior crashed processes are swept on proxy startup; RAM DVR mode creates zero temp files. | Verified |
| **Isolated YouTube Player Fallback & BotGuard WebViews** | Both `ytfallback` and the temporary hidden `otbotguard` PO-token minter / `n`-sig decipher WebView run in isolated `.incognito(true)` profiles, are mounted/destroyed strictly off the main UI thread (`spawn_blocking`), and have **zero** Tauri IPC capability grants (`capabilities/default.json` grants access only to `"main"`). `otbotguard` loads only `https://www.youtube.com/robots.txt`, blocks all other navigations, and returns results exclusively via cancelled `on_navigation` callbacks on `https://opentube.invalid/...` (never touching the network). `ytfallback` injects consent + active signed-in cookies natively via `Webview::set_cookie` and opens non-watch links externally. | Verified |
| **No tracking cookies leaked** | `reqwest` is compiled without the `cookies` feature across `ot-innertube`, `ot-sabr`, and `ot-sponsorblock`; SponsorBlock uses 4-hex-char SHA-256 hash-prefix lookups only. | Verified |
| **Clean-room `MIT OR Apache-2.0` licensing** | Zero files copied from FreeTube; all crates, Rust WASM UI, CSS, and custom OpenTube icon are original; vendored `shaka-player@5.3.8` is Apache-2.0 (`apps/desktop/frontend/vendor/SHAKA-LICENSE`). | Verified |

## Packaging & Deployment

### Windows Portable Release (`dist/OpenTube-windows-x64/`)

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\build-windows-portable.ps1
```

Produces a self-contained portable folder (`OpenTube.exe`, `ot-cli.exe`, licenses, README) with embedded WASM frontend, vendored Shaka Player, and custom multi-resolution `.ico` icon. User data stays under `%APPDATA%\OpenTube\`, making upgrades safe (without deleting local `downloads\` or user data) with:

```powershell
robocopy dist\OpenTube-windows-x64 C:\StandAlone\OpenTube /E /XD downloads /XF *.sqlite* *.db account* *.mp4 *.mkv *.mp3
```

### Linux Release (`.deb` / `AppImage` or Portable)

Install prerequisites (Debian/Ubuntu):

```bash
sudo apt install -y \
  libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
  librsvg2-dev libssl-dev libsecret-1-dev pkg-config build-essential \
  gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav
```

Build:

```bash
bash ./scripts/build-linux-release.sh
```

- If `cargo-tauri` is installed, builds `.deb` and `.AppImage` bundles under `target/release/bundle/`.
- Otherwise builds standalone stripped release binaries into `dist/OpenTube-linux-x64/`.
- Runtime checklist on Linux (X11 & Wayland): verify GStreamer H.264/VP9/AV1 playback in WebKitGTK, Secret Service cookie storage (`libsecret-1-0`), Unix `dup2` CDP pipe (`ot-cli account test-cdp-pipe`), tray icon (`libayatana-appindicator3-1`), and fullscreen/window-bounds persistence.

## Feature Parity Sign-Off (Confirmed Scope)

- [x] Full-length signed-out & signed-in ad-free adaptive DASH playback (up to 4K60) via primary `WEB` SABR UMP + BotGuard PO-token + `player_es6` `n`-sig engine (hardened with exact MP4 `sidx`/WebM `Cues` indexing, proactive RAM/Disk DVR look-ahead buffer up to 50% of free RAM / 64 GB, companion audio co-fetching & gap filling, throttled-connection auto-recovery, live `Remaining SABR backoff time` pill, live toolbar DVR/download telemetry pill & sky-blue DVR seek-bar indicator, multi-language audio with Original default, Audio-Only DASH, PO-token/InnerTube captions, and isolated YouTube Player Fallback)
- [x] Lossless video/audio downloads & interactive Clip Scrubber (`ot-download` + external FFmpeg `-c copy` to `.mp4`/`.mkv`/`.mp3`, Mark In/Out `I`/`O`, clip preview, and headless `ot-cli download`/`clip`)
- [x] Subscriptions: unified list with tags & filter pills, long-form `UULF` RSS (no Shorts) with automatic Upcoming Premiere detection, distinct **Premiere / UPCOMING** badges & one-click **Hide Premieres** toggle, strict newest-first sorting, relative upload dates + exact tooltips, per-channel limit (`1–15`), Grid/List view, Load More pagination, and dimmed **Watched** video cards with `Watched` badge & progress strip
- [x] Channels: circular-avatar Subscribed Channels tile grid with search, tag filters, and automatic/manual avatar backfill for CSV/OPML imports; individual channel pages with **Home**, **Videos** (**Sort By: Newest / Most Popular / Oldest** + Load More), and **About** tabs
- [x] Search with granular **Sort By / Upload Date (+ custom date range) / Type / Duration / View Bounds / Result Count / Feature Chips** filters + live suggestions + Search History + direct Video & Playlist URL paste
- [x] Local Playlists (create, rename, delete, sort, remove videos) + Remote YouTube Playlists
- [x] Watch History (sort modes, filter, automatic save on pause/seek/leave/exit & direct Shaka resume across all views, remove item, clear local history)
- [x] Watch Player: Shaka DASH with clean unobscured overlay controls, **FreeTube-style translucent player settings menu** (gear icon with red `HD`/`4K`/`8K` badge for Captions, Playback Speed, Resolution, Rotation, and Loop), **90° Left/Right live video rotation** (`R`/`Shift+R`, contain-fit scaling, upright rotated screenshots), preservation of all Watch overrides across Reload, live **DVR & real-time download telemetry pill** + sky-blue DVR seek-bar layer, live **`Remaining SABR backoff time`** pill, **live storyboard timeline thumbnail previews** (with chapter labels and integrated SponsorBlock seekbar markers across normal/theater/fullscreen), in-stage HUD pill, fullscreen `↑`/`↓` 2% volume & `←`/`→` seek shortcuts, multi-language audio selector, Audio-Only DASH mode, Theater mode, PiP, Fullscreen, Canvas Screenshots, clickable description timestamps, keyboard shortcuts (`?`), per-category SponsorBlock colors & actions, YouTube Player Fallback
- [x] All 11 Settings panels (General kept in full minus Invidious, Theme + UI Scale + Accent Colors, Player + **DVR Look-Ahead Buffer** with live RAM readout & Screenshots, Downloads, Subscription, Distraction Free + Hidden Channels/Forbidden Titles, Privacy, SponsorBlock, YouTube Account, Data & Backup, About with automatic compile-time build timestamp)
- [x] Window layout persistence (size, position, maximized state, monitor bounds safety, sidebar collapse state) + custom OpenTube icon
- [x] Data portability: `.db`, `.csv`, `.json` (Takeout & full OpenTube backup), `.opml`, and FreeTube folder import
