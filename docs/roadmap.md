# OpenTube Feature Roadmap

This document tracks post-Phase-6 features and enhancements for **OpenTube**.

## Implemented Post-Phase-6 Enhancements

### 1. Channel Page Tabs — Home & About *(Implemented)*
- Add **Home** and **About** tabs to the Channel view alongside the existing **Videos** tab (which already supports **Newest**, **Most Popular**, and **Oldest** sorting plus Load More pagination).
- **Home tab:** Displays channel featured videos and horizontal/grid shelves returned by YouTube's channel Home page.
- **About tab:** Displays the full channel description, channel statistics (subscribers, total views, video count, join date, country), and clickable external links.
- *(Future expansion: Posts, Playlists, and Search Channel tabs.)*

### 2. Granular YouTube Search Filters *(Implemented — enhanced in v0.6.0)*
- Support YouTube InnerTube search filter parameters plus client-side precision bounds directly in the Search view and CLI:
  - **Sort By:** Relevance, Upload Date, View Count, Rating
  - **Upload Date:** Any, Last Hour, Today, This Week, This Month, This Year, plus custom **After / Before** date ranges
  - **Type:** All, Video, Channel, Playlist
  - **Duration & Views:** Any, Under 4 minutes, 4–20 minutes, Over 20 minutes, plus exact min/max duration, min/max view count bounds, configurable result count, and YouTube feature chips (`4K`, `HD`, `Live`, `Subtitles/CC`, `Creative Commons`, etc.)

### 4. Channel Avatar Backfill for CSV / OPML Imports *(Implemented)*
- Automatically backfill missing channel avatar (`thumbnail_url`) entries in SQLite for subscriptions imported from CSV or OPML (which do not include channel pictures).
- Automatically updates the stored avatar whenever a subscribed channel is visited, runs a bounded background backfill after CSV/OPML import or on the Channels view, and offers a manual **Refresh Avatars** button.

### 8. Primary Native Stream Engine — BotGuard PO Token + Full `WEB` SABR UMP *(Implemented)*
- Promoted `WEB` SABR UMP to OpenTube's **primary** ad-free native playback engine (replacing and removing the obsolete `IOS`/`ANDROID_VR` direct paths after YouTube began cutting off unattested mobile direct URLs at ~60s with HTTP 403 `epbp`):
  - **BotGuard PO Token Minter & `player_es6` `n`-Sig Decipher (`botguard.rs`):** Fetches watch-page `ytcfg` + `window.ytAtN(...)` attestation data, caches `player_es6` `base.js` on disk (`%APPDATA%\OpenTube\player-cache`), and runs BotGuard VM → `GenerateIT` → content-bound `WebPoMinter` + `n`-parameter deciphering inside an isolated, off-main-thread hidden `.incognito(true)` WebView on `https://www.youtube.com/robots.txt` via cancelled `on_navigation` callbacks.
  - **Full SABR UMP Streaming Engine (`ot-sabr`, hardened for 4K60 in v0.7.2–v0.7.3):** Builds verified `VideoPlaybackAbrRequest` protobuf requests (`ClientAbrState` with bytes/sec bandwidth estimate & `VIDEO_ONLY`/`AUDIO_ONLY` bitfield, selected audio+video format IDs, `BufferedRange` + `TimeRange`, companion-track full-buffer discard sentinel, `ustreamerConfig`, `poToken`, `playback_cookie`, and `SabrContextSendingPolicy`-managed `sabr_contexts`/`unsent_sabr_contexts`), streams UMP responses incrementally (`IncrementalUmpParser` over `resp.chunk()`), protects active byte ranges from eviction inside a lock-free 192 MiB per-track cache, honors cross-request `NextRequestPolicy` backoff deadlines (surfacing a live **`Remaining SABR backoff time: Xs`** pill on the player), and serves Shaka Player's `<SegmentBase>` HTTP byte-range requests through OpenTube's authenticated `127.0.0.1` proxy with CORS headers on all responses and codec-family-grouped DASH `<AdaptationSet>`s.

