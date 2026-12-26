# `asciiwall` Project Summary

A complete overview of the `asciiwall` project, every file in it, its dependencies and APIs, and how it works end-to-end.

---

## 1. Project & Build Configuration

- **[Cargo.toml](file:///c:/Users/Udit/Documents/ASCII%20wallpaper/Cargo.toml)**
  - Defines the `asciiwall` crate (`v0.1.0`, Rust edition `2021`).
  - **Dependencies**:
    - `lz4_flex = "0.11"`: Fast LZ4 compression/decompression for `.asc` animation frames.
    - `windows = "0.61"` (Windows-only): Win32 APIs for `Direct3D11`, `Direct3D_Fxc` (HLSL shader compilation), `Dxgi`, `Gdi`, `HiDpi`, `Console`, `LibraryLoader`, `Power`, `Controls` / `Controls_Dialogs` (file picker), `KeyboardAndMouse`, and `WindowsAndMessaging`.
  - **Release profile**: `opt-level = 3`, `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true` for a small, optimized executable.

- **[app.manifest](file:///c:/Users/Udit/Documents/ASCII%20wallpaper/app.manifest)** & **[build.rs](file:///c:/Users/Udit/Documents/ASCII%20wallpaper/build.rs)**
  - `app.manifest` declares Windows 8/10/11 compatibility GUIDs (`supportedOS`), which Windows requires for `WS_EX_LAYERED` child windows.
  - `build.rs` embeds `app.manifest` into the `.exe` during compilation (via `/MANIFEST:EMBED` on MSVC or `x86_64-w64-mingw32-windres` on MinGW).

---

## 2. Source Code Modules

### [src/main.rs](file:///c:/Users/Udit/Documents/ASCII%20wallpaper/src/main.rs) — Entry Point & Mode Dispatch
- Uses `#![cfg_attr(windows, windows_subsystem = "windows")]` so double-clicking [asciiwall.exe](file:///c:/Users/Udit/Documents/ASCII%20wallpaper/target/release/asciiwall.exe) opens the GUI popup without spawning a console window.
- **No arguments**: Calls `ui::run_popup()` on Windows.
- **CLI arguments**: Calls `attach_parent_console()` (`AttachConsole(ATTACH_PARENT_PROCESS)`) and supports:
  - `asciiwall pack <video> <out.asc> [cols rows fps]` (defaults to `240`×`67` at `15` fps)
  - `asciiwall play <file.asc>`

### [src/ui.rs](file:///c:/Users/Udit/Documents/ASCII%20wallpaper/src/ui.rs) — Native Windows Control Popup
- Built with pure Win32 controls (`CreateWindowExW`, `Segoe UI` font, DPI-scaled via `GetDpiForSystem` and `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`).
- **Controls & Features**:
  - **Quality dropdown** (`PRESETS`): `Balanced (240x67 @ 15 fps)`, `High Detail (320x90 @ 20 fps)`, `Smooth Motion (240x67 @ 30 fps)`, `Low CPU (160x45 @ 12 fps)`.
  - **Color dropdown** (`COLORS`): `Matrix Green`, `Amber`, `Cyan`, `Classic White`. Changing it while a wallpaper is active immediately re-applies the wallpaper with the new color.
  - **Select Video & Apply...**: Opens the native Windows file picker (`GetOpenFileNameW`) for video files (`.mp4`, `.mkv`, `.mov`, `.avi`, `.webm`, `.gif`, `.wmv`, `.m4v`) or `.asc` files.
    - If a video is selected, it spawns a background thread to run `pack::pack(...)` into `%LOCALAPPDATA%\asciiwall\current.asc`, posts `WM_PACK_DONE` (`WM_APP + 1`) back to the UI thread, and automatically calls `apply_asc(...)` to start playback.
    - If an `.asc` file is selected, it applies it immediately without conversion.
  - **Stop Wallpaper**: Stops the active `PlayHandle` and restores your normal desktop.
  - **Clean exit**: Closing the window (`WM_CLOSE` / `WM_DESTROY`) stops the wallpaper thread and cleans up GDI fonts.

### [src/pack.rs](file:///c:/Users/Udit/Documents/ASCII%20wallpaper/src/pack.rs) — Video-to-`.asc` Encoder & Loader
- **Character ramp**: `RAMP = " .:-=+*#%@"` (10 brightness levels).
- **Auto-detecting `ffmpeg` (`find_ffmpeg`)**: Checks in order:
  1. `ffmpeg.exe` next to `asciiwall.exe`
  2. `%USERPROFILE%\Documents\ffmpeg\bin\ffmpeg.exe`
  3. `%USERPROFILE%\Documents\ffmpeg\ffmpeg.exe`
  4. `ffmpeg` on system `PATH`
- **Encoding (`pack`)**:
  - Spawns `ffmpeg` (with `CREATE_NO_WINDOW = 0x08000000` on Windows so no console flashes) using the filter:
    `fps={fps},scale=1920:1080:force_original_aspect_ratio=increase,crop=1920:1080,scale={cols}:{rows}:flags=area,format=gray`
  - Reads raw grayscale frames from `ffmpeg`'s stdout, quantizes each byte to `0..9` (`RAMP` index), XORs with the previous frame, and compresses each delta with `lz4_flex::compress`.
- **`.asc` Binary Format**:
  - Header (14 bytes): `"ASC1"` (4 bytes), `cols` (`u16`), `rows` (`u16`), `fps` (`u16`), `frame_count` (`u32`).
  - Body: Repeated `compressed_len` (`u32`) + LZ4-compressed XOR delta bytes.
- **Loading (`load`)**: Validates the `"ASC1"` header and reads all compressed frame deltas into a `Movie` struct.

### [src/play.rs](file:///c:/Users/Udit/Documents/ASCII%20wallpaper/src/play.rs) — Direct3D 11 Desktop Wallpaper Renderer
- **Desktop Layering (`desktop_window`)**:
  - Finds `Progman` and sends `0x052C` (`SendMessageTimeoutW`) to split Explorer's desktop layers.
  - **Windows 11 24H2 / 25H2**: Finds `SHELLDLL_DefView` as a child of `Progman`, creates a `WS_POPUP` window with `WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`, calls `SetLayeredWindowAttributes(..., 255, LWA_ALPHA)`, switches style to `WS_CHILD | WS_VISIBLE`, reparents to `Progman` (`SetParent`), and places it directly below `SHELLDLL_DefView` (`SetWindowPos`).
  - **Classic Windows 10 / pre-24H2**: Enumerates top-level windows (`find_icons`) to find the `WorkerW` sibling behind `SHELLDLL_DefView` and parents to it.
- **GPU Rendering (`run`, `glyph_atlas`, `SHADER`)**:
  - Uses GDI (`CreateDIBSection`, `CreateFontW("Consolas")`, `TextOutW`) once at startup to rasterize `RAMP` into a grayscale glyph atlas (`DXGI_FORMAT_R8_UNORM`).
  - Initializes Direct3D 11 (`D3D11CreateDeviceAndSwapChain` with `DXGI_SWAP_EFFECT_DISCARD`) and compiles an inline HLSL vertex/pixel shader (`D3DCompile`, `vs_4_0` / `ps_4_0`).
  - Uploads the `cols`×`rows` character index grid (`DXGI_FORMAT_R8_UINT`) and constant buffer (`cell`, `grid`, `color`), then draws a single fullscreen triangle (`Draw(3, 0)`) per changed frame.
- **Lifecycle & Power/Visibility (`PlayHandle`, `spawn`, `should_pause`)**:
  - `spawn()` uses a `sync_channel` to wait for window creation, D3D11 setup, and frame 0 presentation, returning any startup error to the UI popup.
  - `PlayHandle` stops the background render thread cleanly via an `AtomicBool` and destroys the wallpaper window on exit.
  - `should_pause()` pauses updates (after frame 0) when a non-desktop foreground window is maximized (`IsZoomed`) or covers the screen, ignoring minimized (`IsIconic`) windows.
  - Logs diagnostics to `%LOCALAPPDATA%\asciiwall\asciiwall.log`.

---

## 3. External & Generated Files on Your PC

- **[asciiwall.exe](file:///c:/Users/Udit/Documents/ASCII%20wallpaper/target/release/asciiwall.exe)** — Compiled release binary.
- **[ffmpeg.exe](file:///C:/Users/Udit/Documents/ffmpeg/bin/ffmpeg.exe)** — FFmpeg (`9.1-essentials`) installed in `C:\Users\Udit\Documents\ffmpeg\bin` and added to your User `PATH`.
- **`%LOCALAPPDATA%\asciiwall\current.asc`** — Cached `.asc` file generated when you convert a video from the UI.
- **`%LOCALAPPDATA%\asciiwall\asciiwall.log`** — Runtime diagnostic log for desktop window layering and rendering.
