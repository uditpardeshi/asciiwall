//! Draws the ASCII movie behind the desktop icons with one D3D11 draw call per frame,
//! streaming frames from disk and recovering automatically from Explorer restarts, sleep,
//! and resolution changes.

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{s, w, BOOL, HRESULT, PCSTR};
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
    GetCurrentProcessId, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETSTATE, ABM_GETTASKBARPOS,
    ABS_AUTOHIDE, APPBARDATA,
};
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

pub const ANIM_DURATION_SECS: f32 = 3.4;

/// Minimizes all open normal windows and leaves them minimized so the desktop reveal is visible.
pub fn minimize_all_windows() {
    unsafe {
        if let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), None) {
            // WM_COMMAND 419 = Shell MIN_ALL (leaves desktop layers intact and windows minimized).
            let _ = SendMessageTimeoutW(
                tray,
                WM_COMMAND,
                WPARAM(419),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                500,
                None,
            );
        }
    }
}

pub const MAX_LOG_BYTES: u64 = 512 * 1024;

pub const DXGI_ERR_DEVICE_REMOVED: HRESULT = HRESULT(0x887A_0005u32 as i32);
pub const DXGI_ERR_DEVICE_RESET: HRESULT = HRESULT(0x887A_0007u32 as i32);

pub fn is_device_lost(hr: HRESULT) -> bool {
    hr == DXGI_ERR_DEVICE_REMOVED || hr == DXGI_ERR_DEVICE_RESET
}

/// Live decode/render path reported directly to the UI (zero fake metrics).
pub const PATH_IDLE: u8 = 0;
pub const PATH_HW_NV12: u8 = 1;
pub const PATH_SW_NV12: u8 = 2;
pub const PATH_RGB32: u8 = 3;
pub const PATH_ASCII: u8 = 4;
pub const PATH_STILL: u8 = 5;
pub const PATH_OPTIMIZING: u8 = 6;

static ACTIVE_PATH: AtomicU8 = AtomicU8::new(PATH_IDLE);

pub fn set_active_path(code: u8) {
    ACTIVE_PATH.store(code, Ordering::Relaxed);
}

pub fn active_path_label() -> &'static str {
    match ACTIVE_PATH.load(Ordering::Relaxed) {
        PATH_HW_NV12 => "HW NV12",
        PATH_SW_NV12 => "SW NV12",
        PATH_RGB32 => "SW RGB32",
        PATH_ASCII => "ASCII ASC2",
        PATH_STILL => "Static Image",
        PATH_OPTIMIZING => "Optimizing...",
        _ => "Idle",
    }
}

