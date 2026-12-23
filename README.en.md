<div align="center">
  <img src="./crates/pin-ui/assets/app_icon_256.png" width="96" height="96" alt="FlashPin Logo" />
  <h1>FlashPin (闪贴)</h1>
  <p><strong>A lightweight, high-performance native Windows tool for screenshots, pinning, offline PP-OCRv6, and AI translation (built with Rust)</strong></p>
  <p>
    <a href="./README.md">简体中文</a> | English
  </p>
  <p>
    <a href="https://github.com/DDSSY/flashpin/releases/latest"><img src="https://img.shields.io/github/v/release/DDSSY/flashpin?style=flat-square&color=2563eb" alt="Latest Release" /></a>
    <img src="https://img.shields.io/badge/Platform-Windows%20x64-0078d4?style=flat-square" alt="Windows x64" />
    <img src="https://img.shields.io/badge/Built%20With-Rust-orange?style=flat-square" alt="Built with Rust" />
    <a href="https://github.com/DDSSY/flashpin/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/DDSSY/flashpin/release.yml?branch=main&style=flat-square" alt="Release CI" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MITNC--1.0-red.svg" alt="License: MITNC-1.0" /></a>
  </p>
</div>

Compared with **Snipaste**, **PixPin**, and **ShareX**, FlashPin focuses on **low idle memory via native Rust, built-in offline PP-OCRv6 with automatic sensitive-data redaction, in-place AI translation overlays, and D3D11 GPU-accelerated audio screen recording**—all in one lightweight desktop app.

## Download & Installation