### 9. Lossless Video/Audio Downloads & Interactive Clip Scrubber *(Implemented — v0.4.x–v0.5.0)*
- Added `ot-download` and disk-backed SABR track/clip spooling (`ot-sabr::downloader`) using external FFmpeg (`ffmpeg -c copy` into `.mp4`/`.mkv`, never re-encoding video, plus `.mp3` audio-only) with one-click managed FFmpeg installation under `<data_dir>/tools/`.
- Added an interactive **Clip Scrubber** bar on the Watch page with draggable In/Out handles, `I`/`O` Mark In/Out keyboard shortcuts, live clip preview, and frame-accurate clip timestamp alignment (`v0.4.1`), plus an opt-in **Exact cut points** re-encoding override (`H.264 CRF 18 + AAC 192 kbps`, `--exact-cut` in `ot-cli`) while keeping keyframe-snapped `-c copy` as the lossless default (`v0.10.2`).
- Added headless `ot-cli download` and `ot-cli clip` subcommands with CDP BotGuard and `ffprobe` verification (`v0.5.0`).

### 10. FreeTube-Style Player Overlay Settings Menu & Quality Persistence *(Implemented — v0.6.1–v0.8.2)*
- Removed dark bottom shading over the video player controls (`v0.6.1`).
- Added a FreeTube-style translucent frosted-glass settings menu overlayed directly on the video player (`v0.7.0`), triggered by a gear icon with red `HD`/`4K`/`8K` quality badge in the bottom-right control bar (`Captions (c)`, `Playback speed`, `Resolution`, `Rotation (r)`, and `Loop`), working seamlessly in normal, theater, and fullscreen modes and staying synced with toolbar dropdowns and keyboard shortcuts.
- Preserved manually selected resolution, speed, captions, audio language, volume/mute, loop, audio-only, theater, and rotation overrides across Watch **Reload** (`v0.7.1`, `v0.8.2`, `v0.9.0`) while resetting cleanly on new videos.

### 11. Multi-Language Audio, Audio-Only DASH & `exp=xpe` Captions *(Implemented — v0.8.0–v0.8.2)*
- Exposed selectable multi-language audio tracks in the Watch toolbar & DASH MPD (`Role=main` vs `dub`), preferring Original audio by default over auto-dubbed tracks.
- Routed **Audio-Only** mode through dedicated audio-only Shaka DASH MPDs with a clean thumbnail backdrop card.
- Fixed PO-token `exp=xpe` caption requests with automatic mobile InnerTube fallback and normalized `json3`/XML/WebVTT subtitle conversion.
- Tidied the Watch toolbar into two balanced rows and opened the main window directly at saved bounds without startup jump (`v0.8.1`).

### 12. Linux WebKitGTK & HiDPI Hardening *(Implemented — v0.8.3–v0.8.5)*
- Replaced blocked `window.confirm`/`window.prompt` calls with native in-app confirmation/input modals (`v0.8.3`).
- Styled native `<select>` dropdowns for readability under Linux WebKitGTK (`v0.8.4`).
- Persisted window bounds in logical units on Linux HiDPI displays (`v0.8.5`).

### 13. Live 90° Video Rotation & Compile-Time About Build Timestamp *(Implemented — v0.9.0)*
- Added 90° Left / Right video rotation during playback (`R` / `Shift+R`, player overlay & toolbar buttons, and Settings gear `Rotation (r)` submenu for `0°`, `90° Right`, `180°`, `90° Left (270°)`), with exact contain-fit scaling across Normal, Theater, Fullscreen, and portrait displays via `ResizeObserver` and upright rotated canvas screenshots.
- Injected an automatic compile-time UTC build date & time (`apps/desktop/ui-wasm/build.rs` → `OPENTUBE_BUILD_TIMESTAMP`) displayed beside the version in **Settings → About**.

