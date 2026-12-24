# Build target\pdfs-host-<arch>.msi and target\pdfs-host-portable-<arch>.zip from
# a release build for the PC this runs on. Needs the WiX tool:
#   dotnet tool install --global wix --version 6.0.2
param([ValidateSet('x64', 'arm64')][string]$Arch = 'x64')
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

$triple = @{ x64 = 'x86_64-pc-windows-msvc'; arm64 = 'aarch64-pc-windows-msvc' }[$Arch]
if (-not (rustc -vV | Select-String -SimpleMatch "host: $triple")) { throw "the Rust toolchain is not for $Arch" }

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
    -arch $Arch `
    -d "Version=$version" `
    -d "BinDir=$target\release" `
    -d "IconFile=crates\pdfs-host\icons\app.ico" `
    -o "$target\pdfs-host-$Arch.msi"
if ($LASTEXITCODE -ne 0) { throw 'wix build failed' }
Compress-Archive -Force -DestinationPath "$target\pdfs-host-portable-$Arch.zip" `
    -Path "$target\release\pdfs-host.exe", "$target\release\pdfs-hostw.exe", LICENSE
Write-Output "$target\pdfs-host-$Arch.msi" "$target\pdfs-host-portable-$Arch.zip"
