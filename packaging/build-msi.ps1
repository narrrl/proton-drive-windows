# Build target\pdfs-host.msi from a release build. Needs the WiX tool:
#   dotnet tool install --global wix --version 6.0.2
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

cargo build --release --locked -p pdfs-host
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

$version = (cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).packages |
    Where-Object name -eq 'pdfs-host' | Select-Object -ExpandProperty version
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }

wix build packaging\wix\pdfs-host.wxs `
    -arch x64 `
    -d "Version=$version" `
    -d "BinDir=$target\release" `
    -d "IconFile=crates\pdfs-host\icons\app.ico" `
    -o "$target\pdfs-host.msi"
if ($LASTEXITCODE -ne 0) { throw 'wix build failed' }
Write-Output "$target\pdfs-host.msi"
