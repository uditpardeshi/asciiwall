//! Draws the ASCII movie behind the desktop icons with one D3D11 draw call per frame,
//! streaming frames from disk and recovering automatically from Explorer restarts, sleep,
//! and resolution changes.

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
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, SetProcessWorkingSetSize, SetThreadPriority,
    THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{shader_cache_dir, LiveOptions};
use crate::pack::{AscStream, Error, EDGE4, RAMP10, RAMP16};

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Loads compiled HLSL bytecode from disk cache, falling back to D3DCompile only on cache miss.
pub unsafe fn compile_cached(
    cache_name: &str,
    source: &str,
    entry: PCSTR,
    target: PCSTR,
) -> Result<Vec<u8>, Error> {
    let hash = fnv1a64(source.as_bytes());
    let path = shader_cache_dir().join(format!("{cache_name}_{hash:016x}.cso"));
    if let Ok(bytes) = std::fs::read(&path) {
        if !bytes.is_empty() {
            return Ok(bytes);
        }
    }
    let mut code = None;
    D3DCompile(
        source.as_ptr().cast(),
        source.len(),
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
    let bytes =
        std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize())
            .to_vec();
    let _ = std::fs::write(&path, &bytes);
    Ok(bytes)
}

pub unsafe fn apply_window_opacity(hwnd: HWND, alpha: u8) {
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    if (ex & WS_EX_LAYERED.0) == 0 && alpha < 255 {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex | WS_EX_LAYERED.0) as isize);
    }
    if (ex & WS_EX_LAYERED.0) != 0 || alpha < 255 {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    }
}

pub fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

pub fn log_line(msg: &str) {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("asciiwall");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(dir.join("asciiwall.log")) {
        let _ = writeln!(f, "{msg}");
    }
}

#[derive(Clone, Copy)]
pub struct PausePolicy {
    pub on_battery: bool,
    pub on_fullscreen: bool,
}

impl Default for PausePolicy {
    fn default() -> Self {
        Self {
            on_battery: true,
            on_fullscreen: true,
        }
    }
}

