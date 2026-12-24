# Build target\pdfs-host.msi and target\pdfs-host-portable.zip from a release
# build. Needs the WiX tool:
#   dotnet tool install --global wix --version 6.0.2
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

# With the C runtime linked in, the programs also start on a PC that never got
# the Visual C++ redistributable.
$env:RUSTFLAGS = "$env:RUSTFLAGS -C target-feature=+crt-static".Trim()
cargo build --release --locked -p pdfs-host
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

$version = (cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).packages |
    Where-Object name -eq 'pdfs-host' | Select-Object -ExpandProperty version
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }

foreach ($exe in 'pdfs-host.exe', 'pdfs-hostw.exe') {
    $bytes = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes((Resolve-Path "$target\release\$exe")))
    if ($bytes -match '(?i)vcruntime140|msvcp140') { throw "$exe needs the Visual C++ redistributable" }
}

wix build packaging\wix\pdfs-host.wxs `
    -arch x64 `
    -d "Version=$version" `
    -d "BinDir=$target\release" `
    -d "IconFile=crates\pdfs-host\icons\app.ico" `
    -o "$target\pdfs-host.msi"
if ($LASTEXITCODE -ne 0) { throw 'wix build failed' }
Compress-Archive -Force -DestinationPath "$target\pdfs-host-portable.zip" `
    -Path "$target\release\pdfs-host.exe", "$target\release\pdfs-hostw.exe", LICENSE
Write-Output "$target\pdfs-host.msi" "$target\pdfs-host-portable.zip"