pub fn log_line(msg: &str) {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("asciiwall");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("asciiwall.log");
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_LOG_BYTES {
            let old = dir.join("asciiwall.log.old");
            let _ = std::fs::remove_file(&old);
            let _ = std::fs::rename(&path, &old);
        }
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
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
    float anim_t;
    float3 _anim_pad;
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

float3 evalCoarseAscii(float2 uv, float scale) {
    float2 vGrid = max(float2(grid) / scale, float2(12.0, 6.0));
    float2 g = uv * vGrid;
    float2 f = frac(g);
    float2 b0 = floor(g) / vGrid;
    float2 bStep = 1.0 / vGrid;

    // 4-tap block sample so giant letters preserve the real uploaded wallpaper detail.
    int2 c0 = clamp(int2((b0 + bStep * float2(0.25, 0.25)) * float2(grid)), int2(0, 0), int2(grid) - 1);
    int2 c1 = clamp(int2((b0 + bStep * float2(0.75, 0.25)) * float2(grid)), int2(0, 0), int2(grid) - 1);
    int2 c2 = clamp(int2((b0 + bStep * float2(0.25, 0.75)) * float2(grid)), int2(0, 0), int2(grid) - 1);
    int2 c3 = clamp(int2((b0 + bStep * float2(0.75, 0.75)) * float2(grid)), int2(0, 0), int2(grid) - 1);

    uint r0 = cells.Load(int3(c0, 0));
    uint r1 = cells.Load(int3(c1, 0));
    uint r2 = cells.Load(int3(c2, 0));
    uint r3 = cells.Load(int3(c3, 0));

    float chAvg = 0.25 * (float(r0 & 0xF) + float(r1 & 0xF) + float(r2 & 0xF) + float(r3 & 0xF));
    float chMax = max(max(float(r0 & 0xF), float(r1 & 0xF)), max(float(r2 & 0xF), float(r3 & 0xF)));
    uint glyph = clamp(uint(round(lerp(chAvg, chMax, 0.35))), 0u, uint(max_ramp));
    float h = float(glyph) / max_ramp;

    float3 col = color_mode == 1
        ? 0.25 * (unpackColor(r0) + unpackColor(r1) + unpackColor(r2) + unpackColor(r3))
        : color;
    float3 cleanCol = pow(max(col, 0.0001), 0.88);
    float a = smoothstep(0.06, 0.80, sampleGlyph(glyph, f));
    return cleanCol * (a * (0.35 + 0.95 * h) * 1.15 + 0.06 * h);
}

float3 evalFullAscii(float2 uv) {
    float2 g = uv * float2(grid);
    int2 c = clamp(int2(g), int2(0, 0), int2(grid) - 1);
    float2 f = frac(g);

    uint raw = cells.Load(int3(c, 0));
    uint ch = raw & 0xF;
    float h = float(ch) / max_ramp;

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

    float cellPx = screen.x / float(grid.x);
    // Smoothness factor ramps up on ultra-dense grids (8K/16K/32K where cellPx approaches 1-3 px)
    // to eliminate black dotted moire gaps while keeping distinct letters on lower presets.
    float ultra = saturate((4.4 - cellPx) / 2.8);
    float dense32k = saturate((2.6 - cellPx) / 1.4);

    uint glyph = ch;
    if (max_ramp > 10.0 && edgeMag > 0.34 && h > 0.08) {
        float ax = abs(gy);
        float ay = abs(gx);
        if (ay > ax * 2.2) {
            glyph = 16;
        } else if (ax > ay * 2.2) {
            glyph = 17;
        } else if (gx * gy > 0.0) {
            glyph = 18;
        } else {
            glyph = 19;
        }
    }

    // Soften high-frequency sharpening on 32K so single-cell noise doesn't sparkle as dots.
    float sharpAmt = lerp(0.40, 0.14, dense32k);
    float normAmt = lerp(2.4, 1.35, dense32k);
    float3 normal = normalize(float3((hL - hR) * normAmt, (hU - hD) * normAmt, 0.65));
    float avgN = 0.25 * (hL + hR + hU + hD);
    float hSharp = saturate(h + (h - avgN) * sharpAmt);

    float3 keyDir = normalize(float3(-0.40, -0.50, 0.77));
    float3 halfVec = normalize(keyDir + float3(0.0, 0.0, 1.0));
    float diff = saturate(dot(normal, keyDir));
    float spec = pow(saturate(dot(normal, halfVec)), 18.0) * hSharp;

    float a = sampleGlyph(glyph, f);
    a = smoothstep(lerp(0.05, 0.0, ultra), lerp(0.82, 0.65, ultra), a);

    // Bilinearly blend neighboring cell colors on ultra-dense grids to remove pixel checkerboard dots.
    float3 baseCol;
    if (color_mode == 1) {
        float3 colC = unpackColor(raw);
        if (ultra > 0.01) {
            float2 bf = g - 0.5;
            int2 p0 = clamp(int2(floor(bf)), int2(0, 0), int2(grid) - 1);
            int2 p1 = min(p0 + 1, int2(grid) - 1);
            float2 w = frac(bf);
            float3 c00 = unpackColor(cells.Load(int3(p0.x, p0.y, 0)));
            float3 c10 = unpackColor(cells.Load(int3(p1.x, p0.y, 0)));
            float3 c01 = unpackColor(cells.Load(int3(p0.x, p1.y, 0)));
            float3 c11 = unpackColor(cells.Load(int3(p1.x, p1.y, 0)));
            float3 colSmooth = lerp(lerp(c00, c10, w.x), lerp(c01, c11, w.x), w.y);
            baseCol = lerp(colC, colSmooth, ultra * 0.85);
        } else {
            baseCol = colC;
        }
    } else {
        baseCol = color;
    }
    float3 cleanCol = pow(max(baseCol, 0.0001), 0.90);

    // Continuous luminous base fill prevents black holes between sub-pixel glyphs at 16K/32K
    // while keeping crisp etched ASCII stroke texture & directional edge highlights on top.
    float hSmooth = lerp(hSharp, 0.65 * hSharp + 0.35 * avgN, dense32k);
    float fillStrength = lerp(0.08, 0.86, ultra);
    float fill = fillStrength * (0.28 + 0.72 * hSmooth);
    float glyphWeight = lerp(1.18, 0.34, dense32k);
    float shade = lerp(0.64 + 0.60 * diff, 0.82 + 0.32 * diff, dense32k);
    float specAmt = lerp(0.48, 0.22, dense32k);
    float3 litCol = lerp(cleanCol, float3(1.0, 1.0, 1.0), spec * lerp(0.42, 0.20, dense32k));

    float edgeBoost = lerp(1.0, 1.0 + saturate(edgeMag) * 0.28, dense32k);
    float3 asciiRgb = litCol * (a * shade * glyphWeight + spec * a * specAmt) + cleanCol * fill;
    return asciiRgb * edgeBoost * brightness;
}

float4 ps(float4 p : SV_Position) : SV_Target {
    float2 uv = p.xy / screen;
    float3 rgb;
    if (anim_t < 0.999) {
        // Gentle ease-in-out curve for a slower, butter-smooth coarse-to-fine reveal.
        float t = saturate(anim_t);
        float eased = t < 0.5 ? 2.0 * t * t : 1.0 - pow(-2.0 * t + 2.0, 2.0) * 0.5;
        float maxScale = clamp(float(grid.x) / 36.0, 2.0, 24.0);
        float level = lerp(log2(maxScale), 0.0, eased);
        float s0 = exp2(floor(level));
        float s1 = exp2(ceil(level));
        float blend = smoothstep(0.12, 0.88, frac(level));
        float3 coarseCol = lerp(evalCoarseAscii(uv, s0), evalCoarseAscii(uv, s1), blend) * brightness;
        float settle = smoothstep(0.70, 1.0, t);
        rgb = settle > 0.001 ? lerp(coarseCol, evalFullAscii(uv), settle) : coarseCol;
    } else {
        rgb = evalFullAscii(uv);
    }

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
        WM_NCHITTEST => LRESULT(-1), // HTTRANSPARENT: pass mouse hover/clicks/taskbar edge reveals through
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATEANDEAT as isize),
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}

