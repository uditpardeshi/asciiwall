//! Draws the movie behind the desktop icons with one D3D11 draw call per frame.

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{s, w, BOOL, PCSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::pack::{load, Error, RAMP10, RAMP16};

fn log_line(msg: &str) {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("asciiwall");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(dir.join("asciiwall.log")) {
        let _ = writeln!(f, "{msg}");
    }
}

const SHADER: &str = r#"
Texture2D<uint>  cells : register(t0);
Texture2D<float> atlas : register(t1);
cbuffer C : register(b0) {
    uint2 cell;       // high-res glyph dimensions in atlas
    uint2 grid;
    float3 color;
    uint color_mode;  // 0 = monochrome tint, 1 = per-cell RGB
    float2 screen;
    float max_ramp;
    float _pad;
};

float4 vs(uint id : SV_VertexID) : SV_Position {
    return float4(float2((id << 1) & 2, id & 2) * float2(2, -2) + float2(-1, 1), 0, 1);
}

float heightAt(int2 c) {
    int2 cc = clamp(c, int2(0, 0), int2(grid) - 1);
    uint ch = cells.Load(int3(cc, 0)) & 0xF;
    return float(ch) / max_ramp;
}

float3 unpackColor(uint raw) {
    float3 rgb = float3(
        float((raw >> 4) & 0xF),
        float((raw >> 8) & 0xF),
        float((raw >> 12) & 0xF)
    ) / 15.0;
    float luma = dot(rgb, float3(0.299, 0.587, 0.114));
    return saturate(lerp(float3(luma, luma, luma), rgb, 1.22));
}

float sampleBilinear(uint ch, float2 f) {
    float2 pos = clamp(f, 0.0, 0.999) * float2(cell - 1);
    uint2 p0 = uint2(floor(pos));
    uint2 p1 = min(p0 + 1, cell - 1);
    float2 w = frac(pos);
    int xOff = int(ch * cell.x);
    float a00 = atlas.Load(int3(xOff + int(p0.x), int(p0.y), 0));
    float a10 = atlas.Load(int3(xOff + int(p1.x), int(p0.y), 0));
    float a01 = atlas.Load(int3(xOff + int(p0.x), int(p1.y), 0));
    float a11 = atlas.Load(int3(xOff + int(p1.x), int(p1.y), 0));
    return lerp(lerp(a00, a10, w.x), lerp(a01, a11, w.x), w.y);
}

// 4-tap supersampled glyph read for crisp 4K/8K/16K+ grids.
float sampleGlyph(uint ch, float2 f) {
    float2 d = float2(0.18, 0.18);
    return 0.25 * (
        sampleBilinear(ch, f + float2(-d.x, -d.y)) +
        sampleBilinear(ch, f + float2( d.x, -d.y)) +
        sampleBilinear(ch, f + float2(-d.x,  d.y)) +
        sampleBilinear(ch, f + float2( d.x,  d.y))
    );
}

float4 ps(float4 p : SV_Position) : SV_Target {
    float2 g = (p.xy / screen) * float2(grid);
    int2 c = clamp(int2(g), int2(0, 0), int2(grid) - 1);
    float2 f = frac(g);

    uint raw = cells.Load(int3(c, 0));
    uint ch = raw & 0xF;
    float h = float(ch) / max_ramp;

    // 3D surface normal from neighboring cell luminance.
    float hL = heightAt(c + int2(-1, 0));
    float hR = heightAt(c + int2(1, 0));
    float hU = heightAt(c + int2(0, -1));
    float hD = heightAt(c + int2(0, 1));
    float3 normal = normalize(float3((hL - hR) * 2.4, (hU - hD) * 2.4, 0.62));

    float3 keyDir = normalize(float3(-0.40, -0.50, 0.77));
    float3 halfVec = normalize(keyDir + float3(0.0, 0.0, 1.0));
    float diff = saturate(dot(normal, keyDir));
    float spec = pow(saturate(dot(normal, halfVec)), 18.0) * h;

    float a = sampleGlyph(ch, f);
    a = smoothstep(0.06, 0.85, a);

    // At 8K/16K/32K densities, cells are tiny on screen; add adaptive micro-fill
    // so ultra-dense grids stay bright and photorealistic without losing ASCII texture.
    float cellPx = screen.x / float(grid.x);
    float micro = saturate(1.0 - (cellPx - 1.5) / 4.5);
    float fill = lerp(0.08, 0.52, micro) * (0.35 + 0.65 * h);

    float3 baseCol = color_mode == 1 ? unpackColor(raw) : color;
    float3 cleanCol = pow(max(baseCol, 0.0001), 0.90);

    float shade = 0.62 + 0.58 * diff;
    float3 litCol = lerp(cleanCol, float3(1.0, 1.0, 1.0), spec * 0.40);
    float3 rgb = litCol * (a * shade * 1.15 + spec * a * 0.45) + cleanCol * fill;
    return float4(saturate(rgb), 1.0);
}
"#;

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    DefWindowProcW(h, m, w, l)
}

