# OpenTube Architecture & Scope Specification

## Product Scope

OpenTube is a clean-room Rust desktop YouTube client targeting **Windows and Linux** (English-only). All user library data (subscriptions, playlists, watch history, settings) stays strictly local in SQLite (`WAL` mode). Optional YouTube account sign-in authenticates outgoing YouTube requests and playback without syncing local data to Google.

### Included Features
- **Subscriptions:** Unified subscription list with optional channel tags/groups, concurrent long-form `UULF` RSS refresh (excluding YouTube Shorts) with automatic InnerTube upcoming-premiere enrichment, distinct **Premiere / UPCOMING** card badges & one-click **Hide Premieres** toggle, strict newest-first sorting, local SQLite feed cache (schema v2), per-channel recent video limit (`1–15`, applied after hiding filtered premieres/live streams), auto-fetch toggle, and unsubscribe confirmation.
- **Discovery & Viewing:** Search with Sort By / Upload Date / Type / Duration filters + live search suggestions + local search history + direct YouTube URL paste, Subscribed Channels circular-avatar tile grid with search, tag filters, and automatic avatar backfill for CSV/OPML imports, Channels (with **Home**, **Videos** supporting **Newest / Most Popular / Oldest** sorting & pagination, and **About** tabs), Local & YouTube Playlists, Watch History with resume progress, visual **Watched** card dimming + `Watched` badge + progress bar across feeds, and a native **Upcoming Premiere** countdown slate when opening unviewable premiere URLs.
- **Video Playback:**
  - Full-length, ad-free signed-out and signed-in adaptive video+audio playback up to 4K via YouTube's `WEB` **SABR UMP** streaming protocol (`ot-sabr`), driven by watch-page `ytAtN` BotGuard content-bound PO-token minting and cached `player_es6` `n`-sig deciphering inside an isolated off-main-thread hidden `.incognito(true)` WebView (`botguard.rs`). Obsolete `IOS` and `ANDROID_VR` direct paths (cut off with HTTP 403 after ~60s by YouTube `epbp`) have been removed.
  - Codec-family-grouped W3C DASH MPD synthesis (`ot-sabr`: distinct `<AdaptationSet>` per `(mimeType, codec_family)` such as `avc1`, `av01`, `vp09`, `mp4a`, `opus`) with `<SegmentBase>` byte ranges served through an authenticated localhost-only HTTP proxy (`127.0.0.1:0`, random per-launch token) into vendored Apache-2.0 Shaka Player, paired with a custom YouTube-style overlay control bar featuring **live storyboard thumbnail hover/scrub previews** (`StoryboardSpec` parsed from YouTube's `playerStoryboardSpecRenderer`), description chapter labels, integrated SponsorBlock seekbar markers, on-player fullscreen HUD feedback, immediate watch-progress saving (pause/seek/navigation/unload) with direct Shaka `startTime` resume, `0.25x–2x` speed, resolution selector, captions, PiP, fullscreen (`↑`/`↓` 2% volume, `←`/`→` seek), clickable description timestamps, and keyboard shortcuts.
- **SponsorBlock:** Privacy-preserving 4-hex-char SHA-256 hash-prefix segment skipping and seekbar markers.
- **Distraction-Free Controls:** Toggle views, subscriber counts, likes/dislikes, description, live streams, upcoming premieres, hidden channels, and forbidden title filters.
- **Themes:** Base themes (system, dark, light, black, nordic, dracula), accent colors, UI scale (`50%–300%`), collapsible sidebar.
- **General Settings:** Kept in full (minus Invidious-specific fields): thumbnail preference, video view type, landing page, search suggestions, minimize to tray, disable hardware acceleration, external link handling, open deep links in new window, check for updates.
- **Data Portability:** Unified file picker supporting standalone FreeTube `.db` files (NeDB JSON-lines), YouTube/FreeTube `.csv`, YouTube Takeout `.json`, OpenTube JSON backups, `.opml`, and full FreeTube data folders; exports `.csv` and `.opml`.
- **Optional YouTube Account & Fallback Player:** See [youtube-account-login.md](youtube-account-login.md).

### Intentionally Excluded
- Invidious backend & proxy routing.
- Multi-profile database architecture (existing FreeTube profiles are merged into unified subscriptions with non-default profile names preserved as tags on import).
- Community Posts & Hashtags.
- DeArrow title/thumbnail overrides.
- Comments, live chat, chapters, related video recommendations, playlist queue, Trending/Popular, Shorts/Live feeds, external player launcher, proxy settings, parental controls, settings password, web/PWA builds, non-English locales.

## Clean-Room & Licensing Policy

OpenTube is dual-licensed under **MIT OR Apache-2.0**:
- All Rust crates, frontend code, CSS themes, and icons are authored fresh or sourced solely from permissive (MIT / Apache-2.0 / ISC / BSD) dependencies.
- `shaka-player.compiled.js` (Apache-2.0) is vendored locally in `apps/desktop/frontend/vendor/` with its `SHAKA-LICENSE` file—zero external script CDNs are contacted at runtime.
- `C:\Claude\FreeTube` is never copied from; only open data file formats (JSON-lines `.db`, CSV, JSON, OPML, Netscape `cookies.txt`) and observable protocol behaviors are implemented.
- Data directories: `%APPDATA%\OpenTube` (Windows) and `~/.config/OpenTube` (Linux). Deep-link protocol: `opentube://`.

## Crate Roadmap

| Phase | Crates / Apps | Responsibility |
| --- | --- | --- |
| Phase 1 (Done) | `ot-domain`, `ot-ipc`, `ot-storage` | Pure domain models, IPC DTOs, SQLite WAL store (schema v2), FreeTube `.db` / CSV / JSON / OPML import & export |
| Phase 2 (Done) | `ot-account`, `ot-cli` | Chromium discovery, Win32/Unix CDP pipe (`fd 3`/`fd 4`), `cookies.txt`, DPAPI/Secret Service, `SAPISIDHASH` |
| Phase 3 (Done) | `ot-innertube`, `ot-player-js`, `ot-sabr`, `ot-sponsorblock` | InnerTube API + `UULF` RSS, Boa JS sandbox, SABR/UMP + MIME-grouped DASH + loopback media proxy, SponsorBlock |
| Phase 4 (Done) | `apps/desktop/src-tauri`, `apps/desktop/frontend` | Tauri v2 desktop host (`OpenTube.exe`), adaptive Shaka DASH playback, tray, wake lock, Subscription settings, YouTube fallback WebView |
| Phase 5 (Done) | `apps/desktop/ui-wasm`, `apps/desktop/frontend`, `apps/desktop/src-tauri` | Full Rust WASM UI (`ot-ui-wasm`) across all views & all 10 Settings panels, Audio-Only/Theater/Screenshots/SponsorBlock colors, native `Webview::set_cookie` fallback cookie injection |
| Phase 6 (Done) | Packaging, Hardening & QA | Security audit, constant-time proxy auth, Linux `AccountError` fix, window/sidebar layout persistence, custom OpenTube icon, Windows portable (`dist/OpenTube-windows-x64/`) & Linux `.deb`/AppImage build scripts |
| Post-Phase 6 | [Feature Roadmap](roadmap.md) | Channel Home & About tabs, YouTube Search Filters, Channel Avatar Backfill, `WEB` SABR + BotGuard primary stream engine (removing obsolete `IOS`/`ANDROID_VR`), Upcoming Premiere detection/badges/hiding, Watched video dimming & badge, Live Storyboard timeline hover previews |
