<#
.SYNOPSIS
    Builds KlipCut as a self-contained portable Windows folder and ZIP archive.
.DESCRIPTION
    1. Compiles the release binary (klipcut.exe) via Cargo.
    2. Bundles ffmpeg.exe & ffprobe.exe into dist\KlipCut-Portable\bin\.
       If not found in PATH or .\vendor\ffmpeg\, optionally downloads the
       official Gyan.dev FFmpeg release-essentials build.
    3. Creates dist\KlipCut-Portable-win64.zip ready to run anywhere.
#>

param(
    [switch]$DownloadFfmpeg
)

$ErrorActionPreference = "Stop"

Write-Host "==> Building KlipCut (Release)..." -ForegroundColor Cyan
cargo build --release

$distRoot = Join-Path $PSScriptRoot "..\dist\KlipCut-Portable"
$binDir   = Join-Path $distRoot "bin"
$zipPath  = Join-Path $PSScriptRoot "..\dist\KlipCut-Portable-win64.zip"

if (Test-Path $distRoot) { Remove-Item -Recurse -Force $distRoot }
New-Item -ItemType Directory -Path $binDir -Force | Out-Null

# Copy KlipCut binary
Copy-Item (Join-Path $PSScriptRoot "..\target\release\klipcut.exe") (Join-Path $distRoot "klipcut.exe")

# Locate or download ffmpeg.exe & ffprobe.exe
$ffmpegSrc  = $null
$ffprobeSrc = $null

$vendorDir = Join-Path $PSScriptRoot "..\vendor\ffmpeg"
if ((Test-Path (Join-Path $vendorDir "ffmpeg.exe")) -and (Test-Path (Join-Path $vendorDir "ffprobe.exe"))) {
    $ffmpegSrc  = Join-Path $vendorDir "ffmpeg.exe"
    $ffprobeSrc = Join-Path $vendorDir "ffprobe.exe"
} else {
    $cmdFfmpeg  = Get-Command ffmpeg.exe -ErrorAction SilentlyContinue
    $cmdFfprobe = Get-Command ffprobe.exe -ErrorAction SilentlyContinue
    if ($cmdFfmpeg -and $cmdFfprobe) {
        $ffmpegSrc  = $cmdFfmpeg.Source
        $ffprobeSrc = $cmdFfprobe.Source
    }
}

if (-not $ffmpegSrc -and $DownloadFfmpeg) {
    Write-Host "==> Downloading portable FFmpeg essentials (Gyan.dev)..." -ForegroundColor Yellow
    $tmpZip = Join-Path $env:TEMP "ffmpeg-release-essentials.zip"
    $tmpExt = Join-Path $env:TEMP "ffmpeg-release-essentials"
    Invoke-WebRequest -Uri "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip" -OutFile $tmpZip
    if (Test-Path $tmpExt) { Remove-Item -Recurse -Force $tmpExt }
    Expand-Archive -Path $tmpZip -DestinationPath $tmpExt -Force
    $foundFfmpeg  = Get-ChildItem -Path $tmpExt -Recurse -Filter "ffmpeg.exe"  | Select-Object -First 1
    $foundFfprobe = Get-ChildItem -Path $tmpExt -Recurse -Filter "ffprobe.exe" | Select-Object -First 1
    if ($foundFfmpeg -and $foundFfprobe) {
        $ffmpegSrc  = $foundFfmpeg.FullName
        $ffprobeSrc = $foundFfprobe.FullName
    }
}

if ($ffmpegSrc -and $ffprobeSrc) {
    Copy-Item $ffmpegSrc  (Join-Path $binDir "ffmpeg.exe")
    Copy-Item $ffprobeSrc (Join-Path $binDir "ffprobe.exe")
    Write-Host "==> Bundled portable FFmpeg & FFprobe into bin\" -ForegroundColor Green
} else {
    Write-Host "WARNING: ffmpeg.exe / ffprobe.exe not found." -ForegroundColor Yellow
    Write-Host "Re-run with -DownloadFfmpeg, or drop ffmpeg.exe & ffprobe.exe into dist\KlipCut-Portable\bin\" -ForegroundColor Yellow
}

if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
Compress-Archive -Path "$distRoot\*" -DestinationPath $zipPath -CompressionLevel Optimal

Write-Host "`nDone! Portable package created at: $zipPath" -ForegroundColor Green