unsafe fn is_shell_class(cls: &str) -> bool {
    matches!(
        cls,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
    )
}

pub unsafe fn desktop_icons_visible() -> bool {
    if let Ok(prog) = FindWindowW(w!("Progman"), None) {
        if let Ok(defv) = FindWindowExW(Some(prog), None, w!("SHELLDLL_DefView"), None) {
            if let Ok(lv) = FindWindowExW(Some(defv), None, w!("SysListView32"), None) {
                return IsWindowVisible(lv).as_bool();
            }
        }
    }
    false
}

/// Generically finds any non-topmost full-monitor desktop backdrop window sitting immediately
/// above Progman so third-party desktop shells work automatically with no hardcoded names.
/// Skips when native Windows desktop icons are visible so icons are never covered.
unsafe fn find_shell_backdrop() -> Option<HWND> {
    if desktop_icons_visible() {
        return None;
    }
    let progman = FindWindowW(w!("Progman"), None).ok()?;
    let sw = GetSystemMetrics(SM_CXSCREEN);
    let sh = GetSystemMetrics(SM_CYSCREEN);
    let my_pid = GetCurrentProcessId();
    let mut name = [0u16; 64];
    let mut cur = GetWindow(progman, GW_HWNDPREV).ok();
    let mut steps = 0;
    while let Some(h) = cur {
        steps += 1;
        if steps > 16 || h.is_invalid() {
            break;
        }
        if IsWindowVisible(h).as_bool() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != my_pid {
                let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
                let mut r = RECT::default();
                if (ex & WS_EX_TOPMOST.0) == 0
                    && (ex & WS_EX_TOOLWINDOW.0) != 0
                    && GetWindowRect(h, &mut r).is_ok()
                    && (r.right - r.left) >= sw - 8
                    && (r.bottom - r.top) >= sh - 8
                {
                    let len = GetClassNameW(h, &mut name) as usize;
                    let cls = String::from_utf16_lossy(&name[..len]);
                    if !is_shell_class(&cls) {
                        return Some(h);
                    }
                }
            }
        }
        cur = GetWindow(h, GW_HWNDPREV).ok();
    }
    None
}