const SHADER: &str = r#"
Texture2D<uint>  cells : register(t0);
Texture2D<float> atlas : register(t1);
cbuffer C : register(b0) {
    uint2 cell;
    uint2 grid;
    float3 color;
    uint color_mode;
    float2 screen;
    float max_ramp;
    float brightness;
    float4 sel_rect;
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

    // 8-neighbor Sobel edge detection for dynamic directional ASCII (| - / \).
    float hL  = heightAt(c + int2(-1,  0));
    float hR  = heightAt(c + int2( 1,  0));
    float hU  = heightAt(c + int2( 0, -1));
    float hD  = heightAt(c + int2( 0,  1));
    float hUL = heightAt(c + int2(-1, -1));
    float hUR = heightAt(c + int2( 1, -1));
    float hDL = heightAt(c + int2(-1,  1));
    float hDR = heightAt(c + int2( 1,  1));

    float gx = (hUR + 2.0 * hR + hDR) - (hUL + 2.0 * hL + hDL);
    float gy = (hDL + 2.0 * hD + hDR) - (hUL + 2.0 * hU + hUR);
    float edgeMag = length(float2(gx, gy));

    // Dynamically switch to directional contour glyphs on sharp edges (ASC2 has 16..19).
    uint glyph = ch;
    if (max_ramp > 10.0 && edgeMag > 0.34 && h > 0.08) {
        // Edge tangent is perpendicular to gradient (gx, gy): (-gy, gx)
        float ax = abs(gy);
        float ay = abs(gx);
        if (ay > ax * 2.2) {
            glyph = 16; // '|' vertical contour
        } else if (ax > ay * 2.2) {
            glyph = 17; // '-' horizontal contour
        } else if (gx * gy > 0.0) {
            glyph = 18; // '/' diagonal contour
        } else {
            glyph = 19; // '\' diagonal contour
        }
    }

    // 3D surface normal + unsharp micro-contrast.
    float3 normal = normalize(float3((hL - hR) * 2.4, (hU - hD) * 2.4, 0.58));
    float avgN = 0.25 * (hL + hR + hU + hD);
    float hSharp = saturate(h + (h - avgN) * 0.40);

    float3 keyDir = normalize(float3(-0.40, -0.50, 0.77));
    float3 halfVec = normalize(keyDir + float3(0.0, 0.0, 1.0));
    float diff = saturate(dot(normal, keyDir));
    float spec = pow(saturate(dot(normal, halfVec)), 18.0) * hSharp;

    float a = sampleGlyph(glyph, f);
    a = smoothstep(0.05, 0.82, a);

    float cellPx = screen.x / float(grid.x);
    float micro = saturate(1.0 - (cellPx - 1.5) / 4.5);
    float fill = lerp(0.08, 0.52, micro) * (0.35 + 0.65 * hSharp);

    float3 baseCol = color_mode == 1 ? unpackColor(raw) : color;
    float3 cleanCol = pow(max(baseCol, 0.0001), 0.88);

    float shade = 0.64 + 0.60 * diff;
    float3 litCol = lerp(cleanCol, float3(1.0, 1.0, 1.0), spec * 0.42);
    float3 rgb = (litCol * (a * shade * 1.18 + spec * a * 0.48) + cleanCol * fill) * brightness;

    // Translucent blue desktop drag-selection box (when active).
    if (sel_rect.z > sel_rect.x && sel_rect.w > sel_rect.y) {
        if (p.x >= sel_rect.x && p.x <= sel_rect.z && p.y >= sel_rect.y && p.y <= sel_rect.w) {
            bool border = (p.x < sel_rect.x + 1.5 || p.x > sel_rect.z - 1.5 ||
                           p.y < sel_rect.y + 1.5 || p.y > sel_rect.w - 1.5);
            float3 selFill = float3(0.04, 0.52, 1.0);
            float3 selBorder = float3(0.25, 0.65, 1.0);
            rgb = border ? lerp(rgb, selBorder, 0.90) : lerp(rgb, selFill, 0.24);
        }
    }
    return float4(saturate(rgb), 1.0);
}
"#;

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_NCHITTEST => LRESULT(-1), // HTTRANSPARENT: pass mouse/selection through
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}

unsafe extern "system" fn find_icons(top: HWND, out: LPARAM) -> BOOL {
    if FindWindowExW(Some(top), None, w!("SHELLDLL_DefView"), None).is_ok() {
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

pub unsafe fn has_desktop_cover() -> bool {
    let mut cover = HWND::default();
    let _ = EnumWindows(Some(find_desktop_cover), LPARAM(&mut cover as *mut _ as isize));
    !cover.is_invalid()
}

/// Keeps the overlay window immediately above `cover` (and below normal apps/dock).
pub unsafe fn place_above_cover(hwnd: HWND, cover: HWND, width: i32, height: i32) {
    let prev = GetWindow(cover, GW_HWNDPREV).unwrap_or(HWND_BOTTOM);
    if prev == hwnd {
        return;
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
/// Returns `(hwnd, optional_desktop_cover_hwnd)`.
pub unsafe fn desktop_window(
    width: i32,
    height: i32,
    detect_cover: bool,
    alpha: u8,
) -> Result<(HWND, Option<HWND>), Error> {
    let instance: HINSTANCE = GetModuleHandleW(None)?.into();
    let class = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        lpszClassName: w!("asciiwall"),
        ..Default::default()
    };
    RegisterClassW(&class);

    let mut cover = HWND::default();
    if detect_cover {
        let _ = EnumWindows(Some(find_desktop_cover), LPARAM(&mut cover as *mut _ as isize));
    }
    if !cover.is_invalid() {
        // Owned WS_POPUP directly above GPUI::Window so GPUI's DXGI swapchain
        // cannot cover it, while staying below normal apps/dock and click-through.
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            w!("asciiwall"),
            w!("asciiwall"),
            WS_POPUP | WS_VISIBLE,
            0,
            0,
            width,
            height,
            Some(cover),
            None,
            Some(instance),
            None,
        )?;
        SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA)?;
        place_above_cover(hwnd, cover, width, height);
        log_line(&format!(
            "desktop_window (above cover={:?}): hwnd={:?} size={}x{}",
            cover.0, hwnd.0, width, height
        ));
        return Ok((hwnd, Some(cover)));
    }

    let progman = FindWindowW(w!("Progman"), None)?;
    let _ = SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, None);

    let icons = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None).ok();
    let child_worker = FindWindowExW(Some(progman), None, w!("WorkerW"), None).ok();
    let (parent, use_layered) = match (icons, child_worker) {
        (_, Some(w)) => (w, true),
        (Some(_), None) => (progman, true),
        (None, None) => {
            let mut worker = HWND::default();
            let _ = EnumWindows(Some(find_icons), LPARAM(&mut worker as *mut _ as isize));
            if worker.is_invalid() {
                let _ = SendMessageTimeoutW(
                    progman,
                    0x052C,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_NORMAL,
                    1000,
                    None,
                );
                let _ = EnumWindows(Some(find_icons), LPARAM(&mut worker as *mut _ as isize));
            }
            if worker.is_invalid() {
                return Err("could not find the desktop layer".into());
            }
            (worker, false)
        }
    };

    let mut origin = [POINT { x: 0, y: 0 }];
    MapWindowPoints(None, Some(parent), &mut origin);

    let ex_style = if use_layered || alpha < 255 { WS_EX_LAYERED } else { WINDOW_EX_STYLE(0) };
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
    if use_layered || alpha < 255 {
        SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA)?;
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

    log_line(&format!(
        "desktop_window: progman={:?} icons={:?} parent={:?} hwnd={:?} size={}x{}",
        progman.0,
        icons.map(|h| h.0),
        parent.0,
        hwnd.0,
        width,
        height
    ));
    Ok((hwnd, None))
}

