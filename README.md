# asciiwall

A lightweight, low-resource Windows live wallpaper app in Rust supporting **Original Direct video/GIF playback**, **Dynamic 3D Full-Color ASCII**, and **Still Images**, with a cohesive Apple-inspired dark native Win32 UI, a smooth ASCII reveal animation, and a custom transparent app icon.

## Features

- **Dual Playback Modes (Full Native Quality)**:
  - **Original (Direct Mode)**: Hardware-decoded video/GIF playback via Windows Media Foundation (`IMFSourceReader` + `IMFDXGIDeviceManager`) with `MF_LOW_LATENCY = 1` and `NV12` frames kept on the GPU, rendered with a D3D11 BT.709 shader. Muted, smoothly looped, aspect-scaled to fill the screen, and **100% original resolution** (no downscaling or lossy proxies). Falls back automatically to software `NV12` / `RGB32` when hardware decoding is unavailable.
  - **ASCII (Dynamic 3D)**: Full-color `ASC2` format (16-level ASCII ramp + 12-bit RGB + 2×2 Bayer dithering, streamed frame-by-frame from disk) with real-time GPU Sobel edge detection (`|`, `-`, `/`, `\`), 3D surface-normal lighting, 4-tap supersampled glyph filtering, and density-aware smoothing on dense 8K/16K/32K grids (bilinear color blending + continuous luminous base fill to eliminate dotted moiré).
  - **Still Images**: Plays the reveal animation briefly via built-in `gdiplus.dll`, then applies natively via `SystemParametersInfoW(SPI_SETDESKWALLPAPER)` with zero background process afterwards.
- **Smooth `3.4s` ASCII Reveal Animation on Apply**:
  - Minimizes open windows cleanly (`Shell_TrayWnd` `MIN_ALL`) so you see the desktop reveal.
  - Plays a gentle ease-in-out **`3.4s`** coarse-to-fine shrinking-letters ASCII animation on `Apply`, `+ Add`, and `--autostart` across **all 3 modes**:
    - **ASCII**: Shrinks giant colored letters smoothly into the full 3D Sobel-lit ASCII grid while video plays live.
    - **Original & Still Images**: Renders live frames through a temporary glyph atlas from `34` giant letters up to `280` fine letters, dissolving seamlessly into the crisp full-quality image/video (atlas GPU texture freed immediately afterward for zero ongoing overhead).
  - Can be toggled anytime in **Settings**. Live color-tint tweaks stay instant without minimizing windows.
- **Full Apple-Style Dark Native Win32 UI**:
  - Library sidebar (`Wallpapers`) with `+ Add` / `Remove`, detail pane with `Mode`, `Quality` & `Color` (ASCII mode), `Apply`, `Pause`, `Stop`, custom dark rounded progress bar + `Cancel`, and `Settings`.
  - Custom owner-drawn dark rounded dropdowns with floating popup lists (`#0A84FF` highlight, checkmark, keyboard navigation via `Up`/`Down`/`Enter`/`Esc`).
  - Redesigned dark **Settings** dialog with macOS inset grouped cards, pill toggle switches, and live-updating controls.
  - Custom transparent multi-size liquid-glass roller icon (`app.ico`: 16, 24, 32, 48, 64, 128, 256 px) embedded into `asciiwall.exe`, titlebars, Settings, tray, and shortcuts.
  - System tray icon (`Open asciiwall`, `Pause/Resume`, `Stop Wallpaper`, `Exit`); closing the window hides to tray, frees GDI UI resources, and trims working set.
- **Live Settings** (apply immediately via `Arc<LiveOptions>` without restarting playback):
  - **Startup & Power**: Start with Windows (minimized to tray), Restore last wallpaper on startup, Pause on battery power, Pause on fullscreen or maximized window, Check for updates on startup.
  - **Playback & Desktop**: Default mode for new videos (`Original` / `ASCII`), Wallpaper brightness (`60%`–`140%`), Wallpaper opacity (`50%`–`100%`), Max frame rate (`Native`, `15`, `24`, `30`, `60` fps), Match monitor resolution (lower RAM), Software video decoding (lower RAM commit), Play ASCII reveal animation on apply, Blue desktop drag-selection box.
  - Quick **Open Logs** and **Updates** buttons in Settings.
  - **Built-in GitHub Auto-Updater**: Uses Windows' built-in `curl.exe` (zero extra crates) to check `releases/latest`, prompt the user (Yes/No), download and verify the PE header (`MZ`), swap via a detached helper, and relaunch cleanly.
- **Smart Desktop & Auto-Hide Taskbar Integration**:
  - Automatically adapts to Windows 10, Windows 11 (24H2/25H2 `Progman`/`WorkerW`), and non-topmost full-monitor desktop backdrop shells with zero hardcoded shell names or manual toggles.
  - Queries `SHAppBarMessage` (`ABM_GETSTATE` / `ABM_GETTASKBARPOS`) and leaves a clean hover edge strip on the taskbar side (always at least `1px` off exact full monitor height) so auto-hide taskbars reveal reliably on mouse hover.
  - Renders a smooth translucent blue drag-selection box on the desktop when native desktop icons are hidden or covered by a shell backdrop.
  - Single-instance Windows mutex prevents duplicate background processes from stacking wallpapers; cancellable still-image reveal handles ensure clean switching.
  - Automatically detects whether native Windows desktop icons are visible (`SysListView32` under `Progman -> SHELLDLL_DefView`) and attaches strictly behind them when enabled.
  - Recovers automatically after Explorer restarts, sleep/wake, desktop icon toggles, and display resolution changes.
- **Fast Startup & Measured Resource Use (Windows 11 25H2)**:
  - **HLSL shader bytecode cache (`.cso`)**: Compiled shaders are cached under `%LOCALAPPDATA%\asciiwall\shaders\` (FNV-1a keyed), skipping runtime `D3DCompile` on warm launches.
  - **Lazy UI creation on `--autostart`**: Hidden tray window ready in **`59 ms`**; UI controls and GDI resources are built only when opened.

| Mode | CPU | GPU | Working Set | Task Mgr Memory (`WorkingSetPrivate`) | Commit (`Private`) |
|---|---:|---:|---:|---:|---:|
| **Paused** (4K loaded, tray hidden) | `0%` | `0%` | `0.98 MB` | **`0.35 MB`** | `261.91 MB` |
| **ASCII playing** (`ASC2`) | `0.98%` | `13%` | `17.95 MB` | **`4.71 MB`** | **`19.94 MB`** |
| **Original 1080p** (full quality HW) | `4.30%` | `29%` | **`2.42 MB`** | **`0.77 MB`** | **`78.21 MB`** |
| **Original 4K** (full quality HW, post-reveal) | `2.54%` | `33%` | **`9.10 MB`** | **`3.97 MB`** | **`193.19 MB`** |
| **Still images** | `0%` | `0%` | `0 MB` | **`0 MB`** | `0 MB` |

*(Task Manager's active Memory column stays under 20 MB in every mode. Commit size in Original mode reflects the GPU driver's DXVA reference buffer pool for full-resolution hardware decoding; toggling **Software video decoding** avoids that pool at higher CPU cost.)*

- **Quality & Color Presets**:
  - `Ultra Crisp 4K-Like (320x90 @ 20 fps)`, `8K-Like Detail (480x135 @ 24 fps)`, `16K-Like Ultra (640x180 @ 24 fps)`, `32K-Like Extreme (960x270 @ 24 fps)`, `Balanced`, `Smooth Motion`, `Low CPU`.
  - `Original Video Colors (3D)` or live tint overrides (`Matrix Green`, `Amber`, `Cyan`, `Classic White`).

## Installation (New PC)

Download **`asciiwall-Setup.exe`** from [Releases](https://github.com/uditpardeshi/asciiwall/releases) and run it:
- Installs to `C:\asciiwall` (falls back to `%LOCALAPPDATA%\Programs\asciiwall` if `C:\` is restricted) — no admin rights required.
- Bundles `asciiwall.exe` (statically linked CRT + embedded multi-size icon), `app.ico`, `ffmpeg.exe`, and `FFMPEG_LICENSE.txt`.
- Creates Start Menu and Desktop shortcuts using `app.ico`.

## Build From Source

```powershell
cargo build --release
```

On Windows MSVC (Visual Studio Build Tools), run inside `VsDevCmd.bat -arch=amd64 -host_arch=amd64` so `link.exe` and `rc.exe` are available.
Output binary: `target\release\asciiwall.exe` (static CRT via `.cargo/config.toml`, embedded `app.ico` + `app.manifest` via `build.rs`).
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
- `src/direct.rs` — Media Foundation + D3D11 `NV12` full-quality player (`MF_LOW_LATENCY`), ASCII-to-video reveal morph, and `gdiplus` still-image reveal + setter
- `src/pack.rs` — Fast FFmpeg (`lanczos`) encoder (`ASC2`) and streaming `AscStream` reader
- `src/play.rs` — Dynamic 3D ASCII D3D11 renderer, coarse-to-fine reveal shader, `.cso` shader cache, generic shell backdrop detection, auto-hide taskbar-safe bounds, `minimize_all_windows()`, and `SelectionTracker`
- `src/updater.rs` — Zero-dependency GitHub release checker and self-updater (`curl.exe` + PE validation + detached swap/relaunch)
- `app.ico` / `app.rc` / `build.rs` — Multi-size transparent icon (16–256 px) and Windows resource/manifest embedding
- `installer.iss` — Inno Setup installer script (`v1.2.2`)
- `.cargo/config.toml` — Static CRT configuration (`+crt-static`)
