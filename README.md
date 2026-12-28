# asciiwall

A lightweight, low-resource Windows live wallpaper app in Rust supporting **Original Direct video/GIF playback**, **Dynamic 3D Full-Color ASCII**, and **Still Images**, with a cohesive Apple-inspired dark native Win32 UI and custom multi-size icon.

## Features

- **Dual Playback Modes**:
  - **Original (Direct Mode)**: Hardware-decoded video/GIF playback via Windows Media Foundation (`IMFSourceReader` + `IMFDXGIDeviceManager`) with `NV12` frames kept on the GPU and rendered with a D3D11 BT.709 shader. Muted, smoothly looped, and aspect-scaled to fill the screen.
  - **ASCII (Dynamic 3D)**: Full-color `ASC2` format (16-level ASCII ramp + 12-bit RGB + 2×2 Bayer dithering, streamed frame-by-frame from disk) with real-time GPU Sobel edge detection (`|`, `-`, `/`, `\`), 3D surface-normal lighting, and 4-tap supersampled glyph filtering.
  - **Still Images**: Applied natively via `SystemParametersInfoW(SPI_SETDESKWALLPAPER)` with zero background process.
- **Full Apple-Style Dark Native Win32 UI**:
  - Library sidebar (`Wallpapers`) with `+ Add` / `Remove`, detail pane with `Mode`, `Quality` & `Color` (ASCII mode), `Apply`, `Pause`, `Stop`, custom dark rounded progress bar + `Cancel`, and `Settings`.
  - Custom owner-drawn dark rounded dropdowns with floating popup lists (`#0A84FF` highlight, checkmark, keyboard navigation via `Up`/`Down`/`Enter`/`Esc`) — no default white Win32 dropdowns anywhere.
  - Redesigned dark **Settings** dialog with macOS inset grouped cards, pill toggle switches, and live-updating controls.
  - Embedded multi-size app icon (`app.ico`: 16, 32, 48, 64, 256 px) shown on the executable, titlebar, Settings dialog, shortcuts, and system tray.
  - System tray icon (`Open asciiwall`, `Pause/Resume`, `Stop Wallpaper`, `Exit`); closing the window hides to tray, frees GDI UI resources, and trims working set.
- **Live Settings** (apply immediately via `Arc<LiveOptions>` without restarting playback):
  - **Startup & Power**: Start with Windows (minimized to tray), Restore last wallpaper on startup, Pause on battery power, Pause on fullscreen or maximized window.
  - **Playback & Desktop**: Default mode for new videos (`Original` / `ASCII`), Wallpaper brightness (`60%`–`140%`), Wallpaper opacity (`50%`–`100%`), Max frame rate (`Native`, `15`, `24`, `30`, `60` fps), Blue desktop drag-selection box, Custom taskbar compatibility (`rustyfiles`).
  - Quick **Open Logs** button pointing directly to `%LOCALAPPDATA%\asciiwall`.
- **Fast Startup & Low Resource Use**:
  - **HLSL shader bytecode cache (`.cso`)**: Compiled shaders are cached under `%LOCALAPPDATA%\asciiwall\shaders\` (FNV-1a keyed), skipping runtime `D3DCompile` on subsequent launches.
  - **Lazy UI creation on `--autostart`**: Only creates a lightweight hidden tray window and starts wallpaper playback immediately; UI controls and GDI resources are built only when you open the window from the tray.
  - Verified on Windows 11 25H2:
    - Warm `--autostart` tray window ready: **`59 ms`** (`13.87 MB` private memory, hidden until opened)
    - Cold start with shader cache creation: **`354 ms`**
    - ASCII playback: **`5.31 MB` Working Set / `15.79 MB` Private**
    - Original Direct 4K playback: **`14.70 MB` Working Set / `333.83 MB` Private** (GPU decode surfaces)
- **Quality & Color Presets**:
  - `Ultra Crisp 4K-Like (320x90 @ 20 fps)`, `8K-Like Detail (480x135 @ 24 fps)`, `16K-Like Ultra (640x180 @ 24 fps)`, `32K-Like Extreme (960x270 @ 24 fps)`, `Balanced`, `Smooth Motion`, `Low CPU`.
  - `Original Video Colors (3D)` or live tint overrides (`Matrix Green`, `Amber`, `Cyan`, `Classic White`).
- **Desktop Integration & Reliability**:
  - Works on Windows 10, Windows 11 (24H2/25H2 `Progman`/`WorkerW`), and custom shell backdrops (`rustyfiles` `GPUI::Window`), switching automatically if the shell changes.
  - Renders a smooth translucent blue drag-selection box on the desktop when `rustyfiles` is active or desktop icons are hidden.
  - Pauses decoding and rendering completely on battery or when a maximized/fullscreen window covers the desktop.
  - Recovers automatically after Explorer restarts, sleep/wake, and display resolution changes.

## Installation (New PC)

Download **`asciiwall-Setup.exe`** from [Releases](https://github.com/uditpardeshi/asciiwall/releases) and run it:
- Installs to `C:\asciiwall` (falls back to `%LOCALAPPDATA%\Programs\asciiwall` if `C:\` is restricted) — no admin rights required.
- Bundles `asciiwall.exe` (statically linked CRT + embedded icon), `app.ico`, `ffmpeg.exe`, and `FFMPEG_LICENSE.txt`.
- Creates Start Menu and Desktop shortcuts using `app.ico`.

## Build From Source

```powershell
cargo build --release
```

On Windows MSVC (Visual Studio Build Tools), run inside `VsDevCmd.bat -arch=amd64 -host_arch=amd64` so `link.exe` and `rc.exe` are available.
Output binary: `target\release\asciiwall.exe` (with static CRT via `.cargo/config.toml` and embedded `app.ico` + `app.manifest` via `build.rs`).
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
- `src/ui.rs` — Native Apple-style dark Win32 UI, custom dark dropdowns, pill toggles, Settings dialog, tray icon, and lazy autostart
- `src/config.rs` — Persistent config, `LiveOptions` atomics, wallpaper library, shader cache path, and Windows Registry autostart
- `src/direct.rs` — Media Foundation + D3D11 `NV12` hardware video/GIF player and still-image setter
- `src/pack.rs` — Fast FFmpeg (`lanczos`) encoder (`ASC2`) and streaming `AscStream` reader
- `src/play.rs` — Dynamic 3D ASCII D3D11 renderer, `.cso` shader cache, desktop layer attachment, and `SelectionTracker`
- `app.ico` / `app.rc` / `build.rs` — Multi-size icon and Windows resource/manifest embedding
- `installer.iss` — Inno Setup installer script (`v1.1.0`)
- `.cargo/config.toml` — Static CRT configuration (`+crt-static`)