unsafe extern "system" fn find_icons(top: HWND, out: LPARAM) -> BOOL {
    if FindWindowExW(Some(top), None, w!("SHELLDLL_DefView"), None).is_ok() {
        // Classic layout: the wallpaper WorkerW is the next sibling.
        if let Ok(worker) = FindWindowExW(None, Some(top), w!("WorkerW"), None) {
            *(out.0 as *mut HWND) = worker;
        }
    }
    true.into()
}

unsafe extern "system" fn find_desktop_cover(top: HWND, out: LPARAM) -> BOOL {
    if !IsWindowVisible(top).as_bool() {
        return true.into();
    }
    let mut name = [0u16; 64];
    let len = GetClassNameW(top, &mut name) as usize;
    let cls = String::from_utf16_lossy(&name[..len]);
    if cls == "GPUI::Window" {
        let mut r = RECT::default();
        if GetWindowRect(top, &mut r).is_ok() {
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            let ex = GetWindowLongPtrW(top, GWL_EXSTYLE) as u32;
            if (r.right - r.left) >= sw - 8
                && (r.bottom - r.top) >= sh - 8
                && (ex & WS_EX_TOPMOST.0) == 0
            {
                *(out.0 as *mut HWND) = top;
                return false.into();
            }
        }
    }
    true.into()
}

/// Keeps a top-level overlay window immediately above `cover` (and below normal apps/dock).
unsafe fn place_above_cover(hwnd: HWND, cover: HWND, width: i32, height: i32) {
    let prev = GetWindow(cover, GW_HWNDPREV).unwrap_or(HWND_BOTTOM);
    if prev == hwnd {
        return; // already directly above cover
    }
    let insert_after = if prev.is_invalid() { HWND_BOTTOM } else { prev };
    let _ = SetWindowPos(
        hwnd,
        Some(insert_after),
        0,
        0,
        width,
        height,
        SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE,
    );
}

