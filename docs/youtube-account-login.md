# OpenTube Optional YouTube Account Login & Player Fallback

## Overview

OpenTube works completely signed out by default. Optional YouTube account sign-in lets outgoing YouTube requests authenticate as a signed-in user while keeping all subscriptions, playlists, watch history, and settings strictly local in OpenTube's SQLite database. Nothing in OpenTube's local library is ever synced to Google.

## Sign-In Flow (`crates/ot-account`)

Google refuses sign-in inside embedded WebViews or browsers launched with automation flags (`navigator.webdriver`). OpenTube avoids both:

1. **Browser Discovery (`browser.rs`):** Locates an installed Chromium-based browser:
   - **Windows:** Chrome, Edge, or Brave under `ProgramFiles`, `ProgramFiles(x86)`, and `LocalAppData`.
   - **Linux:** Chrome, Chromium, Edge, Brave, or Vivaldi in standard paths and `PATH`.
   - **macOS:** Chrome, Edge, Brave, or Chromium under `/Applications`.
2. **Normal Sign-In Window:** Launches the browser with an isolated `--user-data-dir` (`<data_dir>/account-browser-profile`) and **no debugging flags**, opening Google's YouTube channel-switcher sign-in URL.
3. **Graceful Close & Private Pipe Capture (`cdp_pipe.rs`):** When the user clicks **Finish sign in**, OpenTube closes the browser gracefully (`taskkill /PID <pid>` without `/F` on Windows; `SIGTERM` on Unix) so cookies flush to disk. It then reopens that profile headless with `--remote-debugging-pipe` on `about:blank`:
   - **Windows:** Passes inheritable pipe handles as MSVC CRT fd 3 (read) and fd 4 (write) via `CreateProcessW` and `STARTUPINFOW.lpReserved2`.
   - **Unix/Linux:** Duplicates pipe descriptors onto fd 3 and fd 4 in `pre_exec`.
   - Sends NUL-terminated CDP JSON-RPC `Storage.getCookies`, filters strictly to `youtube.com` / `*.youtube.com`, then shuts down cleanly with `Browser.close`. **No TCP port is opened at any point.**
4. **`cookies.txt` Fallback (`cookies.rs`):** Users without a supported Chromium browser can import a Netscape-format `cookies.txt` file. Import is refused unless a non-expired `SAPISID` or `__Secure-3PAPISID` cookie is present.

## Security & Storage (`secure_store.rs`)

All account files live under `<data_dir>` (`%APPDATA%\OpenTube` on Windows, `~/.config/OpenTube` on Linux):

| File / Folder | Purpose |
| --- | --- |
| `account.json` | Boolean `enabled` toggle |
| `account-cookies.bin` (Windows) / Secret Service entry (Linux) | Encrypted `youtube.com` cookies |
| `account-browser-profile/` | Isolated Chromium profile used only for sign-in |

- **Windows:** Encrypted with Win32 DPAPI (`CryptProtectData` / `CryptUnprotectData`) with application-specific entropy.
- **Linux:** Stored in the OS Secret Service via `keyring` (`sync-secret-service`).
- **No Plaintext Fallback:** If OS secure storage is unavailable, OpenTube refuses to save cookies.
- **Sign Out:** Clears in-memory cookies, deletes the encrypted cookie store, removes `account-browser-profile/`, and disables account usage.
- **Request Signing:** Computes `SAPISIDHASH` (and `SAPISID1PHASH` / `SAPISID3PHASH` when present) in pure Rust (`sha1`), mirroring `__Secure-3PAPISID` to `SAPISID` when needed.

## YouTube Player Fallback (`apps/desktop/src-tauri/src/youtube_fallback.rs`)

When enabled in **Settings → YouTube Account → Use YouTube's player when OpenTube's player fails** (or triggered manually via the **YouTube Player** button under a video):

- Mounts an isolated Tauri v2 child WebView (`ytfallback`) directly over the watch page's player container using its own profile directory (`<data_dir>/ytfallback-profile`) with `.incognito(true)` enabled, launched off the main UI thread (`async` + `spawn_blocking`) so WebView2 creation never blocks the app window.
- `ytfallback` has **zero Tauri IPC capability grants** (`capabilities/default.json` grants access only to `main`).
- Starts each fallback session in a clean in-memory incognito profile, sets consent cookies (`SOCS=CAI`, `CONSENT=YES+`) natively via `Webview::set_cookie`, and—only when the user has signed in and enabled their account—injects active decrypted `youtube.com` cookies (preserving `HttpOnly`, `Secure`, `Domain`, and `Path`) before navigating to the video.
- Injects CSS hiding YouTube chrome so `#movie_player` fills the player area cleanly.
- Restricts navigation to `https://www.youtube.com/watch?`; clicking other links opens them in the user's normal system browser instead.

## CLI Diagnostics

```powershell
cargo run -p ot-cli -- account detect-browser
cargo run -p ot-cli -- account test-cdp-pipe
cargo run -p ot-cli -- account status
cargo run -p ot-cli -- account sign-in
cargo run -p ot-cli -- account sign-out
```
