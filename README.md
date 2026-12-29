# OpenTube

A slim, private desktop YouTube client built in Rust for **Windows and Linux**, supporting signed-out adaptive DASH playback (up to 4K60), lossless video/audio & clip downloads, optional YouTube account sign-in, SponsorBlock, and a built-in YouTube player fallback.

## Features Implemented (Through v0.10.1)

- **Rust WASM Desktop Frontend (`apps/desktop/ui-wasm`):** Pure-Rust `wasm32-unknown-unknown` UI compiled via `wasm-bindgen`, sharing `ot-domain` and `ot-ipc` types directly with a minimal Shaka/Canvas/PiP/Rotation JS bridge (`player-bridge.js`). Includes Back/Forward history, right-click video context menus (with **Mark as Watched / Unwatched**), dimmed **Watched** video cards with top-left `Watched` badge & bottom progress strip, in-app confirmation/input modals (no blocked `window.confirm`/`prompt` dialogs), Keyboard Shortcuts modal (`?`), **Granular Search Filters** (Sort By, Upload Date + custom date range, Type, Duration + exact min/max duration, min/max view bounds, result count, and feature chips such as 4K / HD / Live / Subtitles / Creative Commons), Search History dropdown, direct video/playlist URL paste, Grid/List view toggle, UI scale (`50%–300%`), base themes + Main/Secondary accent palettes (including themed WebKitGTK dropdowns on Linux), jump-free window size/position/maximized persistence (including logical-unit HiDPI handling on Linux) & sidebar layout persistence across restarts, custom multi-resolution OpenTube icon, automatic compile-time build timestamp in **Settings → About**, and all Settings panels.
- **Subscriptions & Channels:** Unified subscription list with a circular-avatar **Channels tile grid** (with automatic & manual **avatar backfill** for CSV/OPML imports), inline tag editing & tag filter pills, concurrent **long-form `UULF` RSS refresh** (excludes YouTube Shorts) with automatic InnerTube **Upcoming Premiere** detection, distinct **Premiere / UPCOMING** visual badges + Watch page countdown slate, a one-click **Hide Premieres** toggle (synced with Distraction Free settings across Subscriptions, Channels, and Search), strict newest-first sorting, relative upload timestamps with exact-date tooltips, per-channel recent video limit (`1–15`), Load More pagination, and full channel pages with **Home**, **Videos** (**Newest**, **Most Popular**, **Oldest** + Load More), and **About** tabs.
- **Signed-Out & Signed-In Playback (`WEB` SABR + BotGuard + Local DVR Look-Ahead Buffer):** Full-length, ad-free adaptive video+audio playback up to 4K60 powered directly by YouTube's `WEB` **SABR UMP** streaming protocol (`ot-sabr`) with watch-page `ytAtN` **BotGuard** content-bound PO-token minting and cached `player_es6` `n`-sig deciphering inside an isolated off-main-thread hidden WebView (`botguard.rs`). Engineered for smooth 100+ Mbps 4K60 streaming and instant scrubbing:
  - **Local RAM / Disk DVR Look-Ahead Buffer (`dvr_store.rs` & `sabr_stream.rs`):** Proactively pre-fetches upcoming video and companion audio segments ahead of playback (`Off` / `1m–30m` / `Full Video`) and retains watched portions locally. Defaults to **RAM mode** (zero disk writes, microsecond zero-copy reads) with **Auto** sizing up to **50% of available free RAM (up to 64 GB)** (plus manual **2 GB–64 GB** limits and live system RAM readout in **Settings → Player**), or optional **Disk mode** (96 MiB hot RAM + ephemeral `.dvr` temp container auto-cleaned on session drop/startup).
  - **4K60 Stall & Seek Hardening:** Exact MP4 `sidx` / WebM `Cues` byte-to-timestamp indexing (`segment_index.rs`), non-blocking background UMP draining with early-return streaming, independent Video/Audio stream slots, dual-track companion audio co-fetching & audio DVR gap filling, activity-based stall detection, automatic poisoned/throttled HTTP/2 socket recovery onto fresh TCP/TLS connections, cross-request `NextRequestPolicy` backoff pacing (`Remaining SABR backoff time: Xs` pill), and Chromium MSE quota-safe buffering (`10s` ahead / `5s` behind in Shaka while Rust's local DVR holds the deep buffer).
  - **Watch Player & Controls:** Synthesized W3C DASH MPD (codec-family grouped: `avc1`, `av01`, `vp09`, `mp4a`, `opus`) proxied through an authenticated `127.0.0.1` loopback server into vendored Apache-2.0 Shaka Player with a 2-row balanced toolbar, **live DVR & real-time download telemetry pill** (`DVR RAM • MB/s • in-flight MB • +ahead • cached total • state` + hover legend), sky-blue DVR buffer layer on the seek bar, **90° Left / Right video rotation** (`R` / `Shift+R`, overlay + toolbar buttons, Settings gear `Rotation (r)` submenu, exact contain-fit scaling across normal/theater/fullscreen/portrait screens, and upright rotated screenshots), **multi-language audio track selector** (defaulting to Original audio over auto-dubbed tracks), **PO-token + InnerTube caption fallback** (`exp=xpe`), **Audio-Only Shaka DASH mode**, a **FreeTube-style translucent player settings menu** (gear button with red `HD`/`4K`/`8K` badge), **all Watch overrides preserved across Reload**, **live storyboard timeline thumbnail previews** (with chapter labels and SponsorBlock markers), on-player **HUD feedback**, automatic **watch-progress save & resume**, **Theater mode**, PiP, fullscreen (`↑`/`↓` 2% volume and `←`/`→` seek), **canvas screenshots**, clickable description timestamps, and keyboard shortcuts.
- **Lossless Video/Audio Downloads & Interactive Clip Scrubber (`ot-download` & `ot-cli`):** Download full videos up to 4K via lossless FFmpeg stream copy (`ffmpeg -c copy` into `.mp4` for H.264/AV1 + AAC or `.mkv` for VP9/AV1 + Opus — never re-encoding video) or audio-only `.mp3`, plus an interactive **Clip Scrubber** (`I`/`O` Mark In/Out keys, draggable range handles, and live clip preview) with frame-accurate seeking. FFmpeg stays external (system `PATH`, beside executable, or one-click managed install under `<data_dir>/tools/`) to keep binaries slim and `MIT OR Apache-2.0` compliant. Also available headlessly via `ot-cli download` and `ot-cli clip`.
- **Optional YouTube Account & Fallback Player:** Real-browser sign-in (isolated profile, zero automation flags), private headless `--remote-debugging-pipe` cookie capture (no TCP ports), Netscape `cookies.txt` import, Windows DPAPI / Linux Secret Service encryption, `SAPISIDHASH` request signing, remote watch-history clear, and an isolated Tauri child WebView YouTube Player Fallback with native `Webview::set_cookie` signed-in cookie injection.
- **SponsorBlock & Distraction Free:** Privacy-preserving 4-hex-char SHA-256 hash-prefix segment skipping & custom-colored seekbar markers with per-category actions (`Auto Skip` / `Show in Seek Bar` / `Do Nothing`), excluded channels, hidden channels, and forbidden title filters.
- **Data Migration & Portability:** Unified file picker importing standalone FreeTube `.db` files, YouTube/FreeTube `.csv`, YouTube Takeout `.json`, OpenTube JSON backups, `.opml`, or a full FreeTube data folder; exports full `.json` backups, `.csv`, and `.opml`. Local data lives in SQLite WAL (`%APPDATA%\OpenTube\opentube.sqlite` on Windows, `~/.config/OpenTube/opentube.sqlite` on Linux).

## Workspace Architecture

OpenTube uses a **Tauri v2** desktop shell backed by a UI-agnostic **Cargo workspace**:

- `crates/ot-domain` — Pure domain types (settings, subscriptions, playlists, history, media, account status).
- `crates/ot-ipc` — Typed command/event DTOs shared between the desktop host and UI.
- `crates/ot-storage` — Embedded SQLite store (WAL mode, schema v2) + FreeTube `.db`, CSV, JSON, and OPML import/export.
- `crates/ot-account` — Browser discovery, headless `--remote-debugging-pipe` (Win32 CRT fd 3/4 + Unix `dup2`), `cookies.txt`, Windows DPAPI / Linux Secret Service encryption, `SAPISIDHASH`.
- `crates/ot-sponsorblock` — Privacy-preserving SHA-256 prefix SponsorBlock client.
- `crates/ot-player-js` — Pure-Rust Boa JS sandbox with execution limits + on-disk player JS cache.
- `crates/ot-innertube` — Focused InnerTube HTTP client (Search with Sort/Date/Type/Duration protobuf filters, Suggestions, Channels with **Home / Videos / About** tabs, `lockupViewModel` + upcoming premiere detection, signed-in `externalId`, **Newest / Most Popular / Oldest** sort chips, and avatar lookup, Playlists, `WEB` watch-page `ytcfg`/`ytAtN` bootstrap + `player_es6` `n`-sig hook + `/youtubei/v1/player`, Watch History clear) + `UULF` long-form Atom RSS parser.
- `crates/ot-sabr` — Incremental UMP binary framing, pure-Rust `prost` SABR protobufs (`TimeRange`, `BufferedRange`, `SabrContextSendingPolicy`), exact MP4 `sidx` / WebM `Cues` byte-to-timestamp index parser (`segment_index.rs`), ephemeral disk-backed DVR container (`dvr_store.rs`), full SABR UMP stream client (`sabr_stream.rs` with RAM/Disk proactive DVR look-ahead worker, companion audio co-fetching & gap filling, independent video/audio stream slots, live download telemetry, throttled-connection auto-recovery, cross-request `NextRequestPolicy` backoff callbacks, and `SabrRedirect`), disk-backed SABR track & clip downloader (`downloader.rs`), codec-family & multi-language-audio DASH MPD synthesis (including audio-only MPD), and authenticated localhost media/caption/DVR-status proxy (`127.0.0.1:0`).
- `crates/ot-download` — External FFmpeg detection & managed installer (`<data_dir>/tools/`), lossless container pairing (`.mp4`/`.mkv`/`.mp3`), safe filename resolution, and full/clip muxing (`ffmpeg -c copy`).
- `crates/ot-cli` — Headless verification and management CLI for storage migration, account sign-in/CDP testing, live YouTube/SponsorBlock smoke checks, and headless SABR `download` / `clip` commands with CDP BotGuard and `ffprobe` verification.
- `apps/desktop/src-tauri` — Tauri v2 desktop host (`OpenTube.exe`, ~19 MB release binary), system tray, wake lock, jump-free window layout persistence (with logical-unit Linux HiDPI support), system RAM query (`GlobalMemoryStatusEx` / `/proc/meminfo`), GPU flag handling, isolated off-main-thread BotGuard PO-token minter (`botguard.rs`), download manager, isolated YouTube Player Fallback child WebView (with native cookie injection), screenshot writer, custom multi-resolution icon, and full IPC command surface.
- `apps/desktop/ui-wasm` — Clean-room Rust WASM frontend (`ot-ui-wasm`) compiled to `wasm32-unknown-unknown` via `wasm-bindgen`, with compile-time build timestamp injection (`build.rs` → `OPENTUBE_BUILD_TIMESTAMP`) displayed in **Settings → About**.
- `apps/desktop/frontend` — HTML/CSS shell, custom app icon, minimal `player-bridge.js`, generated WASM output (`wasm/`), and vendored Apache-2.0 `shaka-player@5.3.8`.
- `scripts/` — Cross-platform build & packaging scripts (`build-wasm-ui.ps1`/`.sh`, `build-windows-portable.ps1`, `build-linux-release.sh`).

## Documentation

- [Architecture & Scope Specification](docs/architecture.md)
- [Feature Roadmap](docs/roadmap.md)
- [YouTube Account Login & Player Fallback](docs/youtube-account-login.md)
- [Security Audit, Packaging & Parity Sign-Off](docs/security-and-packaging.md)

## Running, Testing & Packaging

```powershell
# Build a self-contained Windows portable release (dist/OpenTube-windows-x64/)
powershell -ExecutionPolicy Bypass -File .\scripts\build-windows-portable.ps1

# Or build just the Rust WASM UI bundle for dev runs
powershell -ExecutionPolicy Bypass -File .\scripts\build-wasm-ui.ps1

# Run workspace tests & clippy (native + WASM)
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown --manifest-path apps\desktop\ui-wasm\Cargo.toml -- -D warnings

# Run the desktop app in dev mode
cargo run -p opentube-desktop

# Headless CLI examples
cargo run -p ot-cli -- account detect-browser
cargo run -p ot-cli -- account test-cdp-pipe
cargo run -p ot-cli -- storage import-file "path\to\subscriptions.db"
cargo run -p ot-cli -- channel UC_x5XG1OV2P6uZZ5FSM9Ttw --sort popular
cargo run -p ot-cli -- channel UC_x5XG1OV2P6uZZ5FSM9Ttw --tab home
cargo run -p ot-cli -- channel UC_x5XG1OV2P6uZZ5FSM9Ttw --tab about
cargo run -p ot-cli -- search "rust programming" --sort views --date month --type video --duration long
cargo run -p ot-cli -- watch 5C_HPTJg5ek
cargo run -p ot-cli -- download 5C_HPTJg5ek --quality 1080p
cargo run -p ot-cli -- clip 5C_HPTJg5ek --start 0:30 --end 1:00
```

On Linux:

```bash
bash ./scripts/build-linux-release.sh
```

## License

Dual-licensed under either of:

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option. Vendored `shaka-player.compiled.js` is licensed under Apache-2.0 (`apps/desktop/frontend/vendor/SHAKA-LICENSE`).
