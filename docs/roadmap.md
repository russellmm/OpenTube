# OpenTube Feature Roadmap

This document tracks post-Phase-6 features and enhancements for **OpenTube**.

## Implemented Post-Phase-6 Enhancements

### 1. Channel Page Tabs — Home & About *(Implemented)*
- Add **Home** and **About** tabs to the Channel view alongside the existing **Videos** tab (which already supports **Newest**, **Most Popular**, and **Oldest** sorting plus Load More pagination).
- **Home tab:** Displays channel featured videos and horizontal/grid shelves returned by YouTube's channel Home page.
- **About tab:** Displays the full channel description, channel statistics (subscribers, total views, video count, join date, country), and clickable external links.
- *(Future expansion: Posts, Playlists, and Search Channel tabs.)*

### 2. YouTube Search Filters *(Implemented)*
- Support YouTube InnerTube search filter parameters directly in the Search view and CLI:
  - **Sort By:** Relevance, Upload Date, View Count, Rating
  - **Upload Date:** Any, Last Hour, Today, This Week, This Month, This Year
  - **Type:** All, Video, Channel, Playlist
  - **Duration:** Any, Under 4 minutes, 4–20 minutes, Over 20 minutes

### 4. Channel Avatar Backfill for CSV / OPML Imports *(Implemented)*
- Automatically backfill missing channel avatar (`thumbnail_url`) entries in SQLite for subscriptions imported from CSV or OPML (which do not include channel pictures).
- Automatically updates the stored avatar whenever a subscribed channel is visited, runs a bounded background backfill after CSV/OPML import or on the Channels view, and offers a manual **Refresh Avatars** button.

### 8. Secondary Native Stream Engine — BotGuard PO Token + Full SABR UMP *(Implemented)*
- Add an optional, secondary ad-free native playback path behind OpenTube's primary `IOS` adaptive DASH engine (and before falling back to the isolated YouTube Player WebView):
  - **BotGuard PO Token Minter:** Isolated, off-main-thread hidden WebView helper that runs YouTube's WebPo/BotGuard challenge to mint and cache `poToken` + `visitorData`.
  - **Full SABR UMP Streaming Engine (`ot-sabr`):** Builds `VideoPlaybackAbrRequest` protobuf requests with `ClientAbrState`, selected format IDs, `ustreamerConfig`, and `poToken`, parses UMP responses (`MEDIA_HEADER`, `MEDIA`, `MEDIA_END`, `NEXT_REQUEST_POLICY`, `SABR_REDIRECT`, `SABR_ERROR`, `STREAM_PROTECTION_STATUS`), and streams requested video/audio ranges through OpenTube's authenticated `127.0.0.1` media proxy.

### Watched Video Indicator *(Implemented)*
- Visually mark videos that have already been watched (recorded in local SQLite watch history) across Subscriptions, Channel pages, Search results, and Playlists:
  - Dim the video thumbnail and title text (brightening slightly on hover).
  - Show a top-left **`Watched`** badge over the thumbnail.
  - Render the red watch-progress bar along the bottom edge of the thumbnail.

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
