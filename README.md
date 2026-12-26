# asciiwall

A lightweight Windows live **3D full-color ASCII video wallpaper** app written in Rust with Direct3D 11 and a native Win32 popup UI.

## Features

- **Native Windows Popup UI**: Launch `asciiwall.exe` with no arguments to pick a video (`.mp4`, `.mkv`, `.mov`, `.avi`, `.webm`, `.gif`, `.wmv`, `.m4v`) or `.asc` file—it converts in the background and auto-applies to your desktop.
- **Full-Color 3D ASCII (`ASC2`)**:
  - 16-level ASCII ramp with 12-bit RGB color (`4,096` colors) + 2×2 Bayer dithering per frame, compressed with LZ4 XOR deltas.
  - GPU pixel shader with 3D surface normal lighting, specular highlights, 4-tap supersampled bilinear glyph filtering, and adaptive micro-fill for ultra-dense grids.
- **Quality Presets**:
  - `Ultra Crisp 4K-Like (320x90 @ 20 fps)` *(default)*
  - `8K-Like Detail (480x135 @ 24 fps)`
  - `16K-Like Ultra (640x180 @ 24 fps)`
  - `32K-Like Extreme (960x270 @ 24 fps)`
  - `Balanced (240x67 @ 15 fps)`
  - `Smooth Motion (240x67 @ 30 fps)`
  - `Low CPU (160x45 @ 12 fps)`
- **Color Modes**: `Original Video Colors (3D)` or live tint overrides (`Matrix Green`, `Amber`, `Cyan`, `Classic White`).
- **Windows 10 & 11 (24H2/25H2) Compatible**: Supports classic `WorkerW`, Windows 11 24H2/25H2 `Progman`/`WorkerW` child layering, and custom shell/taskbar backdrops (`GPUI::Window`) with click-through (`WS_EX_LAYERED | WS_EX_TRANSPARENT`).
- **Low Resource Usage**: Skips GPU uploads on unchanged frames and pauses when a non-desktop foreground window is maximized.

## Requirements

- **Windows 10 / 11**
- **FFmpeg** (for converting videos): `asciiwall` automatically checks next to `asciiwall.exe`, `%USERPROFILE%\Documents\ffmpeg\bin\ffmpeg.exe`, `%USERPROFILE%\Documents\ffmpeg\ffmpeg.exe`, and `PATH`.

## Build

```powershell
cargo build --release
```

Output binary: `target\release\asciiwall.exe`

## Usage

- **GUI Popup**: Double-click `asciiwall.exe` (closing **X** while a wallpaper is active minimizes to the taskbar to keep it playing; click **Stop Wallpaper** to restore your normal desktop).
- **CLI**:
  ```powershell
  asciiwall pack <video> <out.asc> [cols rows fps]
  asciiwall play <file.asc>
  ```

## Project Structure

- `src/main.rs` — Entry point and GUI/CLI dispatch
- `src/ui.rs` — Native DPI-aware Win32 popup, file picker, presets, and color selector
- `src/pack.rs` — Fast FFmpeg decoder (`bicubic` direct scale) + `ASC2` encoder/loader
- `src/play.rs` — Direct3D 11 renderer, HLSL 3D ASCII shader, and Windows desktop layer attachment
- `build.rs` & `app.manifest` — Embeds Windows 8/10/11 compatibility manifest for layered child windows
