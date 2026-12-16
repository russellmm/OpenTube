# OpenTube Architecture & Scope Specification

## Product Scope

OpenTube is a clean-room Rust desktop YouTube client targeting **Windows and Linux** (English-only). All user library data (subscriptions, playlists, watch history, settings) stays strictly local in SQLite. Optional YouTube account sign-in authenticates outgoing YouTube requests and playback without syncing local data to Google.

### Included Features
- **Subscriptions:** Unified subscription list with optional channel tags/groups, RSS + InnerTube video refresh, local video feed cache, grid/list views.
- **Discovery & Viewing:** Search + search suggestions + local search history, Channels (Home, Videos, Playlists, About), Local & YouTube Playlists, Watch History with resume progress.
- **Video Playback:** Full-width player (DASH/HLS/SABR via local Rust media proxy + Shaka Player), 0.25x–2x playback speed (0.25 step), quality/audio selection, subtitles, PiP, fullscreen, screenshots, keyboard shortcuts.
- **SponsorBlock:** Privacy-preserving SHA-256 hash-prefix segment skipping and seekbar markers.
- **Distraction-Free Controls:** Toggle views, subscriber counts, likes/dislikes, description, live streams, upcoming premieres, hidden channels, and forbidden title filters.
- **Themes:** Base themes (system/light/dark palettes), main/secondary accent colors, UI scale (50%–300%), sidebar expand/label toggles.
- **General Settings:** Kept in full (minus Invidious-specific fields): thumbnail preference, video view type, landing page, search suggestions, minimize to tray, disable hardware acceleration, external link handling, open deep links in new window, check for updates.
- **Data Portability:** One-shot FreeTube `.db` (NeDB JSON-lines) migration, OpenTube JSON backup/restore, and OPML subscription import/export.
- **Optional YouTube Account & Fallback Player:**
  - Real-browser sign-in (isolated browser profile, zero automation flags), graceful close, headless `--remote-debugging-pipe` cookie extraction (no open TCP ports), Netscape `cookies.txt` import fallback.
  - OS-native encrypted cookie storage (Windows DPAPI / Linux Secret Service); refuses plaintext fallback.
  - Optional isolated YouTube Player Fallback WebView on HTTP 403/429 or manual toggle.

### Intentionally Excluded
- Invidious backend & proxy routing.
- Multi-profile database architecture (existing FreeTube profiles are merged into unified subscriptions with profile names preserved as tags on import).
- Community Posts & Hashtags.
- DeArrow title/thumbnail overrides.
- Comments, live chat, chapters, related video recommendations, playlist queue, Trending/Popular, Shorts/Live feeds, external player launcher, proxy settings, parental controls, settings password, web/PWA builds, non-English locales.

## Clean-Room & Licensing Policy

OpenTube is dual-licensed under **MIT OR Apache-2.0**:
- All Rust crates, WASM UI code, CSS themes, and icons are authored fresh or sourced solely from permissive (MIT / Apache-2.0 / ISC / BSD) dependencies.
- `C:\Claude\FreeTube` is never copied from; only open data file formats (JSON-lines `.db`, OPML, Netscape `cookies.txt`) and observable protocol behaviors are implemented.
- Data directories: `%APPDATA%\OpenTube` (Windows) and `~/.config/OpenTube` (Linux). Deep-link protocol: `OpenTube://`.

## Crate Roadmap

| Phase | Crates / Apps | Responsibility |
| --- | --- | --- |
| Phase 1 (Done) | `ot-domain`, `ot-ipc`, `ot-storage` | Pure domain models, IPC DTOs, SQLite WAL store, FreeTube `.db` & OPML import/export |
| Phase 2 (Done) | `ot-account`, `ot-cli` | Chromium discovery, Win32/Unix CDP pipe (`fd 3`/`fd 4`), `cookies.txt`, DPAPI/Secret Service, `SAPISIDHASH` |
| Phase 3 (Done) | `ot-innertube`, `ot-player-js`, `ot-sabr`, `ot-sponsorblock` | InnerTube API + RSS, Boa JS sandbox, SABR/UMP + loopback media proxy, SponsorBlock |
| Phase 4 (Done) | `apps/desktop/src-tauri`, `apps/desktop/frontend` | Tauri v2 desktop host (`OpenTube.exe`), playback vertical slice, tray, wake lock, YouTube fallback WebView |
| Phase 5 | `apps/desktop/ui-wasm`, `apps/desktop/frontend` | Full Rust WASM UI across all views & settings |
| Phase 6 | Packaging & QA | Windows MSI/portable & Linux AppImage/deb, security audit, parity sign-off |