### 14. Local RAM/Disk DVR Look-Ahead Buffer, 4K60 Stall Recovery & Live Download Telemetry *(Implemented — v0.8.6–v0.8.8, v0.10.0–v0.10.1)*
- **Exact `sidx`/`Cues` Seek Indexing & Non-Blocking SABR Draining (`v0.8.6`–`v0.8.8`):** Parsed MP4 `sidx` and WebM `Cues` tables (`segment_index.rs`) for single-RTT seeks, split video and audio into independent active-stream slots, added dual-track companion audio co-fetching, and added atomic waiter-guarded coalescing so concurrent prefetch/audio requests never mutually abort.
- **Proactive Local DVR Buffer (`v0.10.0`):** Added a disk-backed container (`dvr_store.rs`) and proactive background look-ahead worker (`dvr_prefetch_loop`) configurable under **Settings → Player → DVR Look-Ahead Buffer**:
  - **RAM mode (default):** Zero disk writes, microsecond zero-copy reads, dynamic **Auto** sizing up to **50% of available free RAM (up to 64 GB)** via Win32 `GlobalMemoryStatusEx` / Linux `/proc/meminfo`, plus manual **2 GB–64 GB** presets and live detected RAM readout.
  - **Disk mode:** Keeps 96 MiB hot RAM per track and spills segments into an ephemeral `.dvr` temp file (up to configured limit, automatically deleted on session drop and proxy startup).
  - **Configurable Look-Ahead Window:** `Off`, `1m`, `3m` (default), `5m`, `10m`, `30m`, or `Full Video`.
  - Tuned Shaka Player's browser MSE window (`bufferingGoal: 10`, `bufferBehind: 5`, `rebufferingGoal: 0.5`, `segmentPrefetchLimit: 1`) to stay safely inside Chromium's ~150 MiB `SourceBuffer` quota on 100+ Mbps 4K60 streams while Rust's DVR owns the deep buffer.
- **Audio Gap Filling, Connection Recovery & Real-Time Telemetry (`v0.10.1`):**
  - Extended `dvr_prefetch_loop` to fill any missing companion audio segments across the DVR window so seeking inside buffered video never stalls on an audio miss.
  - Added activity-based stall timeouts and rolling throughput-collapse detection that drops poisoned/throttled HTTP/2 connections (`< 550 KB/s` on a proven `>= 4 MB/s` link) and reconnects cleanly on a fresh TCP/TLS socket.
  - Added a live **DVR & Download Telemetry Pill** in the Watch toolbar (showing mode, live `MB/s`, active segment progress, `+ahead` time / `%`, total cached RAM/Disk, and `Reconnecting…` / `Backoff` status with a seek-bar legend tooltip) plus a crisp sky-blue DVR buffer layer on the seek bar.

### Upcoming Premiere Detection, Badges & Hide Toggle *(Implemented)*
- Detect unviewable scheduled premieres across InnerTube `lockupViewModel`, `videoRenderer`, watch `LIVE_STREAM_OFFLINE` payloads, and low-view RSS subscription entries (enriched automatically via InnerTube).
- Visually distinguish upcoming premieres from playable videos with an amber card border, dimmed thumbnail, top-left **`Premiere`** badge, bottom-right **`UPCOMING`** pill, and scheduled start time (e.g., `Premieres 12/24/26, 8:00 AM`).
- Provide a one-click **`Hide Premieres`** toggle in Subscriptions (synced with **Settings → Distraction Free → Hide Upcoming Premieres (Not Yet Viewable)**, filtering Subscriptions, Channels, and Search, and applying per-channel video limits *after* hiding premieres).
- Display a clean **Upcoming Premiere • Not Yet Viewable** slate on the Watch page instead of mounting a broken player or marking it watched.

