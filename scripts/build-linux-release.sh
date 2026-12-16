#!/usr/bin/env bash
# Build OpenTube for Linux (.deb + AppImage via cargo-tauri, or standalone release binary).
# Prerequisites on Debian/Ubuntu:
#   sudo apt install -y libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
#     librsvg2-dev libssl-dev libsecret-1-dev pkg-config build-essential \
#     gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

echo "==> Step 1/3: Building ot-ui-wasm (wasm32-unknown-unknown --release)..."
bash "$REPO_ROOT/scripts/build-wasm-ui.sh"

echo "==> Step 2/3: Running workspace tests & Clippy..."
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

if command -v cargo-tauri >/dev/null 2>&1; then
  echo "==> Step 3/3: Building Linux .deb and AppImage via cargo tauri bundle..."
  (cd apps/desktop/src-tauri && cargo tauri build --bundles deb,appimage)
  echo "==> Linux bundles generated under target/release/bundle/"
else
  echo "==> Step 3/3: cargo-tauri not installed; building standalone release binaries..."
  cargo build --release -p opentube-desktop -p ot-cli
  DIST_DIR="$REPO_ROOT/dist/OpenTube-linux-x64"
  mkdir -p "$DIST_DIR"
  cp target/release/OpenTube "$DIST_DIR/OpenTube"
  cp target/release/ot-cli "$DIST_DIR/ot-cli"
  cp LICENSE-MIT LICENSE-APACHE README.md "$DIST_DIR/"
  cp apps/desktop/frontend/vendor/SHAKA-LICENSE "$DIST_DIR/SHAKA-LICENSE"
  echo "==> Linux portable release ready at $DIST_DIR"
fi