pub unsafe fn has_shell_backdrop() -> bool {
    find_shell_backdrop().is_some()
}

/// Computes a safe overlay rect that never equals the exact full screen `(0, 0, sw, sh)`,
/// preventing Windows Shell from suppressing auto-hide taskbar hover reveals.
pub unsafe fn compute_safe_overlay_rect(backdrop: Option<HWND>, sw: i32, sh: i32) -> RECT {
    let mut rc = RECT { left: 0, top: 0, right: sw, bottom: sh };
    if let Some(b) = backdrop {
        let mut br = RECT::default();
        if GetWindowRect(b, &mut br).is_ok() && br.right > br.left && br.bottom > br.top {
            rc.left = br.left.max(0);
            rc.top = br.top.max(0);
            rc.right = br.right.min(sw);
            rc.bottom = br.bottom.min(sh);
        }
    }

    // Reserve a thin hover strip on the taskbar edge when auto-hide is enabled.
    let mut abd = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    let state = SHAppBarMessage(ABM_GETSTATE, &mut abd);
    let auto_hide = (state & ABS_AUTOHIDE as usize) != 0;
    let margin = if auto_hide { 2 } else { 1 };

    let mut pos = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    if SHAppBarMessage(ABM_GETTASKBARPOS, &mut pos) != 0 {
        match pos.uEdge {
            ABE_LEFT => rc.left = rc.left.max(margin),
            ABE_TOP => rc.top = rc.top.max(margin),
            ABE_RIGHT => rc.right = rc.right.min(sw - margin),
            ABE_BOTTOM => rc.bottom = rc.bottom.min(sh - margin),
            _ => rc.bottom = rc.bottom.min(sh - margin),
        }
    }

    // Guarantee we never match exact full monitor bounds even for custom auto-hide taskbars.
    if rc.left <= 0 && rc.top <= 0 && rc.right >= sw && rc.bottom >= sh {
        rc.bottom = sh - 1;
    }
    rc
}

/// Caches safe overlay geometry so `SHAppBarMessage` (synchronous Explorer IPC) runs at most
/// every 2 seconds instead of 24-60 times per second, preventing Explorer-induced hangs.
pub struct BackdropCache {
    want: RECT,
    rect_checked: Option<Instant>,
    z_checked: Option<Instant>,
    last_size: (i32, i32),
}

impl BackdropCache {
    pub fn new() -> Self {
        Self {
            want: RECT::default(),
            rect_checked: None,
            z_checked: None,
            last_size: (0, 0),
        }
    }

