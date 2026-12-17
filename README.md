# OpenTube

A slim, private desktop YouTube client built in Rust for **Windows and Linux**, supporting signed-out adaptive DASH playback (up to 4K), optional YouTube account sign-in, SponsorBlock, and a built-in YouTube player fallback.

## Features Implemented (All Phases 1–6 Complete)

- **Rust WASM Desktop Frontend (`apps/desktop/ui-wasm`):** Pure-Rust `wasm32-unknown-unknown` UI compiled via `wasm-bindgen`, sharing `ot-domain` and `ot-ipc` types directly with a minimal Shaka/Canvas/PiP JS bridge (`player-bridge.js`). Includes Back/Forward history, right-click video context menus (with **Mark as Watched / Unwatched**), dimmed **Watched** video cards with top-left `Watched` badge & bottom progress strip, Keyboard Shortcuts modal (`?`), YouTube **Search Filters** (Sort By / Upload Date / Type / Duration), Search History dropdown, direct video/playlist URL paste, Grid/List view toggle, UI scale (`50%–200%`), base themes + Main/Secondary accent palettes, window size/position/maximized & sidebar layout persistence across restarts, custom multi-resolution OpenTube icon, and all 10 Settings panels.
- **Subscriptions & Channels:** Unified subscription list with a circular-avatar **Channels tile grid** (with automatic & manual **avatar backfill** for CSV/OPML imports), inline tag editing & tag filter pills, concurrent **long-form `UULF` RSS refresh** (excludes YouTube Shorts) with automatic InnerTube **Upcoming Premiere** detection, distinct **Premiere / UPCOMING** visual badges + Watch page countdown slate, a one-click **Hide Premieres** toggle (synced with Distraction Free settings across Subscriptions, Channels, and Search), strict newest-first sorting, relative upload timestamps with exact-date tooltips, per-channel recent video limit (`1–15`), Load More pagination, and full channel pages with **Home**, **Videos** (**Newest**, **Most Popular**, **Oldest** + Load More), and **About** tabs.
- **Signed-Out & Signed-In Playback (`WEB` SABR + BotGuard):** Full-length, ad-free adaptive video+audio playback up to 4K powered directly by YouTube's `WEB` **SABR UMP** streaming protocol (`ot-sabr`) with watch-page `ytAtN` **BotGuard** content-bound PO-token minting and cached `player_es6` `n`-sig deciphering inside an isolated off-main-thread hidden WebView (`botguard.rs`). Synthesized W3C DASH MPD (codec-family grouped: `avc1`, `av01`, `vp09`, `mp4a`, `opus`) is proxied through an authenticated `127.0.0.1` loopback server into vendored Apache-2.0 Shaka Player with custom YouTube-style overlay controls, **live storyboard timeline thumbnail previews** (with chapter labels and integrated SponsorBlock markers across normal, theater, and fullscreen modes), on-player **HUD feedback** (volume/mute/resume), automatic **watch-progress save & resume** across all views, `0.25x–2x` speed, resolution selector, **Audio-Only mode**, caption track selector, **Theater mode**, PiP, fullscreen (with `↑`/`↓` 2% volume and `←`/`→` seek shortcuts), **canvas screenshots**, clickable description timestamps, and keyboard shortcuts. Obsolete `IOS`/`ANDROID_VR` direct paths (which YouTube cuts off with HTTP 403 after ~60s) have been removed.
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
- `crates/ot-sabr` — UMP binary framing, pure-Rust `prost` SABR protobufs, full SABR UMP stream client (`sabr_stream.rs` with `SabrContextUpdate`, `NextRequestPolicy` backoff/`playback_cookie`, `SabrRedirect`, and byte-to-time seek refinement), codec-family-grouped DASH MPD synthesis, and authenticated localhost media/caption proxy (`127.0.0.1:0`).
- `crates/ot-cli` — Headless verification and management CLI for storage migration, account sign-in/CDP testing, and live YouTube/SponsorBlock smoke checks.
- `apps/desktop/src-tauri` — Tauri v2 desktop host (`OpenTube.exe`, ~17.5 MB release binary), system tray, wake lock, window layout persistence, GPU flag handling, isolated off-main-thread BotGuard PO-token minter (`botguard.rs`), isolated YouTube Player Fallback child WebView (with native cookie injection), screenshot writer, custom multi-resolution icon, and full IPC command surface.
- `apps/desktop/ui-wasm` — Clean-room Rust WASM frontend (`ot-ui-wasm`) compiled to `wasm32-unknown-unknown` via `wasm-bindgen`.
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
