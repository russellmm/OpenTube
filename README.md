# OpenTube

A slim, private desktop YouTube client built in Rust for **Windows and Linux**, supporting signed-out adaptive DASH playback (up to 4K), optional YouTube account sign-in, SponsorBlock, and a built-in YouTube player fallback.

## Features Implemented (Through Phase 4)

- **Subscriptions & Channels:** Unified subscription list with optional tags, concurrent **long-form `UULF` RSS refresh** (excludes YouTube Shorts), strict newest-first sorting, relative upload timestamps with exact-date tooltips, per-channel recent video limit (`1–15`), and channel video sorting (**Newest**, **Most Popular**, **Oldest**) with pagination.
- **Signed-Out & Signed-In Playback:** Direct adaptive video+audio playback up to 4K via YouTube's `IOS` InnerTube client + fresh `visitorData` (with `ANDROID_VR` / `WEB` support), synthesized W3C DASH MPD proxied through an authenticated `127.0.0.1` loopback server, played in vendored Apache-2.0 Shaka Player (`0.25x–2x` speed, resolution selector, captions, PiP, fullscreen, clickable description timestamps, keyboard shortcuts).
- **Optional YouTube Account & Fallback Player:** Real-browser sign-in (isolated profile, zero automation flags), private headless `--remote-debugging-pipe` cookie capture (no TCP ports), Netscape `cookies.txt` import, Windows DPAPI / Linux Secret Service encryption, `SAPISIDHASH` request signing, remote watch-history clear, and an isolated Tauri child WebView YouTube Player Fallback.
- **SponsorBlock & Distraction Free:** Privacy-preserving 4-hex-char SHA-256 hash-prefix segment skipping & seekbar markers, plus distraction-free toggles.
- **Data Migration & Portability:** Unified file picker importing standalone FreeTube `.db` files, YouTube/FreeTube `.csv`, YouTube Takeout `.json`, OpenTube JSON backups, `.opml`, or a full FreeTube data folder; exports `.csv` and `.opml`. Local data lives in SQLite WAL (`%APPDATA%\OpenTube\opentube.sqlite` on Windows, `~/.config/OpenTube/opentube.sqlite` on Linux).

## Workspace Architecture

OpenTube uses a **Tauri v2** desktop shell backed by a UI-agnostic **Cargo workspace**:

- `crates/ot-domain` — Pure domain types (settings, subscriptions, playlists, history, media, account status).
- `crates/ot-ipc` — Typed command/event DTOs shared between the desktop host and UI.
- `crates/ot-storage` — Embedded SQLite store (WAL mode, schema v2) + FreeTube `.db`, CSV, JSON, and OPML import/export.
- `crates/ot-account` — Browser discovery, headless `--remote-debugging-pipe` (Win32 CRT fd 3/4 + Unix `dup2`), `cookies.txt`, Windows DPAPI / Linux Secret Service encryption, `SAPISIDHASH`.
- `crates/ot-sponsorblock` — Privacy-preserving SHA-256 prefix SponsorBlock client.
- `crates/ot-player-js` — Pure-Rust Boa JS sandbox with execution limits + on-disk player JS cache.
- `crates/ot-innertube` — Focused InnerTube HTTP client (Search, Suggestions, Channels with `lockupViewModel` + signed-in `externalId` + **Newest / Most Popular / Oldest** sort chips, Playlists, Watch/Player via `IOS`/`ANDROID_VR`/`WEB`, Watch History clear) + `UULF` long-form Atom RSS parser.
- `crates/ot-sabr` — UMP binary framing, pure-Rust `prost` SABR protobufs, MIME-grouped DASH MPD synthesis, and authenticated localhost media/caption proxy (`127.0.0.1:0`).
- `crates/ot-cli` — Headless verification and management CLI for storage migration, account sign-in/CDP testing, and live YouTube/SponsorBlock smoke checks.
- `apps/desktop/src-tauri` — Tauri v2 desktop host (`OpenTube.exe`), system tray, wake lock, isolated YouTube Player Fallback child WebView, and full IPC command surface.
- `apps/desktop/frontend` — Interactive desktop UI + vendored Apache-2.0 `shaka-player@5.3.8`.
- *Planned Phases 5–6:*
  - `apps/desktop/ui-wasm` — Rust WASM frontend migration + full Settings/UI polish.
  - Windows MSI/portable & Linux AppImage/deb packaging, Linux WebKitGTK verification, and security audit.

## Documentation

- [Architecture & Scope Specification](docs/architecture.md)
- [YouTube Account Login & Player Fallback](docs/youtube-account-login.md)

## Running & Testing

```powershell
# Run workspace tests & clippy
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# Build & run the desktop app
cargo run -p opentube-desktop

# Headless CLI examples
cargo run -p ot-cli -- account detect-browser
cargo run -p ot-cli -- account test-cdp-pipe
cargo run -p ot-cli -- storage import-file "path\to\subscriptions.db"
cargo run -p ot-cli -- channel UC_x5XG1OV2P6uZZ5FSM9Ttw --sort popular
cargo run -p ot-cli -- watch 5C_HPTJg5ek
```

## License

Dual-licensed under either of:

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option. Vendored `shaka-player.compiled.js` is licensed under Apache-2.0 (`apps/desktop/frontend/vendor/SHAKA-LICENSE`).