    pub unsafe fn sync(&mut self, hwnd: HWND, backdrop: HWND, sw: i32, sh: i32) {
        let now = Instant::now();
        let need_rect = self.last_size != (sw, sh)
            || self
                .rect_checked
                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2));
        if need_rect {
            self.want = compute_safe_overlay_rect(Some(backdrop), sw, sh);
            self.rect_checked = Some(now);
            self.last_size = (sw, sh);
        }
        let need_z = self
            .z_checked
            .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(250));
        if !need_rect && !need_z {
            return;
        }
        self.z_checked = Some(now);
        let mut cur = RECT::default();
        let size_changed = GetWindowRect(hwnd, &mut cur).is_ok() && cur != self.want;
        let prev = GetWindow(backdrop, GW_HWNDPREV).unwrap_or(HWND_BOTTOM);
        let z_changed = prev != hwnd;
        if !size_changed && !z_changed {
            return;
        }
        let insert_after = if prev.is_invalid() { HWND_BOTTOM } else { prev };
        let mut flags = SWP_NOACTIVATE;
        if !size_changed {
            flags |= SWP_NOMOVE | SWP_NOSIZE;
        }
        if !z_changed {
            flags |= SWP_NOZORDER;
        }
        let _ = SetWindowPos(
            hwnd,
            Some(insert_after),
            self.want.left,
            self.want.top,
            self.want.right - self.want.left,
            self.want.bottom - self.want.top,
            flags,
        );
    }
}