/// Creates a window between the static wallpaper and the desktop icons.
/// Returns (hwnd, optional_desktop_cover_hwnd).
unsafe fn desktop_window(width: i32, height: i32) -> Result<(HWND, Option<HWND>), Error> {
    let instance: HINSTANCE = GetModuleHandleW(None)?.into();
    let class = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: w!("asciiwall"),
        ..Default::default()
    };
    RegisterClassW(&class);

    // If a custom shell/taskbar (e.g. rustyfiles GPUI::Window) covers Progman with
    // a fullscreen static wallpaper backdrop, sit directly above it (still below apps/dock).
    let mut cover = HWND::default();
    let _ = EnumWindows(Some(find_desktop_cover), LPARAM(&mut cover as *mut _ as isize));
    if !cover.is_invalid() {
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            w!("asciiwall"),
            w!("asciiwall"),
            WS_POPUP | WS_VISIBLE,
            0,
            0,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )?;
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        place_above_cover(hwnd, cover, width, height);
        log_line(&format!(
            "d3d11 desktop_window (above custom taskbar cover={:?}): hwnd={:?} size={}x{}",
            cover.0, hwnd.0, width, height
        ));
        return Ok((hwnd, Some(cover)));
    }

    let progman = FindWindowW(w!("Progman"), None)?;
    // Undocumented: asks Explorer to split the desktop into layers.
    let _ = SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, None);

    // Windows 11 24H2+: icons and WorkerW are children of Progman.
    // Attach as a layered child of Progman's WorkerW so WorkerW can never cover it,
    // while keeping desktop icons (SHELLDLL_DefView) above it.
    let icons = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None).ok();
    let child_worker = FindWindowExW(Some(progman), None, w!("WorkerW"), None).ok();
    let (parent, use_layered) = match (icons, child_worker) {
        (_, Some(w)) => (w, true),
        (Some(_), None) => (progman, true),
        (None, None) => {
            let mut worker = HWND::default();
            let _ = EnumWindows(Some(find_icons), LPARAM(&mut worker as *mut _ as isize));
            if worker.is_invalid() {
                let _ = SendMessageTimeoutW(progman, 0x052C, WPARAM(0), LPARAM(0), SMTO_NORMAL, 1000, None);
                let _ = EnumWindows(Some(find_icons), LPARAM(&mut worker as *mut _ as isize));
            }
            if worker.is_invalid() {
                return Err("could not find the desktop layer".into());
            }
            (worker, false)
        }
    };

    // Primary monitor, converted to the parent's coordinates.
    let mut origin = [POINT { x: 0, y: 0 }];
    MapWindowPoints(None, Some(parent), &mut origin);

    let ex_style = if use_layered { WS_EX_LAYERED } else { WINDOW_EX_STYLE(0) };
    let hwnd = CreateWindowExW(
        ex_style,
        w!("asciiwall"),
        w!("asciiwall"),
        WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
        origin[0].x,
        origin[0].y,
        width,
        height,
        Some(parent),
        None,
        Some(instance),
        None,
    )?;
    if use_layered {
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
    }
    let insert_after = if parent == progman { icons.unwrap_or(HWND_TOP) } else { HWND_TOP };
    SetWindowPos(
        hwnd,
        Some(insert_after),
        origin[0].x,
        origin[0].y,
        width,
        height,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    )?;

    let prog_ex = GetWindowLongPtrW(progman, GWL_EXSTYLE);
    log_line(&format!(
        "d3d11 desktop_window: progman={:?} (ex=0x{:x}) icons={:?} parent={:?} hwnd={:?} size={}x{}",
        progman.0,
        prog_ex,
        icons.map(|h| h.0),
        parent.0,
        hwnd.0,
        width,
        height
    ));
    Ok((hwnd, None))
}

/// Renders the character ramp once into a grayscale strip using GDI.
unsafe fn glyph_atlas(cw: i32, ch: i32, ramp: &str) -> Result<Vec<u8>, Error> {
    let width = cw * ramp.len() as i32;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -ch, // top-down
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let dc = CreateCompatibleDC(None);
    let mut bits: *mut c_void = std::ptr::null_mut();
    let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
    let old_bitmap = SelectObject(dc, bitmap.into());
    let font = CreateFontW(
        ch,
        cw,
        0,
        0,
        600,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        ANTIALIASED_QUALITY,
        FIXED_PITCH.0 as u32,
        w!("Consolas"),
    );
    let old_font = SelectObject(dc, font.into());
    SetTextColor(dc, COLORREF(0x00FF_FFFF));
    SetBkMode(dc, TRANSPARENT);
    for (i, c) in ramp.encode_utf16().enumerate() {
        let _ = TextOutW(dc, i as i32 * cw, 0, &[c]);
    }
    let _ = GdiFlush();
    let pixels = std::slice::from_raw_parts(bits as *const u8, (width * ch * 4) as usize);
    let gray = pixels.chunks_exact(4).map(|p| p[1]).collect();
    SelectObject(dc, old_font);
    SelectObject(dc, old_bitmap);
    let _ = DeleteObject(font.into());
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(dc);
    Ok(gray)
}

unsafe fn texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    pitch: u32,
    format: DXGI_FORMAT,
    data: &[u8],
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView), Error> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: data.as_ptr().cast(),
        SysMemPitch: pitch,
        SysMemSlicePitch: 0,
    };
    let mut tex = None;
    device.CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
    let tex = tex.ok_or("no texture")?;
    let mut view = None;
    device.CreateShaderResourceView(&tex, None, Some(&mut view))?;
    Ok((tex, view.ok_or("no view")?))
}

unsafe fn compile(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>, Error> {
    let mut code = None;
    D3DCompile(
        SHADER.as_ptr().cast(),
        SHADER.len(),
        None,
        None,
        None,
        entry,
        target,
        0,
        0,
        &mut code,
        None,
    )?;
    let code = code.ok_or("shader compile failed")?;
    Ok(std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize())
        .to_vec())
}

