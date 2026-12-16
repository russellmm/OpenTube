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
- *Planned Phases 4–5:*
  - `apps/desktop/src-tauri` — Tauri v2 desktop host, BotGuard PO-token worker, and isolated YouTube player fallback WebView.
  - `apps/desktop/ui-wasm` — Rust WASM frontend.

## Building & Testing

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets
```

## License

Dual-licensed under either of:

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