/// Keeps a native `Progman` child wallpaper strictly between `SHELLDLL_DefView` (above)
/// and every `WorkerW` static-wallpaper sibling (below) on Windows 11 24H2/25H2/26H2.
/// Instant in-process/kernel z-order check with zero Explorer IPC.
pub unsafe fn sync_native_desktop_zorder(hwnd: HWND) {
    let Ok(parent) = GetParent(hwnd) else { return };
    if parent.is_invalid() {
        return;
    }
    let Ok(progman) = FindWindowW(w!("Progman"), None) else { return };
    if parent != progman {
        return;
    }
    let Ok(icons) = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None) else {
        return;
    };
    let next_below_icons = GetWindow(icons, GW_HWNDNEXT).unwrap_or_default();
    if next_below_icons != hwnd {
        let _ = SetWindowPos(
            hwnd,
            Some(icons),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
    // Push every WorkerW child of Progman strictly below our live wallpaper layer.
    let mut prev: Option<HWND> = None;
    for _ in 0..8 {
        match FindWindowExW(Some(progman), prev, w!("WorkerW"), None) {
            Ok(w) if !w.is_invalid() => {
                if GetWindow(hwnd, GW_HWNDNEXT).unwrap_or_default() != w {
                    let _ = SetWindowPos(
                        w,
                        Some(hwnd),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                prev = Some(w);
            }
            _ => break,
        }
    }
}

/// Logs the child z-order inside `Progman` (top to bottom) for diagnostics on new Windows builds.
unsafe fn log_progman_children(progman: HWND, our_hwnd: HWND) {
    let mut parts: Vec<String> = Vec::new();
    let mut name = [0u16; 64];
    let mut cur = GetWindow(progman, GW_CHILD).ok();
    for _ in 0..12 {
        let Some(h) = cur else { break };
        if h.is_invalid() {
            break;
        }
        let len = GetClassNameW(h, &mut name) as usize;
        let cls = String::from_utf16_lossy(&name[..len]);
        let vis = u8::from(IsWindowVisible(h).as_bool());
        let tag = if h == our_hwnd { "*" } else { "" };
        parts.push(format!("{tag}{cls}({:?},v={vis})", h.0));
        cur = GetWindow(h, GW_HWNDNEXT).ok();
    }
    log_line(&format!("progman z-order (top->bot): {}", parts.join(" > ")));
}

/// Reveals the wallpaper window only after its first frame is rendered so DWM can never
/// ghost a newly created blank window during D3D11/Media Foundation initialization.
pub unsafe fn show_wallpaper_window(hwnd: HWND, backdrop: Option<HWND>, sw: i32, sh: i32) {
    if let Some(b) = backdrop {
        if IsWindow(Some(b)).as_bool() {
            sync_backdrop_overlay(hwnd, b, sw, sh);
        }
    } else {
        sync_native_desktop_zorder(hwnd);
    }
    let _ = ShowWindow(hwnd, SW_SHOWNA);
}

/// Keeps the overlay immediately above `backdrop` (strictly below apps/taskbars)
/// and adapts its bounds automatically if the taskbar edge or auto-hide state changes.
pub unsafe fn sync_backdrop_overlay(hwnd: HWND, backdrop: HWND, sw: i32, sh: i32) {
    let want = compute_safe_overlay_rect(Some(backdrop), sw, sh);
    let mut cur = RECT::default();
    let size_changed = GetWindowRect(hwnd, &mut cur).is_ok() && cur != want;
    let prev = GetWindow(backdrop, GW_HWNDPREV).unwrap_or(HWND_BOTTOM);
    let z_changed = prev != hwnd;
    if !size_changed && !z_changed {
        return;
    }
    let insert_after = if prev.is_invalid() { HWND_BOTTOM } else { prev };
    let mut flags = SWP_NOACTIVATE;
    if !size_changed {
        flags |= SWP_NOMOVE | SWP_NOSIZE;
    }
    if !z_changed {
        flags |= SWP_NOZORDER;
    }
    let _ = SetWindowPos(
        hwnd,
        Some(insert_after),
        want.left,
        want.top,
        want.right - want.left,
        want.bottom - want.top,
        flags,
    );
}

unsafe extern "system" fn find_icons(top: HWND, out: LPARAM) -> BOOL {
    if FindWindowExW(Some(top), None, w!("SHELLDLL_DefView"), None).is_ok() {
        if let Ok(worker) = FindWindowExW(None, Some(top), w!("WorkerW"), None) {
            *(out.0 as *mut HWND) = worker;
        }
    }
    true.into()
}

/// Creates a wallpaper window behind desktop icons (native Progman/WorkerW child),
/// or automatically adapts directly above a non-topmost shell backdrop when present.
pub unsafe fn desktop_window(
    width: i32,
    height: i32,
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

    if let Some(backdrop) = find_shell_backdrop() {
        let rc = compute_safe_overlay_rect(Some(backdrop), width, height);
        // No cross-process owner (avoids coupling message queue / DWM ghosting to third-party shells),
        // and created hidden until frame 1 is presented so DWM never ghosts the window during setup.
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            w!("asciiwall"),
            w!("asciiwall"),
            WS_POPUP,
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            None,
            None,
            Some(instance),
            None,
        )?;
        SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA)?;
        sync_backdrop_overlay(hwnd, backdrop, width, height);
        log_line(&format!(
            "desktop_window (above backdrop={:?}): hwnd={:?} rect=({},{},{},{})",
            backdrop.0, hwnd.0, rc.left, rc.top, rc.right, rc.bottom
        ));
        return Ok((hwnd, Some(backdrop)));
    }

    let progman = FindWindowW(w!("Progman"), None)?;
    let _ = SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, None);

    let icons = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None).ok();
    let child_worker = FindWindowExW(Some(progman), None, w!("WorkerW"), None).ok();
    let (parent, use_layered) = match (icons, child_worker) {
        // Windows 11 24H2/25H2/26H2: SHELLDLL_DefView and WorkerW are siblings under Progman.
        // Always parent directly to Progman and sit BETWEEN SHELLDLL_DefView (above) and WorkerW (below).
        (Some(_), _) => (progman, true),
        (None, Some(w)) => (w, true),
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

    // With DXGI_SWAP_EFFECT_FLIP_DISCARD, an opaque Progman child composites directly
    // without WS_EX_LAYERED (avoids 26H2 layered+D3D11 conflicts and saves 8-32 MB DWM surface).
    // WS_EX_LAYERED + LWA_ALPHA is still applied whenever opacity < 100%.
    let use_lwa = alpha < 255;
    let ex_style = if use_lwa { WS_EX_LAYERED } else { WINDOW_EX_STYLE(0) };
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
    if use_lwa {
        SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA)?;
    }
    let _ = use_layered;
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
    if parent == progman {
        sync_native_desktop_zorder(hwnd);
        log_progman_children(progman, hwnd);
    }

    log_line(&format!(
        "desktop_window: progman={:?} icons={:?} child_worker={:?} parent={:?} hwnd={:?} size={}x{} layered={}",
        progman.0,
        icons.map(|h| h.0),
        child_worker.map(|h| h.0),
        parent.0,
        hwnd.0,
        width,
        height,
        use_lwa
    ));
    Ok((hwnd, None))
}