unsafe fn glyph_atlas(cw: i32, ch: i32, ramp: &str) -> Result<Vec<u8>, Error> {
    let width = cw * ramp.len() as i32;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -ch,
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

unsafe fn compile(name: &str, entry: PCSTR, target: PCSTR) -> Result<Vec<u8>, Error> {
    compile_cached(name, SHADER, entry, target)
}

pub struct SelectionTracker {
    was_down: bool,
    dragging: bool,
    start: POINT,
    current: POINT,
}

impl SelectionTracker {
    pub fn new() -> Self {
        Self {
            was_down: false,
            dragging: false,
            start: POINT::default(),
            current: POINT::default(),
        }
    }

    unsafe fn is_desktop_point(pt: POINT, cover: Option<HWND>, own_hwnd: HWND) -> bool {
        let hit = WindowFromPoint(pt);
        if hit.is_invalid() {
            return false;
        }
        if hit == own_hwnd || cover.is_some_and(|c| hit == c) {
            return true;
        }
        let root = GetAncestor(hit, GA_ROOT);
        let mut name = [0u16; 64];
        for h in [hit, root] {
            if h.is_invalid() {
                continue;
            }
            let len = GetClassNameW(h, &mut name) as usize;
            let cls = String::from_utf16_lossy(&name[..len]);
            if matches!(
                cls.as_str(),
                "Progman" | "WorkerW" | "SHELLDLL_DefView" | "SysListView32"
            ) {
                return true;
            }
            if cover.is_some_and(|c| h == c) {
                return true;
            }
        }
        false
    }

    unsafe fn native_selection_visible(cover: Option<HWND>) -> bool {
        if cover.is_some() {
            return false;
        }
        if let Ok(prog) = FindWindowW(w!("Progman"), None) {
            if let Ok(defv) = FindWindowExW(Some(prog), None, w!("SHELLDLL_DefView"), None) {
                if let Ok(lv) = FindWindowExW(Some(defv), None, w!("SysListView32"), None) {
                    return IsWindowVisible(lv).as_bool();
                }
            }
        }
        false
    }

    /// Returns `(sel_rect, changed_this_tick, is_dragging)`.
    pub unsafe fn update(&mut self, cover: Option<HWND>, own_hwnd: HWND) -> ([f32; 4], bool, bool) {
        let down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
        let mut changed = false;

        if down && !self.was_down {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_ok()
                && !Self::native_selection_visible(cover)
                && Self::is_desktop_point(pt, cover, own_hwnd)
            {
                self.dragging = true;
                self.start = pt;
                self.current = pt;
            }
        } else if down && self.dragging {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_ok() && (pt.x != self.current.x || pt.y != self.current.y) {
                self.current = pt;
                changed = true;
            }
        } else if !down && self.dragging {
            self.dragging = false;
            changed = true;
        }
        self.was_down = down;

        let rect = if self.dragging {
            let x0 = self.start.x.min(self.current.x) as f32;
            let y0 = self.start.y.min(self.current.y) as f32;
            let x1 = self.start.x.max(self.current.x) as f32;
            let y1 = self.start.y.max(self.current.y) as f32;
            if (x1 - x0) >= 2.0 && (y1 - y0) >= 2.0 {
                [x0, y0, x1, y1]
            } else {
                [0.0; 4]
            }
        } else {
            [0.0; 4]
        };
        (rect, changed, self.dragging)
    }
}

/// True when playback should pause (battery or maximized/fullscreen foreground window).
pub unsafe fn should_pause(policy: PausePolicy, manual_pause: &AtomicBool) -> bool {
    if manual_pause.load(Ordering::Relaxed) {
        return true;
    }
    if policy.on_battery {
        let mut power = SYSTEM_POWER_STATUS::default();
        if GetSystemPowerStatus(&mut power).is_ok() && power.ACLineStatus == 0 {
            return true;
        }
    }
    if !policy.on_fullscreen {
        return false;
    }
    let fg = GetForegroundWindow();
    if fg.is_invalid() || IsIconic(fg).as_bool() {
        return false;
    }
    let mut name = [0u16; 32];
    let len = GetClassNameW(fg, &mut name) as usize;
    let class = String::from_utf16_lossy(&name[..len]);
    if class == "Progman" || class == "WorkerW" || class == "Shell_TrayWnd" {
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
    pub stop: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
    pub thread: Option<JoinHandle<()>>,
}

impl PlayHandle {
    pub fn set_paused(&self, p: bool) {
        self.paused.store(p, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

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
    let stream = AscStream::open(path)?;
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let opts = Arc::new(LiveOptions::from_config(&crate::config::AppConfig::default()));
    unsafe { run(stream, None, opts, &stop, &paused, None) }
}

pub fn spawn(
    path: String,
    color_override: Option<[f32; 3]>,
    opts: Arc<LiveOptions>,
) -> Result<PlayHandle, String> {
    let stream = AscStream::open(&path).map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let paused_clone = Arc::clone(&paused);
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    let thread = std::thread::spawn(move || {
        let mut ready = Some(tx);
        if let Err(e) = unsafe {
            run(stream, color_override, opts, &stop_clone, &paused_clone, ready.as_mut())
        } {
            log_line(&format!("d3d11 run error: {e}"));
            if let Some(tx) = ready.take() {
                let _ = tx.send(Err(e.to_string()));
            }
        }
    });
    match rx.recv() {
        Ok(Ok(())) => Ok(PlayHandle { stop, paused, thread: Some(thread) }),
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
    brightness: f32,
    sel_rect: [f32; 4],
}

unsafe fn create_d3d_pipeline(
    hwnd: HWND,
    width: i32,
    height: i32,
    cols: u32,
    rows: u32,
    is_color: bool,
    color_override: Option<[f32; 3]>,
    brightness: f32,
) -> Result<
    (
        IDXGISwapChain,
        ID3D11Device,
        ID3D11DeviceContext,
        Option<ID3D11RenderTargetView>,
        ID3D11Texture2D,
        ID3D11Buffer,
        Constants,
    ),
    Error,
> {
    let cw = (width as u32 / cols).max(1);
    let ch = (height as u32 / rows).max(1);
    let swap_desc = DXGI_SWAP_CHAIN_DESC {
        BufferDesc: DXGI_MODE_DESC {
            Width: width as u32,
            Height: height as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ..Default::default()
        },
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 1,
        OutputWindow: hwnd,
        Windowed: true.into(),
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
    device.CreateVertexShader(&compile("ascii_vs", s!("vs"), s!("vs_4_0"))?, None, Some(&mut vs))?;
    let mut ps = None;
    device.CreatePixelShader(&compile("ascii_ps", s!("ps"), s!("ps_4_0"))?, None, Some(&mut ps))?;

    let ramp_full: String = if is_color {
        format!("{RAMP16}{EDGE4}")
    } else {
        RAMP10.to_string()
    };
    let max_ramp = if is_color { (RAMP16.len() - 1) as f32 } else { (RAMP10.len() - 1) as f32 };
    let color_mode = if is_color && color_override.is_none() { 1 } else { 0 };
    let color = color_override.unwrap_or([0.0, 1.0, 0.4]);

    let zeros = vec![0u16; (cols * rows) as usize];
    let zero_bytes = std::slice::from_raw_parts(zeros.as_ptr().cast::<u8>(), zeros.len() * 2);
    let (cell_tex, cell_view) = texture(
        &device,
        cols,
        rows,
        cols * 2,
        DXGI_FORMAT_R16_UINT,
        zero_bytes,
    )?;
    drop(zeros);

    let atlas_cw = (cw * 3).max(24);
    let atlas_ch = (ch * 3).max(48);
    let atlas = glyph_atlas(atlas_cw as i32, atlas_ch as i32, &ramp_full)?;
    let atlas_w = atlas_cw * ramp_full.len() as u32;
    let (_atlas_tex, atlas_view) = texture(
        &device,
        atlas_w,
        atlas_ch,
        atlas_w,
        DXGI_FORMAT_R8_UNORM,
        &atlas,
    )?;
    drop(atlas);

    let constants = Constants {
        cell: [atlas_cw, atlas_ch],
        grid: [cols, rows],
        color,
        color_mode,
        screen: [width as f32, height as f32],
        max_ramp,
        brightness,
        sel_rect: [0.0; 4],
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
    let cbuffer = cbuffer.ok_or("no cbuffer")?;

    ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    ctx.VSSetShader(vs.as_ref(), None);
    ctx.PSSetShader(ps.as_ref(), None);
    ctx.PSSetConstantBuffers(0, Some(&[Some(cbuffer.clone())]));
    ctx.PSSetShaderResources(0, Some(&[Some(cell_view), Some(atlas_view)]));
    ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
        Width: width as f32,
        Height: height as f32,
        MaxDepth: 1.0,
        ..Default::default()
    }]));

    Ok((swap, device, ctx, target, cell_tex, cbuffer, constants))
}

unsafe fn run(
    mut stream: AscStream,
    color_override: Option<[f32; 3]>,
    opts: Arc<LiveOptions>,
    stop: &AtomicBool,
    manual_pause: &AtomicBool,
    mut ready: Option<&mut std::sync::mpsc::SyncSender<Result<(), String>>>,
) -> Result<(), Error> {
    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let (mut width, mut height) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
    let (cols, rows) = (stream.cols as u32, stream.rows as u32);
    let mut last_alpha = opts.alpha_byte();
    let mut last_brightness = opts.brightness_scale();
    let mut last_cover_pref = opts.keep_above_cover.load(Ordering::Relaxed);
    let (mut hwnd, mut cover) = desktop_window(width, height, last_cover_pref, last_alpha)?;
    let (mut swap, mut _device, mut ctx, mut target, mut cell_tex, mut cbuffer, mut constants) =
        create_d3d_pipeline(hwnd, width, height, cols, rows, stream.is_color, color_override, last_brightness)?;

    let mut screen = vec![0u16; (cols * rows) as usize];
    let delta_len = if stream.is_color { screen.len() * 2 } else { screen.len() };
    let mut delta = vec![0u8; delta_len];
    let mut next = Instant::now();
    let mut index: u32 = 0;
    let mut msg = MSG::default();
    let mut first_frame = true;
    let mut sel = SelectionTracker::new();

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

            let alpha_now = opts.alpha_byte();
            if alpha_now != last_alpha {
                last_alpha = alpha_now;
                apply_window_opacity(hwnd, alpha_now);
            }

            let cover_pref = opts.keep_above_cover.load(Ordering::Relaxed);
            let cover_pref_changed = cover_pref != last_cover_pref;
            if cover_pref_changed {
                last_cover_pref = cover_pref;
            }

            // Recover from Explorer restart, resolution change, or custom taskbar (cover) toggle.
            let (cur_w, cur_h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let cover_lost = cover.is_some_and(|c| !IsWindow(Some(c)).as_bool());
            let cover_appeared = cover_pref && cover.is_none() && has_desktop_cover();
            if !IsWindow(Some(hwnd)).as_bool() || cur_w != width || cur_h != height || cover_lost || cover_appeared || cover_pref_changed {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = DestroyWindow(hwnd);
                }
                std::thread::sleep(Duration::from_millis(400));
                width = cur_w;
                height = cur_h;
                if let Ok((new_hwnd, new_cover)) = desktop_window(width, height, cover_pref, last_alpha) {
                    hwnd = new_hwnd;
                    cover = new_cover;
                    if let Ok((s, d, c, t, ct, cb, cst)) = create_d3d_pipeline(
                        hwnd,
                        width,
                        height,
                        cols,
                        rows,
                        stream.is_color,
                        color_override,
                        last_brightness,
                    ) {
                        swap = s;
                        _device = d;
                        ctx = c;
                        target = t;
                        cell_tex = ct;
                        cbuffer = cb;
                        constants = cst;
                        first_frame = true;
                    }
                }
                next = Instant::now();
                continue;
            }

            if let Some(c) = cover {
                if IsWindow(Some(c)).as_bool() {
                    place_above_cover(hwnd, c, width, height);
                }
            }

            let policy = PausePolicy {
                on_battery: opts.pause_on_battery.load(Ordering::Relaxed),
                on_fullscreen: opts.pause_on_fullscreen.load(Ordering::Relaxed),
            };

            // Stop decoding and rendering completely when paused.
            if !first_frame && should_pause(policy, manual_pause) {
                std::thread::sleep(Duration::from_millis(500));
                next = Instant::now();
                continue;
            }

            let (sel_rect, sel_changed, dragging) = if opts.selection_box.load(Ordering::Relaxed) {
                sel.update(cover, hwnd)
            } else {
                let had = constants.sel_rect[2] > constants.sel_rect[0];
                ([0.0; 4], had, false)
            };
            let br_now = opts.brightness_scale();
            let br_changed = (br_now - last_brightness).abs() > 0.005;
            if sel_changed || br_changed {
                constants.sel_rect = sel_rect;
                constants.brightness = br_now;
                last_brightness = br_now;
                ctx.UpdateSubresource(&cbuffer, 0, None, (&constants as *const Constants).cast(), 0, 0);
            }

            if index == 0 {
                stream.rewind()?;
                screen.fill(0);
            }
            stream.read_next_delta(&mut delta)?;
            let changed = first_frame || sel_changed || br_changed || delta.iter().any(|&d| d != 0);
            if stream.is_color {
                for (cell, pair) in screen.iter_mut().zip(delta.chunks_exact(2)) {
                    *cell ^= u16::from_le_bytes([pair[0], pair[1]]);
                }
            } else {
                for (cell, &d) in screen.iter_mut().zip(&delta) {
                    *cell ^= d as u16;
                }
            }
            index = (index + 1) % stream.frame_count;

            if changed {
                ctx.UpdateSubresource(&cell_tex, 0, None, screen.as_ptr().cast(), cols * 2, 0);
                ctx.OMSetRenderTargets(Some(&[target.clone()]), None);
                ctx.Draw(3, 0);
                swap.Present(0, DXGI_PRESENT(0)).ok()?;
            }
            if first_frame {
                first_frame = false;
                trim_working_set();
                if let Some(tx) = ready.take() {
                    let _ = tx.send(Ok(()));
                }
            }

            let eff_fps = opts.effective_fps(stream.fps as f64);
            let step = if dragging {
                Duration::from_millis(16)
            } else {
                Duration::from_secs_f64(1.0 / eff_fps)
            };
            next += step;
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
