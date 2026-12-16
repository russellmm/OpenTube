# Build a self-contained Windows release portable bundle in dist/OpenTube-windows-x64/
# Safe to mirror with: robocopy dist\OpenTube-windows-x64 <dest> /MIR /XF *.sqlite* *.db account*
$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

Write-Host "==> Step 1/4: Building ot-ui-wasm (wasm32-unknown-unknown --release)..."
cargo build --release --target wasm32-unknown-unknown --manifest-path apps\desktop\ui-wasm\Cargo.toml
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

New-Item -ItemType Directory -Force -Path apps\desktop\frontend\wasm | Out-Null
wasm-bindgen --target web --no-typescript --remove-name-section --remove-producers-section `
    --out-dir apps\desktop\frontend\wasm `
    apps\desktop\ui-wasm\target\wasm32-unknown-unknown\release\ot_ui_wasm.wasm
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "==> Step 2/4: Stopping any running OpenTube instance..."
Get-Process -Name OpenTube -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue

Write-Host "==> Step 3/4: Building OpenTube.exe & ot-cli.exe (--release)..."
cargo build --release -p opentube-desktop -p ot-cli
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "==> Step 4/4: Assembling portable distribution folder..."
$distDir = Join-Path $repoRoot "dist\OpenTube-windows-x64"
New-Item -ItemType Directory -Force -Path $distDir | Out-Null

Copy-Item -Force "target\release\OpenTube.exe" (Join-Path $distDir "OpenTube.exe")
Copy-Item -Force "target\release\ot-cli.exe" (Join-Path $distDir "ot-cli.exe")
Copy-Item -Force "LICENSE-MIT" (Join-Path $distDir "LICENSE-MIT")
Copy-Item -Force "LICENSE-APACHE" (Join-Path $distDir "LICENSE-APACHE")
Copy-Item -Force "apps\desktop\frontend\vendor\SHAKA-LICENSE" (Join-Path $distDir "SHAKA-LICENSE")
Copy-Item -Force "README.md" (Join-Path $distDir "README.md")

$exeSize = (Get-Item (Join-Path $distDir "OpenTube.exe")).Length
Write-Host ("==> Portable build ready at {0} (OpenTube.exe: {1:N0} bytes)" -f $distDir, $exeSize)