/// True when the desktop is likely hidden behind a maximized/fullscreen window.
unsafe fn should_pause() -> bool {
    let fg = GetForegroundWindow();
    if fg.is_invalid() {
        return false;
    }
    if IsIconic(fg).as_bool() {
        return false;
    }
    let mut name = [0u16; 32];
    let len = GetClassNameW(fg, &mut name) as usize;
    let class = String::from_utf16_lossy(&name[..len]);
    if class == "Progman" || class == "WorkerW" {
        return false;
    }
    if IsZoomed(fg).as_bool() {
        return true;
    }
    let mut r = RECT::default();
    GetWindowRect(fg, &mut r).is_ok()
        && r.left <= 0
        && r.top <= 0
        && r.right >= GetSystemMetrics(SM_CXSCREEN)
        && r.bottom >= GetSystemMetrics(SM_CYSCREEN)
}

pub struct PlayHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PlayHandle {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PlayHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn play(path: &str) -> Result<(), Error> {
    let movie = load(path)?;
    let stop = Arc::new(AtomicBool::new(false));
    unsafe { run(movie, None, &stop, None) }
}

pub fn spawn(path: String, color_override: Option<[f32; 3]>) -> Result<PlayHandle, String> {
    let movie = load(&path).map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    let thread = std::thread::spawn(move || {
        let mut ready = Some(tx);
        if let Err(e) = unsafe { run(movie, color_override, &stop_clone, ready.as_mut()) } {
            log_line(&format!("d3d11 run error: {e}"));
            if let Some(tx) = ready.take() {
                let _ = tx.send(Err(e.to_string()));
            }
        }
    });
    match rx.recv() {
        Ok(Ok(())) => Ok(PlayHandle { stop, thread: Some(thread) }),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            let _ = thread.join();
            Err("wallpaper thread exited unexpectedly".into())
        }
    }
}

#[repr(C)]
struct Constants {
    cell: [u32; 2],
    grid: [u32; 2],
    color: [f32; 3],
    color_mode: u32,
    screen: [f32; 2],
    max_ramp: f32,
    _pad: f32,
}

