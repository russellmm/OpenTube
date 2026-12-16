# Build the OpenTube Rust-WASM UI bundle into apps/desktop/frontend/wasm/.
$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
$crateDir = Join-Path $repoRoot "apps\desktop\ui-wasm"
$outDir   = Join-Path $repoRoot "apps\desktop\frontend\wasm"
$wasmPath = Join-Path $crateDir "target\wasm32-unknown-unknown\release\ot_ui_wasm.wasm"

Write-Host "==> Building ot-ui-wasm (wasm32-unknown-unknown --release)..."
cargo build --release --target wasm32-unknown-unknown --manifest-path (Join-Path $crateDir "Cargo.toml")
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

if (-not (Test-Path $outDir)) {
    New-Item -ItemType Directory -Path $outDir | Out-Null
}

Write-Host "==> Running wasm-bindgen -> $outDir"
wasm-bindgen --target web --no-typescript --remove-name-section --remove-producers-section --out-dir $outDir $wasmPath
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$wasmOut = Join-Path $outDir "ot_ui_wasm_bg.wasm"
$jsOut   = Join-Path $outDir "ot_ui_wasm.js"
Write-Host ("==> Built {0} ({1:N0} bytes) + {2} ({3:N0} bytes)" -f (Split-Path -Leaf $wasmOut), (Get-Item $wasmOut).Length, (Split-Path -Leaf $jsOut), (Get-Item $jsOut).Length)
