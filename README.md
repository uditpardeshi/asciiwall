# asciiwall

A native Windows live wallpaper app written in Rust and Direct3D 11 (`v2.0.0`). Supports **Original video/GIF playback**, **Dynamic 3D Full-Color ASCII**, and **Still Images** behind your desktop icons — with honest, real-time memory reporting and **zero working-set trimming tricks**.

## Honest Memory Expectations

Previous versions called `SetProcessWorkingSetSize(-1, -1)` to make Task Manager's *Memory* column look tiny (`1–5 MB`) while real allocated memory (`Commit`) was `56–264 MB`. **`v2.0.0` removes all fake working-set trimming** and displays live **Commit MB**, **CPU %**, and the active decode path right inside the app window.

| Mode / Profile | Real `Commit` (typical) | CPU (typical) | Trade-off |
|---|---:|---:|---|
| **Still Images** (`SPI_SETDESKWALLPAPER`) | **`0 MB`** | `0%` | Native Windows wallpaper; no background process after apply. |
| **ASCII (`ASC2`, streamed from disk)** | **`~16–25 MB`** | `0–2%` | Genuinely under 50 MB on every Windows 10/11 PC. |
| **Original — Balanced 720p (HW decode)** *(default)* | **`~45–65 MB`** | `0–2%` | Best default for laptops. Caps GPU decode pool size; varies by GPU driver. |
| **Original — Ultra-Low RAM 540p (SW decode)** | **`~25–42 MB`** | `10–25%+` | Avoids the DXVA driver ring buffer completely at higher CPU cost. |
| **Original — Full HD 1080p (HW decode)** | **`~75–110 MB`** | `1–5%` | Sharper video; GPU driver allocates 10–16 uncompressed `NV12` frames. |
| **Original — Native / 4K (HW decode)** | **`~190–280 MB`** | `2–8%` | Unscaled source. One `3840×2160` `NV12` frame is `12.4 MB` × 12–16 driver buffers. |

> **Why can't HW-decoded 1080p/4K stay under 50 MB?** Intel, AMD, and NVIDIA DXVA/D3D11VA drivers control the ring buffer of uncompressed decoded frames inside the process's commit/GPU pool. No user-space app can override that count without either lowering resolution or decoding in software on the CPU.
>
> **Note on first-time optimization:** When a video is larger than your selected profile (`720p` / `540p` / `1080p`), `asciiwall` optimizes it **once** into `%LOCALAPPDATA%\asciiwall\screen_cache\` (256 MB LRU cap) using Windows' built-in Media Foundation H.264 encoder — no `ffmpeg.exe` needed. That one-time transcode briefly peaks higher in RAM/CPU before dropping to the steady-state numbers above.

## Features

- **Dual Modes + Still Images**:
  - **Original Video / GIF**: Windows Media Foundation + D3D11 `NV12` shader with per-wallpaper quality/RAM profiles (`Balanced 720p`, `Ultra-Low RAM 540p`, `Full HD 1080p`, `Native Original`). Falls back to `SW NV12` / `RGB32` with an explicit warning if hardware decoding is unavailable.
  - **Dynamic 3D ASCII (`ASC2`)**: Full-color 16-level ramp + 12-bit RGB + 2×2 Bayer dithering streamed from disk, real-time Sobel edge glyphs (`|`, `-`, `/`, `\`), 3D surface-normal lighting, and density-aware smoothing for dense grids. Honest grid presets (`Standard 320×90`, `Detailed 480×135`, `Dense 640×180`, `Ultra 960×270`, `Balanced 240×67`, `Smooth 240×67`, `Low CPU 160×45`).
  - **Still Images**: Downscales oversized photos before the optional reveal animation, then hands off natively via `SPI_SETDESKWALLPAPER`.
- **Standalone Portability**:
  - **Original video & Still images** work 100% standalone by sharing just `asciiwall.exe` (uses Windows' built-in Media Foundation encoder, falling back to `ffmpeg.exe` when present).
  - **ASCII conversion** of new videos requires `ffmpeg.exe` beside `asciiwall.exe` (or in `%USERPROFILE%\Documents\ffmpeg` / `PATH`). Pre-converted `.asc` files play without `ffmpeg.exe`.
- **Apple-Inspired Native Dark Win32 UI**:
  - Resizable window with drag-and-drop file support, duplicate detection, double-click to apply, and `Delete` confirmation.
  - Live preview thumbnail card with media resolution/FPS/size specs and honest telemetry pill (`HW NV12 · Commit XX MB · CPU X.X%`).
  - WCAG AA (≥ 4.5:1) dark color tokens (`#006FE6` accent with `#FFFFFF` text = `4.75:1`), hover states, visible keyboard focus rings, and multi-DPI (`GetDpiForWindow`) rounded floating dropdown popups.
  - Compact 4-tab **Settings** window (`General`, `Playback`, `Storage`, `About`) that fits cleanly inside `1366×768` even at `150%` DPI.
  - Built-in **Clear Video Cache** button, `ffmpeg.exe` status readout, and rate-limit-proof GitHub release update checker (`/releases/latest` redirect, PE header check, `.cmd` retry swap).
