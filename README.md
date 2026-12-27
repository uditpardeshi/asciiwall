# asciiwall

A lightweight, low-resource Windows live wallpaper app in Rust supporting **Original Direct video/GIF playback**, **Dynamic 3D Full-Color ASCII**, and **Still Images**, with a native Apple-inspired dark Win32 UI.

## Features

- **Dual Playback Modes**:
  - **Original (Direct Mode)**: Hardware-decoded video/GIF playback via Windows Media Foundation (`IMFSourceReader` + `IMFDXGIDeviceManager`) with `NV12` frames kept on the GPU and rendered with a D3D11 BT.709 shader. Muted, smoothly looped, and aspect-scaled to fill the screen.
  - **ASCII (Dynamic 3D)**: Full-color `ASC2` format (16-level ASCII ramp + 12-bit RGB + 2×2 Bayer dithering, streamed frame-by-frame from disk) with real-time GPU Sobel edge detection (`|`, `-`, `/`, `\`), 3D surface-normal lighting, and 4-tap supersampled glyph filtering.
  - **Still Images**: Applied natively via `SystemParametersInfoW(SPI_SETDESKWALLPAPER)` with zero background process.
- **Apple-Style Dark Native Win32 UI**:
  - Library sidebar (`Wallpapers`) with `+ Add` / `Remove`, detail pane with `Mode`, `Quality` & `Color` (shown in ASCII mode), `Apply`, `Pause`, `Stop`, background FFmpeg conversion progress + `Cancel`, and `Settings`.
  - System tray icon (`Open`, `Pause/Resume`, `Stop Wallpaper`, `Exit`); closing the window hides to tray and frees UI GDI resources + trims working set.
- **Quality & Color Presets**:
  - `Ultra Crisp 4K-Like (320x90 @ 20 fps)`, `8K-Like Detail (480x135 @ 24 fps)`, `16K-Like Ultra (640x180 @ 24 fps)`, `32K-Like Extreme (960x270 @ 24 fps)`, `Balanced`, `Smooth Motion`, `Low CPU`.
  - `Original Video Colors (3D)` or live tint overrides (`Matrix Green`, `Amber`, `Cyan`, `Classic White`).
- **Desktop Integration & Reliability**:
  - Works on Windows 10, Windows 11 (24H2/25H2 `Progman`/`WorkerW`), and custom shell backdrops (`rustyfiles` `GPUI::Window`), switching automatically if the shell changes.
  - Renders a smooth translucent blue drag-selection box on the desktop when `rustyfiles` is active or desktop icons are hidden.
  - Pauses decoding and rendering completely on battery or when a maximized/fullscreen window covers the desktop.
  - Recovers automatically after Explorer restarts, sleep/wake, and display resolution changes.
  - `--autostart` flag starts hidden in the tray and restores the last wallpaper.

## Installation (New PC)

Download **`asciiwall-Setup.exe`** from [Releases](https://github.com/uditpardeshi/asciiwall/releases) and run it:
- Per-user install to `%LOCALAPPDATA%\Programs\asciiwall` (no admin rights required).
- Bundles `asciiwall.exe` (statically linked CRT), `ffmpeg.exe`, and `FFMPEG_LICENSE.txt`.
- Creates a Start Menu shortcut (`asciiwall`).

## Build From Source

```powershell
cargo build --release
```

Output binary: `target\release\asciiwall.exe` (with static CRT via `.cargo/config.toml`).
An Inno Setup script is also included at `installer.iss`.

## CLI Usage

```powershell
asciiwall                                         # Open UI
asciiwall --autostart                             # Start hidden in tray & restore last wallpaper
asciiwall pack <video> <out.asc> [cols rows fps]  # Convert video to ASC2
asciiwall play <file.asc>                         # Play ASCII wallpaper
asciiwall play-direct <video>                     # Play Original video via Media Foundation
```

## Project Structure

- `src/main.rs` — Entry point, `--autostart`, and CLI/UI dispatch
- `src/ui.rs` — Native Apple-style dark Win32 UI, library, tray icon, and Settings dialog
- `src/config.rs` — Persistent config, wallpaper library, and Windows Registry autostart
- `src/direct.rs` — Media Foundation + D3D11 `NV12` hardware video/GIF player and still-image setter
- `src/pack.rs` — Fast FFmpeg (`lanczos`) encoder (`ASC2`) and streaming `AscStream` reader
- `src/play.rs` — Dynamic 3D ASCII D3D11 renderer, desktop layer attachment, and `SelectionTracker`
- `installer.iss` — Inno Setup per-user installer script
- `.cargo/config.toml` — Static CRT configuration (`+crt-static`)
