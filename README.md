# OpenTube

A slim, private desktop YouTube client built in Rust for **Windows and Linux**, with optional YouTube account sign-in and a built-in YouTube player fallback.

## Architecture

OpenTube uses a **Tauri v2** desktop shell backed by a UI-agnostic **Cargo workspace**:

- `crates/ot-domain` — Pure domain types (settings, subscriptions, playlists, history, media, account status).
- `crates/ot-ipc` — Typed command/event DTOs shared between the desktop host and UI.
- `crates/ot-storage` — Embedded SQLite store (WAL mode) + one-shot FreeTube NeDB (`.db`) importer and OPML import/export.
- `crates/ot-account` — Real-browser sign-in, headless `--remote-debugging-pipe` (fd 3/4) cookie capture, `cookies.txt` import, OS secure storage (Windows DPAPI / Linux Secret Service), `SAPISIDHASH` signing.
- `crates/ot-sponsorblock` — Privacy-preserving 4-hex-char SHA-256 hash-prefix SponsorBlock client.
- `crates/ot-player-js` — Pure-Rust Boa JS sandbox with execution limits + on-disk player JS cache for `signatureCipher`/`n` transforms.
- `crates/ot-innertube` — Focused InnerTube HTTP client (search, suggestions, channels with `lockupViewModel` + signed-in `externalId`, playlists, watch/player, watch-history clear) + Atom RSS feed parser.
- `crates/ot-sabr` — UMP binary framing, pure-Rust `prost` SABR protobufs, DASH MPD synthesis, and authenticated localhost media/caption proxy (`127.0.0.1:0`).
- `crates/ot-cli` — Headless verification and management CLI for storage migration, account sign-in/CDP testing, and live YouTube/SponsorBlock smoke checks.
- `apps/desktop/src-tauri` — Tauri v2 desktop host (`OpenTube.exe`), system tray, wake lock, isolated YouTube Player Fallback child WebView, and full IPC command surface.
- `apps/desktop/frontend` — Phase 4 interactive desktop UI (Subscriptions, Search, Channels, Watch + SponsorBlock + Fallback toggle, History, Playlists, Settings, FreeTube `.db` migration).
- *Planned Phases 5–6:*
  - `apps/desktop/ui-wasm` — Rust WASM frontend migration + full UI polish.
  - Windows MSI/portable & Linux AppImage/deb packaging and security sign-off.

## Running & Testing

```powershell
# Run workspace tests & clippy
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# Run the desktop app
cargo run -p opentube-desktop
```

## License

Dual-licensed under either of:

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
