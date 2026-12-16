#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CRATE_DIR="$REPO_ROOT/apps/desktop/ui-wasm"
OUT_DIR="$REPO_ROOT/apps/desktop/frontend/wasm"
WASM_PATH="$CRATE_DIR/target/wasm32-unknown-unknown/release/ot_ui_wasm.wasm"

echo "==> Building ot-ui-wasm (wasm32-unknown-unknown --release)..."
cargo build --release --target wasm32-unknown-unknown --manifest-path "$CRATE_DIR/Cargo.toml"

mkdir -p "$OUT_DIR"
echo "==> Running wasm-bindgen -> $OUT_DIR"
wasm-bindgen --target web --no-typescript --remove-name-section --remove-producers-section --out-dir "$OUT_DIR" "$WASM_PATH"

echo "==> Built $(ls -lh "$OUT_DIR/ot_ui_wasm_bg.wasm" "$OUT_DIR/ot_ui_wasm.js")"
