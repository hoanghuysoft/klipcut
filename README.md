# KlipCut — Portable Lossless & Smart Video Cutter (Rust + Slint + FFmpeg)

A lightweight, portable Windows desktop application for cutting and merging videos using **FFmpeg stream copying (remuxing)** or **frame-accurate Smart Cut**, built with **Rust** and **Slint 1.19** (Skia CPU software renderer—no Electron, no bundled browser, no GPU driver dependency).

## Cut Modes
- **Keyframe Snap (Pure Lossless, Default)**: Snaps In-points to the nearest preceding keyframe and runs pure `-c copy` remuxing—zero re-encoding, zero quality loss, instant export.
- **Smart Cut (Frame-Accurate Hybrid)**: When your In-point falls between keyframes, automatically probes the source video's codec (`H.264`, `H.265/HEVC`, `VP9`, `AV1`), profile, level, pixel format, color metadata, and MP4/MOV track timescale, re-encodes **only** the short lead-in GOP (`In → next keyframe`, typically 1–5s), stream-copies the rest of the clip untouched, and concatenates them losslessly. If your In-point is already on a keyframe, it automatically skips re-encoding and runs pure `-c copy`.
- **Exact Copy (Raw Stream Copy)**: Passes your exact timestamp directly to `-c copy` without snapping or re-encoding.

## Precision Cutting UX
- Instant timeline scrubbing with live in-memory RGB24 frame previews.
- Packet-level **keyframe detection** (`ffprobe`) with green keyframe tick marks along the timeline and a live `KEYFRAME` / `Inter-frame` HUD badge.
- Frame-by-frame (`-1f` / `+1f`), second-by-second (`-1s` / `+1s`), and keyframe-to-keyframe (`Prev KF` / `Next KF`) navigation.
- Editable `HH:MM:SS.mmm` Start (In) and End (Out) timecodes.
- Live Smart Cut preview readout showing the exact lead-in duration to be re-encoded vs. stream-copied.
- **Multi-Segment Cut Queue**: Queue multiple segments from the same video and either merge them or export each as a separate clip using your active Cut Mode.

## Keyboard Shortcuts
| Shortcut | Action |
|---|---|
| `←` / `→` | Step backward / forward 1 frame |
| `Shift + ←` / `Shift + →` | Jump to previous / next keyframe |
| `I` | Set In-point at playhead |
| `O` | Set Out-point at playhead |

## Building on Windows

### Prerequisites
- [Rust toolchain](https://rustup.rs/) (MSVC target, Rust 1.95+ for Slint 1.19)
- `ffmpeg.exe` and `ffprobe.exe` (either in `PATH`, in `vendor\ffmpeg\`, or auto-downloaded by the build script)

### One-Command Portable Build
Open PowerShell in the project folder:

```powershell
.\scripts\build-portable.ps1 -DownloadFfmpeg
```

This compiles `klipcut.exe`, bundles `ffmpeg.exe` and `ffprobe.exe` into `bin\`, and produces `dist\KlipCut-Portable-win64.zip`.

## Portable Folder Layout
```text
KlipCut-Portable/
├── klipcut.exe
└── bin/
    ├── ffmpeg.exe
    └── ffprobe.exe
```

## Automated Build & Release (GitHub Actions)
Push the repository to GitHub (no local Rust/VS setup needed):
- **Publish a Release**: Push a version tag (`git tag v0.1.0 && git push origin v0.1.0`). GitHub Actions compiles `klipcut.exe` on `windows-latest`, bundles portable FFmpeg/FFprobe, and attaches `KlipCut-Portable-win64.zip` to a new GitHub Release.
- **Test Build Only**: Open the **Actions** tab → **Build & Release Windows Portable** → **Run workflow** to download the ZIP from workflow artifacts.