pub unsafe fn glyph_atlas(cw: i32, ch: i32, ramp: &str) -> Result<Vec<u8>, Error> {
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

/// True when playback should pause (battery or maximized/fullscreen foreground app).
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
    let mut pid = 0u32;
    GetWindowThreadProcessId(fg, Some(&mut pid));
    if pid == GetCurrentProcessId() {
        return false;
    }
    let ex = GetWindowLongPtrW(fg, GWL_EXSTYLE) as u32;
    if (ex & WS_EX_TOOLWINDOW.0) != 0 && (ex & WS_EX_TOPMOST.0) == 0 {
        return false;
    }
    let mut name = [0u16; 64];
    let len = GetClassNameW(fg, &mut name) as usize;
    let class = String::from_utf16_lossy(&name[..len]);
    if is_shell_class(&class) {
        return false;
    }
    if IsZoomed(fg).as_bool() {
        return true;
    }
    // Check coverage against the monitor the foreground window actually sits on (multi-monitor safe).
    let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut r = RECT::default();
    if GetMonitorInfoW(mon, &mut mi).as_bool() && GetWindowRect(fg, &mut r).is_ok() {
        let mr = mi.rcMonitor;
        return r.left <= mr.left && r.top <= mr.top && r.right >= mr.right && r.bottom >= mr.bottom;
    }
    false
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
    unsafe { run(stream, None, opts, false, &stop, &paused, None) }
}