- **Desktop Integration & Reliability**:
  - Single-instance Windows mutex, tray icon (`Open`, `Pause/Resume`, `Stop`, `Exit`), and lazy `--autostart`.
  - Attaches behind native desktop icons when visible and adapts automatically to non-topmost shell backdrops without cross-process window ownership.
  - Drops `WS_EX_LAYERED` when opacity is `100%` to avoid an extra DWM redirection surface (`~8 MB` at 1080p, `~32 MB` at 4K).
  - Auto-hide taskbar edge margin via throttled `SHAppBarMessage` cache (no per-frame Explorer IPC).
  - Multi-monitor-aware fullscreen/maximized pause, battery pause, `DXGI_ERROR_DEVICE_REMOVED` / `DEVICE_RESET` recovery, Explorer restart recovery, atomic config/library writes, log rotation (`512 KB` / `256 KB`), and LRU cache pruning (`256 MB`).
  - Optional `3.4s` ease-in-out shrinking-letters ASCII reveal animation on apply.

## Build From Source

Requires Windows MSVC (run inside `VsDevCmd.bat -arch=amd64 -host_arch=amd64`):

```powershell
cargo build --release
```

Output: `target\release\asciiwall.exe` (statically linked CRT via `.cargo/config.toml`, embedded `app.ico`, `PerMonitorV2` + `longPathAware` manifest, and Windows `VERSIONINFO` metadata via `build.rs`).

For the Inno Setup installer, place `ffmpeg.exe` and `FFMPEG_LICENSE.txt` in `dist\` (optional) or pass `/DFFMPEG_DIR=path` to `ISCC.exe installer.iss`.

## CLI Usage

```powershell
asciiwall                                         # Open UI
asciiwall --autostart                             # Start hidden in tray & restore last wallpaper
asciiwall pack <video> <out.asc> [cols rows fps]  # Convert video to ASC2 (needs ffmpeg.exe)
asciiwall play <file.asc>                         # Play ASCII wallpaper
asciiwall play-direct <video>                     # Play Original video via Media Foundation
```

## Project Structure

- `src/main.rs` — Entry point, `--autostart`, and CLI/UI dispatch
- `src/config.rs` — Atomic config/library I/O, `VideoProfile` enum, `LiveOptions`, cache stats & pruning, Windows autostart
- `src/direct.rs` — Media Foundation + D3D11 player, standalone `IMFSinkWriter` downscaler, still-image downscale + setter, thumbnail & metadata probing, device-lost recovery
- `src/pack.rs` — FFmpeg (`lanczos`) `ASC2` encoder with stderr reporting, `ffmpeg_available()`, and streaming `AscStream` reader
- `src/play.rs` — Dynamic 3D ASCII D3D11 renderer, `.cso` shader cache, throttled `BackdropCache`, opaque non-layered window optimization, multi-monitor `should_pause()`, log rotation, and live path tracking
- `src/ui.rs` — Resizable Apple-style dark Win32 UI, thumbnails, live `Commit`/`CPU` telemetry, drag-and-drop, hover & focus rings, multi-DPI rounded popups, and 4-tab Settings window
- `src/updater.rs` — Rate-limit-proof GitHub Releases checker (`/releases/latest` redirect), PE verification, rotating `updater.log`, and `.cmd` retry swap helper
- `build.rs` / `app.manifest` / `app.ico` — Multi-size icon, `PerMonitorV2` + `longPathAware` manifest, and Windows `VERSIONINFO` metadata
- `installer.iss` — Portable Inno Setup script (per-user, no admin required, optional `ffmpeg` bundling)