### Age-Restricted Video Slate & Persistent Card Badges *(Implemented — v0.10.3)*
- Detect YouTube age-restriction responses (`LOGIN_REQUIRED` / `"Sign in to confirm your age"`) when opening a video while signed out and display a clear **`18+ Age-Restricted • Sign In Required`** watch-page slate with direct **Sign In (Settings → Account)** and **Open on YouTube** actions instead of a blank player or marking the video as watched.
- Persist discovered age-restricted video IDs in SQLite (`age_restricted_videos`, schema v3) so affected video cards across Subscriptions, Channels, Search, and Playlists display an **`18+ Age-Restricted`** badge and `"Sign in required"` hint with zero extra startup/feed network requests.

### Watched Video Indicator *(Implemented)*
- Visually mark videos that have already been watched (recorded in local SQLite watch history) across Subscriptions, Channel pages, Search results, and Playlists:
  - Dim the video thumbnail and title text (brightening slightly on hover).
  - Show a top-left **`Watched`** badge over the thumbnail.
  - Render the red watch-progress bar along the bottom edge of the thumbnail.

### Live Storyboard Timeline Previews & Custom Player Overlay *(Implemented)*
- Extract YouTube's `playerStoryboardSpecRenderer` sprite-sheet metadata (`StoryboardSpec`) in `ot-domain` / `ot-innertube` (preferring HD `320×180` / `160×90` frames while preserving exact aspect ratios for horizontal and vertical videos).
- Render a custom YouTube-style auto-hiding overlay control bar on `#player-stage` that works identically in **Normal, Theater, and Fullscreen** modes:
  - Hovering or drag-scrubbing along the interactive timeline displays a live storyboard frame preview clamped inside the player bounds, paired with the hovered timestamp and any parsed description chapter title.
  - Integrates buffered progress and colored SponsorBlock segments directly into the seek bar.
  - Supports fullscreen `↑`/`↓` volume control in **2%** increments with an in-stage HUD pill (`🔊 74%`, `🔇 0%`, `Resumed at 2:22`) visible inside fullscreen.
  - Saves exact watch progress immediately on pause, seek, end, navigation away, and window close (`beforeunload`), and automatically resumes playback directly at the saved timestamp via Shaka Player's `load(manifestUrl, startTime)` across History, Subscriptions, Channels, Search, Playlists, and pasted URLs.

---

## Saved for Later (Deferred)

### 5. Deep Links (`opentube://`) & Automatic Update Check *(Saved for Later)*
- Register custom `opentube://` protocol handler and add an optional GitHub Releases update check.

### 6. Linux Live Build, WebKitGTK & Packaging Verification *(Saved for Later)*
- Live verification of `scripts/build-linux-release.sh` (`.deb` / `AppImage`), WebKitGTK rendering, Linux Secret Service (`libsecret`), and `ytfallback` child WebView on a real Linux desktop.

### 7. Windows Installer Packaging (MSI / NSIS) *(Saved for Later)*
- Produce signed/installable Windows `.msi` and/or NSIS `.exe` installers via `cargo tauri build` in addition to the portable `dist/OpenTube-windows-x64/` zip/folder release.

---

## Backlog (Unscheduled)

### 3. Local Playlist Reordering & Watch-in-Playlist Queue *(Backlog)*
- Reorder items within local playlists and add Next/Previous queue playback controls on the Watch page when playing from a playlist.

### 15. Proactive Background Age-Restriction Probing for Video Cards *(Possible Enhancement)*
- Because YouTube's RSS, Channel browse, Search, and oEmbed endpoints omit age-restriction flags, `v0.10.3` remembers age-restricted videos once encountered (`age_restricted_videos` SQLite cache) to avoid adding latency to initial card rendering.
- As a possible future opt-in enhancement, add a lightweight, rate-limited background `/youtubei/v1/player` probe (cached permanently in SQLite per `video_id`, only when signed out and strictly after initial cards finish rendering) to surface `18+ Age-Restricted` badges before a video is opened.
