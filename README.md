# OpenTube

A slim, private desktop YouTube client built in Rust for **Windows and Linux**, with optional YouTube account sign-in and a built-in YouTube player fallback.

## Architecture

OpenTube uses a **Tauri v2** desktop shell backed by a UI-agnostic **Cargo workspace**:

- `crates/ot-domain` — Pure domain types (settings, subscriptions, playlists, history, media, account status).
- `crates/ot-ipc` — Typed command/event DTOs shared between the desktop host and UI.
- `crates/ot-storage` — Embedded SQLite store (WAL mode) + one-shot FreeTube NeDB (`.db`) importer and OPML import/export.
- *Planned Phases 2–5:*
  - `crates/ot-account` — Real-browser sign-in, headless `--remote-debugging-pipe` cookie capture, `cookies.txt` import, OS secure storage (Windows DPAPI / Linux Secret Service), `SAPISIDHASH`.
  - `crates/ot-innertube` — Focused InnerTube HTTP client + RSS feed fetcher.
  - `crates/ot-player-js` — Embedded QuickJS (`rquickjs`) sandbox for stream URL signature/`n` deciphering.
  - `crates/ot-sabr` — SABR/UMP protobuf framing and authenticated localhost media/DASH proxy.
  - `crates/ot-sponsorblock` — Privacy-preserving hash-prefix SponsorBlock client.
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