pub fn spawn(
    path: String,
    color_override: Option<[f32; 3]>,
    opts: Arc<LiveOptions>,
    animate: bool,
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
            run(stream, color_override, opts, animate, &stop_clone, &paused_clone, ready.as_mut())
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
    anim_t: f32,
    _anim_pad: [f32; 3],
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
    initial_anim_t: f32,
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
        BufferCount: 2,
        OutputWindow: hwnd,
        Windowed: true.into(),
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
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
        anim_t: initial_anim_t,
        _anim_pad: [0.0; 3],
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
    animate: bool,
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
    let mut last_icons_vis = desktop_icons_visible();
    let mut anim_start: Option<Instant> = None;
    let initial_anim_t = if animate { 0.0 } else { 1.0 };
    let (mut hwnd, mut backdrop) = desktop_window(width, height, last_alpha)?;
    let (mut swap, mut _device, mut ctx, mut target, mut cell_tex, mut cbuffer, mut constants) =
        create_d3d_pipeline(hwnd, width, height, cols, rows, stream.is_color, color_override, last_brightness, initial_anim_t)?;

    let mut screen = vec![0u16; (cols * rows) as usize];
    let delta_len = if stream.is_color { screen.len() * 2 } else { screen.len() };
    let mut delta = vec![0u8; delta_len];
    let mut next = Instant::now();
    let mut index: u32 = 0;
    let mut msg = MSG::default();
    let mut first_frame = true;
    let mut last_shell_check = Instant::now();
    let mut backdrop_cache = BackdropCache::new();
    let mut sel = SelectionTracker::new();
    let mut device_lost = false;
    set_active_path(PATH_ASCII);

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

            // Throttle cross-process shell/display checks to once per second so Explorer is never spammed.
            if device_lost || last_shell_check.elapsed() >= Duration::from_secs(1) {
                last_shell_check = Instant::now();
                let (cur_w, cur_h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
                let icons_vis = desktop_icons_visible();
                let icons_changed = icons_vis != last_icons_vis;
                if icons_changed {
                    last_icons_vis = icons_vis;
                }
                let backdrop_lost = backdrop.is_some_and(|b| !IsWindow(Some(b)).as_bool());
                let backdrop_appeared = backdrop.is_none() && has_shell_backdrop();
                if device_lost || !IsWindow(Some(hwnd)).as_bool() || cur_w != width || cur_h != height || backdrop_lost || backdrop_appeared || icons_changed {
                    if device_lost {
                        log_line("ascii: D3D11 device lost, recreating pipeline");
                        device_lost = false;
                    }
                    if IsWindow(Some(hwnd)).as_bool() {
                        let _ = DestroyWindow(hwnd);
                    }
                    std::thread::sleep(Duration::from_millis(400));
                    width = cur_w;
                    height = cur_h;
                    if let Ok((new_hwnd, new_backdrop)) = desktop_window(width, height, last_alpha) {
                        hwnd = new_hwnd;
                        backdrop = new_backdrop;
                        backdrop_cache = BackdropCache::new();
                        if let Ok((s, d, c, t, ct, cb, cst)) = create_d3d_pipeline(
                            hwnd,
                            width,
                            height,
                            cols,
                            rows,
                            stream.is_color,
                            color_override,
                            last_brightness,
                            constants.anim_t,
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
            }

            if let Some(b) = backdrop {
                if IsWindow(Some(b)).as_bool() {
                    backdrop_cache.sync(hwnd, b, width, height);
                }
            } else if last_shell_check.elapsed() >= Duration::from_millis(800) {
                sync_native_desktop_zorder(hwnd);
            }

            let anim_t = match anim_start {
                Some(t0) => (t0.elapsed().as_secs_f32() / ANIM_DURATION_SECS).min(1.0),
                None => if animate { 0.0 } else { 1.0 },
            };
            let animating = anim_t < 1.0;

            let policy = PausePolicy {
                on_battery: opts.pause_on_battery.load(Ordering::Relaxed),
                on_fullscreen: opts.pause_on_fullscreen.load(Ordering::Relaxed),
            };

            // Stop decoding and rendering completely when paused (never interrupt active reveal).
            if !first_frame && !animating && should_pause(policy, manual_pause) {
                std::thread::sleep(Duration::from_millis(500));
                next = Instant::now();
                continue;
            }

            let (sel_rect, sel_changed, dragging) = if opts.selection_box.load(Ordering::Relaxed) {
                sel.update(backdrop, hwnd)
            } else {
                let had = constants.sel_rect[2] > constants.sel_rect[0];
                ([0.0; 4], had, false)
            };
            let br_now = opts.brightness_scale();
            let br_changed = (br_now - last_brightness).abs() > 0.005;
            let anim_changed = (anim_t - constants.anim_t).abs() > 0.001 || (anim_t >= 1.0 && constants.anim_t < 1.0);
            if sel_changed || br_changed || anim_changed {
                constants.sel_rect = sel_rect;
                constants.brightness = br_now;
                constants.anim_t = anim_t;
                last_brightness = br_now;
                ctx.UpdateSubresource(&cbuffer, 0, None, (&constants as *const Constants).cast(), 0, 0);
            }

            if index == 0 {
                stream.rewind()?;
                screen.fill(0);
            }
            stream.read_next_delta(&mut delta)?;
            let changed = first_frame || sel_changed || br_changed || anim_changed || delta.iter().any(|&d| d != 0);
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
                let phr = swap.Present(0, DXGI_PRESENT(0));
                if is_device_lost(phr) {
                    device_lost = true;
                    continue;
                }
            }
            if first_frame {
                first_frame = false;
                show_wallpaper_window(hwnd, backdrop, width, height);
                if animate && anim_start.is_none() {
                    anim_start = Some(Instant::now());
                }
                if let Some(tx) = ready.take() {
                    let _ = tx.send(Ok(()));
                }
            }

            let eff_fps = opts.effective_fps(stream.fps as f64);
            let step = if animating || dragging {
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

    set_active_path(PATH_IDLE);
    drop(target);
    drop(cell_tex);
    drop(cbuffer);
    drop(ctx);
    drop(swap);
    drop(_device);
    if IsWindow(Some(hwnd)).as_bool() {
        let _ = DestroyWindow(hwnd);
    }
    result
}
