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
- Added an interactive **Clip Scrubber** bar on the Watch page with draggable In/Out handles, `I`/`O` Mark In/Out keyboard shortcuts, live clip preview, and frame-accurate clip timestamp alignment (`v0.4.1`).
- Added headless `ot-cli download` and `ot-cli clip` subcommands with CDP BotGuard and `ffprobe` verification (`v0.5.0`).

### 10. FreeTube-Style Player Overlay Settings Menu & Quality Persistence *(Implemented — v0.6.1–v0.7.1)*
- Removed dark bottom shading over the video player controls (`v0.6.1`).
- Added a FreeTube-style translucent frosted-glass settings menu overlayed directly on the video player (`v0.7.0`), triggered by a gear icon with red `HD`/`4K`/`8K` quality badge in the bottom-right control bar (`Captions (c)`, `Playback speed`, `Resolution`, and `Loop`), working seamlessly in normal, theater, and fullscreen modes and staying synced with toolbar dropdowns and keyboard shortcuts.
- Preserved manually selected resolution across Watch **Reload** (`v0.7.1`) instead of reverting to the Settings default quality.

### Upcoming Premiere Detection, Badges & Hide Toggle *(Implemented)*
- Detect unviewable scheduled premieres across InnerTube `lockupViewModel`, `videoRenderer`, watch `LIVE_STREAM_OFFLINE` payloads, and low-view RSS subscription entries (enriched automatically via InnerTube).
- Visually distinguish upcoming premieres from playable videos with an amber card border, dimmed thumbnail, top-left **`Premiere`** badge, bottom-right **`UPCOMING`** pill, and scheduled start time (e.g., `Premieres 12/24/26, 8:00 AM`).
- Provide a one-click **`Hide Premieres`** toggle in Subscriptions (synced with **Settings → Distraction Free → Hide Upcoming Premieres (Not Yet Viewable)**, filtering Subscriptions, Channels, and Search, and applying per-channel video limits *after* hiding premieres).
- Display a clean **Upcoming Premiere • Not Yet Viewable** slate on the Watch page instead of mounting a broken player or marking it watched.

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