unsafe fn run(
    movie: crate::pack::Movie,
    color_override: Option<[f32; 3]>,
    stop: &AtomicBool,
    mut ready: Option<&mut std::sync::mpsc::SyncSender<Result<(), String>>>,
) -> Result<(), Error> {
    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let (width, height) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
    let (cols, rows) = (movie.cols as u32, movie.rows as u32);
    let cw = (width as u32 / cols).max(1);
    let ch = (height as u32 / rows).max(1);
    let (hwnd, cover) = desktop_window(width, height)?;

    let swap_desc = DXGI_SWAP_CHAIN_DESC {
        BufferDesc: DXGI_MODE_DESC {
            Width: width as u32,
            Height: height as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ..Default::default()
        },
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        OutputWindow: hwnd,
        Windowed: true.into(),
        // Blt model: works with layered child windows.
        SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
        Flags: 0,
    };
    let (mut swap, mut device, mut ctx) = (None, None, None);
    D3D11CreateDeviceAndSwapChain(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_SINGLETHREADED,
        None,
        D3D11_SDK_VERSION,
        Some(&swap_desc),
        Some(&mut swap),
        Some(&mut device),
        None,
        Some(&mut ctx),
    )?;
    let swap: IDXGISwapChain = swap.ok_or("no swap chain")?;
    let device: ID3D11Device = device.ok_or("no device")?;
    let ctx: ID3D11DeviceContext = ctx.ok_or("no context")?;

    let back: ID3D11Texture2D = swap.GetBuffer(0)?;
    let mut target = None;
    device.CreateRenderTargetView(&back, None, Some(&mut target))?;

    let mut vs = None;
    device.CreateVertexShader(&compile(s!("vs"), s!("vs_4_0"))?, None, Some(&mut vs))?;
    let mut ps = None;
    device.CreatePixelShader(&compile(s!("ps"), s!("ps_4_0"))?, None, Some(&mut ps))?;

    let ramp = if movie.is_color { RAMP16 } else { RAMP10 };
    let color_mode = if movie.is_color && color_override.is_none() { 1 } else { 0 };
    let color = color_override.unwrap_or([0.0, 1.0, 0.4]);

    let mut screen = vec![0u16; (cols * rows) as usize];
    let screen_bytes = std::slice::from_raw_parts(screen.as_ptr().cast::<u8>(), screen.len() * 2);
    let (cell_tex, cell_view) = texture(
        &device,
        cols,
        rows,
        cols * 2,
        DXGI_FORMAT_R16_UINT,
        screen_bytes,
    )?;
    let atlas_cw = (cw * 3).max(24);
    let atlas_ch = (ch * 3).max(48);
    let atlas = glyph_atlas(atlas_cw as i32, atlas_ch as i32, ramp)?;
    let atlas_w = atlas_cw * ramp.len() as u32;
    let (_atlas_tex, atlas_view) = texture(
        &device,
        atlas_w,
        atlas_ch,
        atlas_w,
        DXGI_FORMAT_R8_UNORM,
        &atlas,
    )?;

    let constants = Constants {
        cell: [atlas_cw, atlas_ch],
        grid: [cols, rows],
        color,
        color_mode,
        screen: [width as f32, height as f32],
        max_ramp: (ramp.len() - 1) as f32,
        _pad: 0.0,
    };
    let buffer_desc = D3D11_BUFFER_DESC {
        ByteWidth: size_of::<Constants>() as u32,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: (&constants as *const Constants).cast(),
        ..Default::default()
    };
    let mut cbuffer = None;
    device.CreateBuffer(&buffer_desc, Some(&init), Some(&mut cbuffer))?;

    ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    ctx.VSSetShader(vs.as_ref(), None);
    ctx.PSSetShader(ps.as_ref(), None);
    ctx.PSSetConstantBuffers(0, Some(&[cbuffer]));
    ctx.PSSetShaderResources(0, Some(&[Some(cell_view), Some(atlas_view)]));
    ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
        Width: width as f32,
        Height: height as f32,
        MaxDepth: 1.0,
        ..Default::default()
    }]));

    let interval = Duration::from_secs_f64(1.0 / movie.fps as f64);
    let mut next = Instant::now();
    let mut index = 0;
    let mut msg = MSG::default();
    let mut first_frame = true;

    let result: Result<(), Error> = (|| {
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return Ok(());
                }
                DispatchMessageW(&msg);
            }
            // Explorer restarted and took our window with it.
            if !IsWindow(Some(hwnd)).as_bool() {
                return Ok(());
            }
            if let Some(c) = cover {
                if IsWindow(Some(c)).as_bool() {
                    place_above_cover(hwnd, c, width, height);
                }
            }
            if !first_frame && should_pause() {
                std::thread::sleep(Duration::from_millis(250));
                next = Instant::now();
                continue;
            }

            if index == 0 {
                screen.fill(0); // first delta is against a blank frame
            }
            let expected = if movie.is_color { screen.len() * 2 } else { screen.len() };
            let delta = lz4_flex::decompress(&movie.frames[index], expected)?;
            if delta.len() != expected {
                return Err("corrupt frame".into());
            }
            let changed = first_frame || delta.iter().any(|&d| d != 0);
            if movie.is_color {
                for (cell, pair) in screen.iter_mut().zip(delta.chunks_exact(2)) {
                    *cell ^= u16::from_le_bytes([pair[0], pair[1]]);
                }
            } else {
                for (cell, &d) in screen.iter_mut().zip(&delta) {
                    *cell ^= d as u16;
                }
            }
            index = (index + 1) % movie.frames.len();

            // Unchanged frames cost nothing on the GPU.
            if changed {
                ctx.UpdateSubresource(&cell_tex, 0, None, screen.as_ptr().cast(), cols * 2, 0);
                ctx.OMSetRenderTargets(Some(&[target.clone()]), None);
                ctx.Draw(3, 0);
                swap.Present(0, DXGI_PRESENT(0)).ok()?;
            }
            if first_frame {
                first_frame = false;
                log_line("d3d11 first frame presented");
                if let Some(tx) = ready.take() {
                    let _ = tx.send(Ok(()));
                }
            }

            next += interval;
            match next.checked_duration_since(Instant::now()) {
                Some(wait) => std::thread::sleep(wait),
                None => next = Instant::now(),
            }
        }
    })();

    if IsWindow(Some(hwnd)).as_bool() {
        let _ = DestroyWindow(hwnd);
    }
    result
}