Grab the latest build from the [Releases page](https://github.com/DDSSY/flashpin/releases/latest). **New users should download `setup.exe`:**

| Package | Best For | Size (v2.2.0) | Notes |
| :--- | :--- | :--- | :--- |
| **`flashpin-v*-win64-setup.exe`** | **Standard install (Recommended)** | ~34.2 MB | Windows installer (`%LOCALAPPDATA%\Programs\FlashPin`, no admin rights required) with Start Menu/desktop shortcuts and silent upgrades |
| **`flashpin-v*-win64-portable.zip`** | Portable / USB drive | ~36.6 MB | Ready to run after extraction, bundles PP-OCRv6 & ONNX Runtime plus `install.ps1` / `uninstall.ps1` |
| **`flashpin-v*-win64-app-only.zip`** | In-app hot updates only | ~5.09 MB | Contains only `flashpin.exe` for incremental updates; **do not download this alone for a fresh install** |

### System Requirements

- **OS**: Windows x64 (64-bit).
- **Privileges**: Installed per-user (`PrivilegesRequired=lowest`); administrator privileges are not required.
- **Hardware Acceleration**: Local PP-OCRv6 defaults to DirectML GPU acceleration and falls back to CPU. MP4 recording uses a D3D11 GPU NV12 conversion pipeline and falls back to CPU NV12 when unsupported or when overlays are enabled.
- **Audio**: MP4 recording mixes system audio (WASAPI Loopback) and microphone input; it automatically falls back to video-only when no audio device is available.

### Windows SmartScreen & SHA-256 Verification

Release binaries are currently not code-signed, so Windows Defender SmartScreen may display a warning on first launch:

1. Verify you downloaded the file from the official [Releases page](https://github.com/DDSSY/flashpin/releases).
2. Check its hash against `SHA256SUMS.txt` using PowerShell:
   ```powershell
   Get-FileHash .\flashpin-v2.2.0-win64-setup.exe -Algorithm SHA256
   ```
3. Once verified, click **More info → Run anyway** in the SmartScreen dialog.

## Core Features

### 1. Fast Capture & Smart Region Detection
- Multi-monitor, mixed-DPI, negative-coordinate virtual desktops, and HDR (RGBA16F) tone mapping.
- Win32 Z-Order & UIA window/control detection (filters ghost windows and occluded layers) with Visual Edge Snapping.
- Pixel-level magnifier showing coordinates and HEX color values.

### 2. Flicker-Free Image Pinning
- Smooth, flicker-free pinned windows with scroll zoom, `Ctrl + Scroll` opacity, rotate/flip, and click-through mode.
- Magnetic edge snapping across pinned windows and 50% overlay comparison mode.
- Direct clipboard pinning and cross-app OLE `CF_HDROP` drag-out.

### 3. Offline PP-OCRv6 & Auto-Redaction
- ONNX Runtime with DirectML GPU acceleration by default (automatic CPU fallback), lazy loading, and 3-minute idle unloading.
- Fluent-style OCR popup with search, copy, and QR code decoding (`rqrr`).
- Automatic detection and redaction of phone numbers, ID numbers, emails, IPs, and API keys/tokens.

### 4. AI Translation & In-Place Overlays
- OpenAI Chat Completions compatible endpoint (custom Base URL, API key, and model; defaults to `gpt-4o-mini` with a connection test button).
- Streaming/batched floating translation with local caching, automatic background color sampling, in-place text replacement, and baked export.

### 5. Annotation, Mockup, Long Scroll & Screen Recording
- Compact grouped toolbar: rectangle, ellipse, arrow, pen, highlighter, step numbers, spotlight, loupe (2x–4x), text, mosaic, and Gaussian blur.
- One-click mockup styling and dynamic date watermarks.
- Auto/manual scrolling capture (downward/rightward, scrollbar and fixed-sidebar removal, seam tuning, and bottom-crop bar).
- Region recording to GIF (dirty-rect delta encoding) or H.264 + AAC MP4 (WASAPI loopback + microphone mix, optional click highlight and keystroke HUD, floating capsule with live FPS and re-record button).
- Local capture and OCR history search index.

### 6. Incremental Hot Updates & Mirror Fallback
- Uses GitHub Releases `latest.json` manifest to download only the ~5 MB `app-only` executable package.
- Built-in fallback mirrors (`https://ghfast.top/` and `https://gh-proxy.org/`) with strict SHA-256, ZIP CRC-32, and PE `MZ` header verification.

## Default Hotkeys

| Action | Default Hotkey | Description |
| :--- | :--- | :--- |
| Capture screenshot | `Ctrl + Alt + S` | Open fullscreen selection and annotation mode |
| Capture & OCR | `Ctrl + Alt + O` | Select a region and run PP-OCRv6 immediately |
| Pin clipboard | `F3` | Pin clipboard image or text to the desktop |
| Hide / Show all pins | `Shift + F3` | Toggle visibility of all pinned windows |
| Region recording | `Ctrl + Alt + G` | Record a selected region as GIF or MP4 |

## Privacy & Network Behavior

- **Offline-First**: Captures, pinning, annotations, scrolling screenshots, recording, QR decoding, and PP-OCRv6 run locally. With AI translation unconfigured and auto-update checking disabled, FlashPin makes no outbound network requests.
- **API Key Storage**: `translate_api_url`, `translate_api_key`, and `translate_model` are stored as **plaintext JSON** in `config.json` (no DPAPI or OS keyring encryption yet). Avoid saving high-privilege keys on shared machines and never share your `config.json` publicly.
- **Update Checks & Mirrors**: Auto-check is enabled by default (`auto_check_update: true`). 12 seconds after startup, FlashPin queries `https://github.com/DDSSY/flashpin/releases/latest/download/latest.json`. If a new version is found, it **only shows a desktop notification** and never silently downloads or installs in the background. Downloads from fallback mirrors are verified against SHA-256, ZIP CRC-32, and the PE `MZ` header.

### How to Disable Auto-Update Checks

Edit `config.json` (see paths below), set `auto_check_update` to `false`, and restart FlashPin:

```json
{
  "auto_check_update": false
}
```

## FAQ

- **What if a default hotkey conflicts with another app?**  
  FlashPin registers `Ctrl + Alt + S`, `Ctrl + Alt + O`, `F3`, `Shift + F3`, and `Ctrl + Alt + G` by default. Adjust them in Settings or `config.json` and restart.
- **Upgrading from legacy `PixPin-RS`?**  
  Starting in `v2.1.2`, loading config automatically migrates legacy `PixPin-RS` filename templates to `FlashPin_...` and the default save folder from `...\pixpin-rs` to `Pictures\FlashPin` (`v1.1.0` already migrates the legacy `pixpin-rs` config directory).
- **Will MP4 recording fail without a microphone?**  
  No. If no audio device is detected, MP4 recording automatically falls back to video-only.
- **How much memory does it use when idle?**  
  Since `v2.1.0`, the `--snip-host` process launches on demand and exits after 90 seconds of inactivity, while the OCR engine lazy-loads and unloads after 3 minutes idle.

## Configuration & Data Paths

- **Portable mode**: When `config.json` exists next to `flashpin.exe`, it is preferred.
- **Standard install / defaults**:
  - Config: `%APPDATA%\FlashPin\config.json`
  - History & index: `%APPDATA%\FlashPin\history\`
  - Local OCR models & runtime: `%LOCALAPPDATA%\FlashPin\models\` (portable builds also check a sibling `models\` folder)

## Project Structure & Local Build

- `crates/app`: App entry, system tray, CLI subcommands, config, history index, AI translation client, and updater
- `crates/capture`: DXGI / GDI / WGC capture, HDR tone mapping, scrolling stitch, and GIF / MP4 recording
- `crates/region-detect`: Win32 Z-Order / UIA window detection, occlusion culling, and gradient edge snapping
- `crates/ocr`: PP-OCRv6 (DBNet + SVTR/CTC) ONNX inference, DirectML GPU acceleration, auto-redaction, and QR decoding
- `crates/annotator`: Vector/pixel annotation stack, spotlight/mosaic/blur, and mockup rendering
- `crates/pin-ui`: Fluent-style capture overlay, pinned windows, context menus, settings, history, recording, and scrolling UI
- `crates/input-hook`: Windows global hotkeys and mouse/keyboard hooks

### Build from Source

```powershell
# 1. Fetch PP-OCRv6 and ONNX Runtime assets
.\scripts\setup-paddle-ocr.ps1

# 2. Format check, clippy, and unit tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked

# 3. Package release artifacts (portable, app-only, Inno Setup installer, latest.json)
.\scripts\package-release.ps1 -RepoSlug "DDSSY/flashpin"
```

## Releases & CI

`.github/workflows/release.yml` runs on `v*.*.*` tags or manual `workflow_dispatch`: GitHub Actions tests, builds, packages all artifacts on Windows runners, and attaches `latest.json` and `SHA256SUMS.txt` to the Release.

## License

This project is licensed under the **MIT + NO CLAUDE License (MITNC-1.0)** (`LicenseRef-MITNC-1.0`), a source-available license that excludes Anthropic, PBC / Claude. See [LICENSE](./LICENSE) for the full text. For vulnerability reporting and binary verification, see [SECURITY.md](./SECURITY.md).
