//! Apple-inspired dark native Win32 UI (v2.0.0):
//! - WCAG AA (>= 4.5:1) semantic dark color tokens
//! - Resizable layout with drag-and-drop, hover states, and keyboard focus rings
//! - Background-decoded preview thumbnail card + real live telemetry (Commit MB, CPU%, path)
//! - Multi-DPI (`GetDpiForWindow`) rounded floating dropdown popups with monitor clamping
//! - Compact 4-tab Settings window (General / Playback / Storage / About) fitting 768p @ 150% DPI
//! - Zero fake working-set trimming, lazy autostart, single-instance guard, and tray icon

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, DRAWITEMSTRUCT, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
    ODS_DISABLED, ODS_FOCUS, ODS_SELECTED,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DELETE, VK_DOWN,
    VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{
    asc_cache_for, cache_stats, cleanup_orphaned_parts, clear_screen_cache, data_dir, load_config,
    load_library, save_config, save_library, screen_opt_cache_for, set_windows_autostart,
    AppConfig, LibraryItem, LiveOptions, VideoProfile, WallpaperMode,
};
use crate::direct;
use crate::pack::{self, ffmpeg_available, Error};
use crate::play::{self, active_path_label, set_active_path, PlayHandle, PATH_OPTIMIZING, PATH_STILL};
use crate::updater::{self, UpdateInfo};

// --- Control IDs ---
const ID_LIST: isize = 101;
const ID_ADD_BTN: isize = 102;
const ID_REMOVE_BTN: isize = 103;
const ID_MODE_BTN: isize = 104;
const ID_PRESET_BTN: isize = 105;
const ID_COLOR_BTN: isize = 106;
const ID_APPLY_BTN: isize = 107;
const ID_PAUSE_BTN: isize = 108;
const ID_STOP_BTN: isize = 109;
const ID_CANCEL_BTN: isize = 110;
const ID_SETTINGS_BTN: isize = 111;
const ID_PROGRESS: isize = 112;
const ID_STATUS: isize = 113;
const ID_PREVIEW_LBL: isize = 114;
const ID_PREVIEW_SUB: isize = 115;
const ID_MODE_LBL: isize = 116;
const ID_PRESET_LBL: isize = 117;
const ID_COLOR_LBL: isize = 118;
const ID_LIB_LBL: isize = 119;
const ID_PREVIEW_CARD: isize = 120;
const ID_TELEMETRY: isize = 121;
const ID_PROFILE_BTN: isize = 122;

const ID_TRAY_OPEN: usize = 201;
const ID_TRAY_PAUSE: usize = 202;
const ID_TRAY_STOP: usize = 203;
const ID_TRAY_EXIT: usize = 204;

// Settings dialog IDs
const ID_SET_TAB_GEN: isize = 300;
const ID_SET_TAB_PLAY: isize = 301;
const ID_SET_TAB_STORE: isize = 302;
const ID_SET_TAB_ABOUT: isize = 303;
const ID_SET_AUTOSTART: isize = 310;
const ID_SET_RESTORE: isize = 311;
const ID_SET_BATTERY: isize = 312;
const ID_SET_FULLSCREEN: isize = 313;
const ID_SET_CHECK_UPDATES: isize = 314;
const ID_SET_DEF_MODE: isize = 320;
const ID_SET_DEF_PROFILE: isize = 321;
const ID_SET_BRIGHTNESS: isize = 322;
const ID_SET_OPACITY: isize = 323;
const ID_SET_FPS_CAP: isize = 324;
const ID_SET_APPLY_ANIM: isize = 325;
const ID_SET_SELBOX: isize = 326;
const ID_SET_CLEAR_CACHE: isize = 330;
const ID_SET_LOGS: isize = 331;
const ID_SET_UPDATE_NOW: isize = 340;
const ID_SET_GITHUB: isize = 341;
const ID_SET_CANCEL: isize = 350;
const ID_SET_SAVE: isize = 351;
const ID_SET_INFO_STATIC: isize = 360;

const WM_PACK_PROGRESS: u32 = WM_APP + 1;
const WM_PACK_DONE: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 3;
const WM_DROPDOWN_PICK: u32 = WM_APP + 4;
const WM_THUMB_READY: u32 = WM_APP + 5;
const WM_SHOW_EXISTING: u32 = WM_APP + 10;
const WM_UPDATE_CHECK_DONE: u32 = WM_APP + 11;
const WM_UPDATE_INSTALL_DONE: u32 = WM_APP + 12;
const WM_OPT_DONE: u32 = WM_APP + 13;

const TIMER_TELEMETRY: usize = 1;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const WM_DROPFILES_MSG: u32 = 0x0233;
const GITHUB_URL: &str = "https://github.com/uditpardeshi/asciiwall";

// --- Semantic dark tokens (COLORREF = 0x00BBGGRR, all pairs verified >= 4.5:1 WCAG AA) ---
const CLR_BG: u32 = 0x001E_1C1C;          // #1C1C1E window surface
const CLR_SIDEBAR: u32 = 0x0025_2222;     // #222225 sidebar surface
const CLR_CARD: u32 = 0x002E_2C2C;        // #2C2C2E grouped card / dropdown
const CLR_BTN: u32 = 0x003C_3A3C;         // #3A3A3C secondary button
const CLR_BTN_HOVER: u32 = 0x004A_4848;   // #48484A hover / inactive toggle track
const CLR_ACCENT: u32 = 0x00E6_6F00;      // #006FE6 primary button (4.75:1 w/ #FFFFFF)
const CLR_ACCENT_HOV: u32 = 0x00DF_7409;  // #0974DF hover accent (4.59:1 w/ #FFFFFF)
const CLR_ACCENT_PRS: u32 = 0x00C4_5D00;  // #005DC4 pressed accent (6.24:1 w/ #FFFFFF)
const CLR_ACCENT_TXT: u32 = 0x00FF_A34D;  // #4DA3FF focus ring & link text (5.31-6.48:1)
const CLR_TEXT: u32 = 0x00F7_F5F5;        // #F5F5F7 primary label (15.63:1)
const CLR_MUTED: u32 = 0x00B2_ABA8;       // #A8ABB2 secondary label (4.94-7.40:1)
const CLR_DIS_TXT: u32 = 0x00AB_A39F;     // #9FA3AB disabled text on card (5.51:1)
const CLR_OK: u32 = 0x0058_D130;          // #30D158 positive status (6.89:1)
const CLR_WARN: u32 = 0x000A_D6FF;        // #FFD60A caution status (9.87:1)
const CLR_BORDER: u32 = 0x003A_3838;      // #38383A hairline divider
const CLR_POPUP_BDR: u32 = 0x0056_5252;   // #525256 popup border
const CLR_WHITE: u32 = 0x00FF_FFFF;

const MODE_LABELS: [&str; 2] = ["Original", "ASCII"];

// Honest grid-size preset labels (no exaggerated "4K/8K/16K/32K-Like" marketing claims).
const PRESETS: [(&str, u16, u16, u16); 7] = [
    ("Standard (320×90 @ 20 fps)", 320, 90, 20),
    ("Detailed (480×135 @ 24 fps)", 480, 135, 24),
    ("Dense (640×180 @ 24 fps)", 640, 180, 24),
    ("Ultra (960×270 @ 24 fps)", 960, 270, 24),
    ("Balanced (240×67 @ 15 fps)", 240, 67, 15),
    ("Smooth (240×67 @ 30 fps)", 240, 67, 30),
    ("Low CPU (160×45 @ 12 fps)", 160, 45, 12),
];

const COLORS: [(&str, Option<[f32; 3]>); 5] = [
    ("Original Video Colors (3D)", None),
    ("Matrix Green", Some([0.0, 1.0, 0.4])),
    ("Amber", Some([1.0, 0.72, 0.0])),
    ("Cyan", Some([0.0, 0.9, 1.0])),
    ("Classic White", Some([0.95, 0.95, 0.95])),
];

const BRIGHTNESS_OPTS: [(&str, u8); 5] = [
    ("60%", 60),
    ("80%", 80),
    ("100% (Normal)", 100),
    ("120%", 120),
    ("140%", 140),
];

const OPACITY_OPTS: [(&str, u8); 4] = [
    ("50%", 50),
    ("70%", 70),
    ("85%", 85),
    ("100% (Solid)", 100),
];

const FPS_CAP_OPTS: [(&str, u16); 5] = [
    ("Native (Unlimited)", 0),
    ("15 fps (Battery Saver)", 15),
    ("24 fps (Cinema)", 24),
    ("30 fps (Balanced)", 30),
    ("60 fps (Smooth)", 60),
];

// --- Win32 FFI helpers (avoids adding Cargo feature churn) ---
#[repr(C)]
struct ProcessMemoryCountersEx {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

#[link(name = "kernel32")]
extern "system" {
    fn K32GetProcessMemoryInfo(
        process: HANDLE,
        ppsmemcounters: *mut ProcessMemoryCountersEx,
        cb: u32,
    ) -> i32;
    fn GetSystemTimes(
        idle: *mut FILETIME,
        kernel: *mut FILETIME,
        user: *mut FILETIME,
    ) -> i32;
    fn CreateMutexW(
        lp_mutex_attributes: *const std::ffi::c_void,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> HANDLE;
}

#[link(name = "shell32")]
extern "system" {
    fn DragAcceptFiles(hwnd: HWND, f_accept: i32);
    fn DragQueryFileW(hdrop: isize, i_file: u32, lpsz_file: *mut u16, cch: u32) -> u32;
    fn DragFinish(hdrop: isize);
}

#[link(name = "comctl32")]
extern "system" {
    fn SetWindowSubclass(
        hwnd: HWND,
        pfn: Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM, usize, usize) -> LRESULT>,
        u_id: usize,
        dw_ref: usize,
    ) -> i32;
    fn DefSubclassProc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
}

unsafe fn ft_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

unsafe fn commit_mb() -> f64 {
    let mut pmc = ProcessMemoryCountersEx {
        cb: size_of::<ProcessMemoryCountersEx>() as u32,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
        private_usage: 0,
    };
    if K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) != 0 {
        (pmc.private_usage as f64) / (1024.0 * 1024.0)
    } else {
        0.0
    }
}

struct CpuSampler {
    last_proc: u64,
    last_sys: u64,
}

impl CpuSampler {
    unsafe fn new() -> Self {
        let (p, s) = Self::sample_raw();
        Self { last_proc: p, last_sys: s }
    }

    unsafe fn sample_raw() -> (u64, u64) {
        let (mut c, mut e, mut pk, mut pu) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let (mut si, mut sk, mut su) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut pk, &mut pu);
        let _ = GetSystemTimes(&mut si, &mut sk, &mut su);
        (ft_u64(pk) + ft_u64(pu), ft_u64(sk) + ft_u64(su))
    }

    unsafe fn next_pct(&mut self) -> f64 {
        let (p, s) = Self::sample_raw();
        let dp = p.saturating_sub(self.last_proc);
        let ds = s.saturating_sub(self.last_sys);
        self.last_proc = p;
        self.last_sys = s;
        if ds == 0 {
            0.0
        } else {
            ((dp as f64) * 100.0 / (ds as f64)).clamp(0.0, 100.0)
        }
    }
}

unsafe fn dpi_for(hwnd: HWND) -> i32 {
    let d = if !hwnd.is_invalid() {
        GetDpiForWindow(hwnd)
    } else {
        GetDpiForSystem()
    };
    if d == 0 { 96 } else { d as i32 }
}

unsafe fn create_bgra_bitmap(w: u32, h: u32, bgra: &[u8]) -> HBITMAP {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let dc = CreateCompatibleDC(None);
    let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
    let _ = DeleteDC(dc);
    if let Ok(hbm) = bmp {
        if !bits.is_null() {
            let n = (w * h * 4) as usize;
            if bgra.len() >= n {
                std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, n);
            }
        }
        return hbm;
    }
    HBITMAP::default()
}

struct PackResult {
    item_idx: usize,
    outcome: Result<PathBuf, String>,
}

struct ThumbResult {
    path: PathBuf,
    info: Option<(u32, u32, f64, u64)>,
    thumb: Option<(u32, u32, Vec<u8>)>,
}

struct PopupState {
    owner: HWND,
    control_id: isize,
    items: Vec<String>,
    selected: usize,
    hovered: usize,
    scroll: usize,
    visible_rows: usize,
    row_h: i32,
    tracking_mouse: bool,
    font: HFONT,
}

struct SettingsRow {
    hwnd: HWND,
    tab: usize,
}

struct SettingsState {
    app: *mut AppState,
    hwnd: HWND,
    tab: usize,
    autostart: bool,
    restore_on_startup: bool,
    pause_on_battery: bool,
    pause_on_fullscreen: bool,
    selection_box: bool,
    apply_anim: bool,
    check_updates: bool,
    default_mode_idx: usize,
    default_profile_idx: usize,
    brightness_idx: usize,
    opacity_idx: usize,
    fps_cap_idx: usize,
    rows: Vec<SettingsRow>,
    storage_info: HWND,
    font_title: HFONT,
    font_section: HFONT,
    font_body: HFONT,
    brush_bg: HBRUSH,
    brush_card: HBRUSH,
}

struct AppState {
    hwnd: HWND,
    inst: HINSTANCE,
    ui_built: bool,
    settings_hwnd: HWND,

    lib_lbl: HWND,
    list_box: HWND,
    add_btn: HWND,
    remove_btn: HWND,
    preview_card: HWND,
    preview_lbl: HWND,
    preview_sub: HWND,
    mode_lbl: HWND,
    mode_btn: HWND,
    preset_lbl: HWND,
    preset_btn: HWND,
    profile_btn: HWND,
    color_lbl: HWND,
    color_btn: HWND,
    apply_btn: HWND,
    pause_btn: HWND,
    stop_btn: HWND,
    progress_bar: HWND,
    cancel_btn: HWND,
    telemetry_lbl: HWND,
    settings_btn: HWND,
    status_lbl: HWND,

    font_title: HFONT,
    font_body: HFONT,
    font_sub: HFONT,
    font_mono: HFONT,
    brush_bg: HBRUSH,
    brush_sidebar: HBRUSH,
    brush_card: HBRUSH,
    icon_big: HICON,
    icon_small: HICON,

    mode_idx: usize,
    preset_idx: usize,
    profile_idx: usize,
    color_idx: usize,
    progress_pct: u32,
    hovered_id: isize,
    pressed_id: isize,

    thumbs: HashMap<PathBuf, (HBITMAP, u32, u32)>,
    media_meta: HashMap<PathBuf, (u32, u32, f64, u64)>,
    pending_thumb: Option<PathBuf>,
    cpu: CpuSampler,
    telemetry_text: String,
    ffmpeg_ok: bool,

    config: AppConfig,
    live_opts: Arc<LiveOptions>,
    library: Vec<LibraryItem>,
    player: Option<PlayHandle>,
    converting: bool,
    cancel_flag: Option<Arc<AtomicBool>>,
    tray_added: bool,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn fmt_bytes(b: u64) -> String {
    if b >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", b as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if b >= 1024 * 1024 {
        format!("{:.1} MB", b as f64 / (1024.0 * 1024.0))
    } else if b >= 1024 {
        format!("{} KB", b / 1024)
    } else {
        format!("{b} B")
    }
}

fn is_supported_media(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "gif" | "wmv" | "m4v"
            | "jpg" | "jpeg" | "png" | "bmp" | "webp" | "tif" | "tiff" | "asc"
    )
}

unsafe fn set_text(hwnd: HWND, msg: &str) {
    if hwnd.is_invalid() {
        return;
    }
    let w = to_wide(msg);
    let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn list_index(list: HWND) -> Option<usize> {
    if list.is_invalid() {
        return None;
    }
    let idx = SendMessageW(list, LB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0;
    if idx < 0 { None } else { Some(idx as usize) }
}

unsafe fn load_app_icon(inst: HINSTANCE, size: i32) -> HICON {
    if let Ok(h) = LoadImageW(
        Some(inst),
        PCWSTR(1 as *const u16),
        IMAGE_ICON,
        size,
        size,
        IMAGE_FLAGS(0),
    ) {
        if !h.is_invalid() {
            return HICON(h.0);
        }
    }
    LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
}

unsafe fn apply_window_icons(hwnd: HWND, big: HICON, small: HICON) {
    if !big.is_invalid() {
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(big.0 as isize)));
    }
    if !small.is_invalid() {
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(small.0 as isize)));
    }
}

unsafe fn make_font(dpi: i32, pt: i32, weight: i32, face: PCWSTR) -> HFONT {
    CreateFontW(
        -(pt * dpi / 72),
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        FF_DONTCARE.0 as u32,
        face,
    )
}

unsafe fn apply_dark_titlebar(hwnd: HWND) {
    let dark: i32 = 1;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        (&dark as *const i32).cast(),
        size_of::<i32>() as u32,
    );
    let corner: i32 = DWMWCP_ROUND.0;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        (&corner as *const i32).cast(),
        size_of::<i32>() as u32,
    );
}

unsafe fn draw_round_box(hdc: HDC, rc: RECT, fill: u32, border: u32, radius: i32) {
    let brush = CreateSolidBrush(COLORREF(fill));
    let pen = CreatePen(PS_SOLID, 1, COLORREF(border));
    let ob = SelectObject(hdc, brush.into());
    let op = SelectObject(hdc, pen.into());
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
    SelectObject(hdc, op);
    SelectObject(hdc, ob);
    let _ = DeleteObject(pen.into());
    let _ = DeleteObject(brush.into());
}

unsafe fn draw_focus_ring(hdc: HDC, rc: RECT, radius: i32, dpi: i32) {
    let w = (2 * dpi / 96).max(1);
    let pen = CreatePen(PS_SOLID, w, COLORREF(CLR_ACCENT_TXT));
    let ob = SelectObject(hdc, GetStockObject(NULL_BRUSH));
    let op = SelectObject(hdc, pen.into());
    let _ = RoundRect(hdc, rc.left + 1, rc.top + 1, rc.right - 1, rc.bottom - 1, radius, radius);
    SelectObject(hdc, op);
    SelectObject(hdc, ob);
    let _ = DeleteObject(pen.into());
}

unsafe fn draw_chevron(hdc: HDC, cx: i32, cy: i32, half: i32, color: u32) {
    let pen = CreatePen(PS_SOLID, 2, COLORREF(color));
    let op = SelectObject(hdc, pen.into());
    let _ = MoveToEx(hdc, cx - half, cy - half / 2, None);
    let _ = LineTo(hdc, cx, cy + half / 2);
    let _ = LineTo(hdc, cx + half, cy - half / 2);
    SelectObject(hdc, op);
    let _ = DeleteObject(pen.into());
}

unsafe fn draw_checkmark(hdc: HDC, cx: i32, cy: i32, size: i32, color: u32) {
    let pen = CreatePen(PS_SOLID, 2, COLORREF(color));
    let op = SelectObject(hdc, pen.into());
    let _ = MoveToEx(hdc, cx - size, cy, None);
    let _ = LineTo(hdc, cx - size / 3, cy + size * 2 / 3);
    let _ = LineTo(hdc, cx + size, cy - size * 2 / 3);
    SelectObject(hdc, op);
    let _ = DeleteObject(pen.into());
}

unsafe fn draw_dropdown_button(
    dis: &DRAWITEMSTRUCT,
    text: &str,
    font: HFONT,
    parent_bg: u32,
    hovered: bool,
) {
    let bg_br = CreateSolidBrush(COLORREF(parent_bg));
    FillRect(dis.hDC, &dis.rcItem, bg_br);
    let _ = DeleteObject(bg_br.into());

    let dpi = dpi_for(dis.hwndItem);
    let rad = 10 * dpi / 96;
    let is_disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
    let is_pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let focused = (dis.itemState.0 & ODS_FOCUS.0) != 0;
    let fill = if is_disabled {
        CLR_SIDEBAR
    } else if is_pressed || hovered {
        CLR_BTN
    } else {
        CLR_CARD
    };
    let border = if focused {
        CLR_ACCENT_TXT
    } else if hovered || is_pressed {
        CLR_POPUP_BDR
    } else {
        CLR_BORDER
    };
    draw_round_box(dis.hDC, dis.rcItem, fill, border, rad);
    if focused && !is_disabled {
        draw_focus_ring(dis.hDC, dis.rcItem, rad, dpi);
    }

    let mut wtxt: Vec<u16> = text.encode_utf16().collect();
    let _ = SetBkMode(dis.hDC, TRANSPARENT);
    let _ = SetTextColor(dis.hDC, COLORREF(if is_disabled { CLR_DIS_TXT } else { CLR_TEXT }));
    let _ = SelectObject(dis.hDC, font.into());
    let mut rc = RECT {
        left: dis.rcItem.left + 12 * dpi / 96,
        top: dis.rcItem.top,
        right: dis.rcItem.right - 28 * dpi / 96,
        bottom: dis.rcItem.bottom,
    };
    let _ = DrawTextW(
        dis.hDC,
        &mut wtxt,
        &mut rc,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    let cx = dis.rcItem.right - 15 * dpi / 96;
    let cy = (dis.rcItem.top + dis.rcItem.bottom) / 2;
    draw_chevron(dis.hDC, cx, cy, 4 * dpi / 96, if is_disabled { CLR_DIS_TXT } else { CLR_MUTED });
}

unsafe fn draw_pill_toggle(dis: &DRAWITEMSTRUCT, on: bool, parent_bg: u32) {
    let bg_br = CreateSolidBrush(COLORREF(parent_bg));
    FillRect(dis.hDC, &dis.rcItem, bg_br);
    let _ = DeleteObject(bg_br.into());

    let h = dis.rcItem.bottom - dis.rcItem.top;
    let w = dis.rcItem.right - dis.rcItem.left;
    let dpi = dpi_for(dis.hwndItem);
    let tw = 42 * dpi / 96;
    let th = 24 * dpi / 96;
    let tx = dis.rcItem.left + (w - tw).max(0);
    let ty = dis.rcItem.top + (h - th) / 2;
    let trc = RECT { left: tx, top: ty, right: tx + tw, bottom: ty + th };

    let track_clr = if on { CLR_ACCENT } else { CLR_BTN_HOVER };
    draw_round_box(dis.hDC, trc, track_clr, track_clr, th);
    if (dis.itemState.0 & ODS_FOCUS.0) != 0 {
        let fr = RECT { left: tx - 2, top: ty - 2, right: tx + tw + 2, bottom: ty + th + 2 };
        draw_focus_ring(dis.hDC, fr, th + 2, dpi);
    }

    let pad = 3 * dpi / 96;
    let knob = th - pad * 2;
    let kx = if on { tx + tw - pad - knob } else { tx + pad };
    let ky = ty + pad;
    let kbr = CreateSolidBrush(COLORREF(CLR_WHITE));
    let kpen = CreatePen(PS_SOLID, 1, COLORREF(CLR_WHITE));
    let ob = SelectObject(dis.hDC, kbr.into());
    let op = SelectObject(dis.hDC, kpen.into());
    let _ = Ellipse(dis.hDC, kx, ky, kx + knob, ky + knob);
    SelectObject(dis.hDC, op);
    SelectObject(dis.hDC, ob);
    let _ = DeleteObject(kpen.into());
    let _ = DeleteObject(kbr.into());
}

unsafe fn draw_pill_button(
    dis: &DRAWITEMSTRUCT,
    parent_bg: u32,
    fill: u32,
    border: u32,
    text_clr: u32,
    font: HFONT,
    radius: i32,
) {
    let bg_br = CreateSolidBrush(COLORREF(parent_bg));
    FillRect(dis.hDC, &dis.rcItem, bg_br);
    let _ = DeleteObject(bg_br.into());

    let dpi = dpi_for(dis.hwndItem);
    draw_round_box(dis.hDC, dis.rcItem, fill, border, radius);
    if (dis.itemState.0 & ODS_FOCUS.0) != 0 && (dis.itemState.0 & ODS_DISABLED.0) == 0 {
        draw_focus_ring(dis.hDC, dis.rcItem, radius, dpi);
    }

    let mut buf = [0u16; 64];
    let len = GetWindowTextW(dis.hwndItem, &mut buf) as usize;
    let _ = SetBkMode(dis.hDC, TRANSPARENT);
    let _ = SetTextColor(dis.hDC, COLORREF(text_clr));
    let _ = SelectObject(dis.hDC, font.into());
    let mut rc = dis.rcItem;
    let _ = DrawTextW(dis.hDC, &mut buf[..len], &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

unsafe extern "system" fn hover_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _ref_data: usize,
) -> LRESULT {
    if msg == WM_MOUSEMOVE {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        let _ = TrackMouseEvent(&mut tme);
        let parent = GetParent(hwnd).unwrap_or_default();
        let ptr = GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            let cid = GetDlgCtrlID(hwnd) as isize;
            if st.hovered_id != cid {
                st.hovered_id = cid;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    } else if msg == WM_MOUSELEAVE_MSG {
        let parent = GetParent(hwnd).unwrap_or_default();
        let ptr = GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            let cid = GetDlgCtrlID(hwnd) as isize;
            if st.hovered_id == cid {
                st.hovered_id = 0;
                st.pressed_id = 0;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    } else if msg == WM_LBUTTONDOWN {
        let parent = GetParent(hwnd).unwrap_or_default();
        let ptr = GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            (*ptr).pressed_id = GetDlgCtrlID(hwnd) as isize;
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    } else if msg == WM_LBUTTONUP {
        let parent = GetParent(hwnd).unwrap_or_default();
        let ptr = GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            (*ptr).pressed_id = 0;
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

unsafe fn draw_progress_bar(dis: &DRAWITEMSTRUCT, pct: u32) {
    let bg_br = CreateSolidBrush(COLORREF(CLR_BG));
    FillRect(dis.hDC, &dis.rcItem, bg_br);
    let _ = DeleteObject(bg_br.into());

    let h = dis.rcItem.bottom - dis.rcItem.top;
    draw_round_box(dis.hDC, dis.rcItem, CLR_CARD, CLR_BORDER, h);

    let pct = pct.min(100);
    if pct > 0 {
        let total_w = dis.rcItem.right - dis.rcItem.left;
        let fill_w = ((total_w as u32 * pct) / 100).max(h as u32) as i32;
        let fill_rc = RECT {
            left: dis.rcItem.left,
            top: dis.rcItem.top,
            right: (dis.rcItem.left + fill_w).min(dis.rcItem.right),
            bottom: dis.rcItem.bottom,
        };
        draw_round_box(dis.hDC, fill_rc, CLR_ACCENT, CLR_ACCENT, h);
    }
}

unsafe fn draw_preview_card(dis: &DRAWITEMSTRUCT, state: &AppState) {
    let bg_br = CreateSolidBrush(COLORREF(CLR_BG));
    FillRect(dis.hDC, &dis.rcItem, bg_br);
    let _ = DeleteObject(bg_br.into());

    let dpi = dpi_for(dis.hwndItem);
    let rad = 12 * dpi / 96;
    draw_round_box(dis.hDC, dis.rcItem, CLR_CARD, CLR_BORDER, rad);

    let Some(idx) = list_index(state.list_box) else {
        let mut txt: Vec<u16> = "Drop a video, GIF, image, or .asc here".encode_utf16().collect();
        let _ = SetBkMode(dis.hDC, TRANSPARENT);
        let _ = SetTextColor(dis.hDC, COLORREF(CLR_MUTED));
        let _ = SelectObject(dis.hDC, state.font_body.into());
        let mut rc = dis.rcItem;
        let _ = DrawTextW(dis.hDC, &mut txt, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        return;
    };

    let item = &state.library[idx];
    let pad = 6 * dpi / 96;
    let inner_w = (dis.rcItem.right - dis.rcItem.left - pad * 2).max(16);
    let inner_h = (dis.rcItem.bottom - dis.rcItem.top - pad * 2).max(16);

    if let Some((hbm, bw, bh)) = state.thumbs.get(&item.source_path) {
        if !hbm.is_invalid() && *bw > 0 && *bh > 0 {
            let mem = CreateCompatibleDC(Some(dis.hDC));
            let old = SelectObject(mem, (*hbm).into());
            // Aspect-fit cleanly inside the rounded dark card.
            let scale = (inner_w as f64 / *bw as f64).min(inner_h as f64 / *bh as f64);
            let dw = ((*bw as f64 * scale).round() as i32).max(1);
            let dh = ((*bh as f64 * scale).round() as i32).max(1);
            let dx = dis.rcItem.left + pad + (inner_w - dw) / 2;
            let dy = dis.rcItem.top + pad + (inner_h - dh) / 2;
            let _ = SetStretchBltMode(dis.hDC, HALFTONE);
            let _ = StretchBlt(dis.hDC, dx, dy, dw, dh, Some(mem), 0, 0, *bw as i32, *bh as i32, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteDC(mem);

            // Overlay subtle ASCII badge when item is set to ASCII mode.
            if item.mode == WallpaperMode::Ascii && !direct::is_still_image(&item.source_path) {
                let badge = RECT {
                    left: dx + dw - 62 * dpi / 96,
                    top: dy + 8 * dpi / 96,
                    right: dx + dw - 8 * dpi / 96,
                    bottom: dy + 28 * dpi / 96,
                };
                draw_round_box(dis.hDC, badge, CLR_ACCENT, CLR_ACCENT, 8 * dpi / 96);
                let mut btxt: Vec<u16> = "ASCII".encode_utf16().collect();
                let _ = SetBkMode(dis.hDC, TRANSPARENT);
                let _ = SetTextColor(dis.hDC, COLORREF(CLR_WHITE));
                let _ = SelectObject(dis.hDC, state.font_sub.into());
                let mut br = badge;
                let _ = DrawTextW(dis.hDC, &mut btxt, &mut br, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
            return;
        }
    }

    // Stylized ASCII art placeholder for .asc files or while thumbnail loads.
    let is_asc = item
        .source_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("asc"));
    let _ = SetBkMode(dis.hDC, TRANSPARENT);
    if is_asc {
        let art = "  .::===++*#%@%#*++===::.\n  ::==+*#%@@@@@@@%#*+==::\n  .:=+*#%@ ASCII @%#*+=:.\n  ::==+*#%@@@@@@@%#*+==::\n  .::===++*#%@%#*++===::.";
        let mut wtxt: Vec<u16> = art.encode_utf16().collect();
        let _ = SetTextColor(dis.hDC, COLORREF(CLR_ACCENT_TXT));
        let _ = SelectObject(dis.hDC, state.font_mono.into());
        let mut rc = RECT {
            left: dis.rcItem.left + pad,
            top: dis.rcItem.top + pad + 18 * dpi / 96,
            right: dis.rcItem.right - pad,
            bottom: dis.rcItem.bottom - pad,
        };
        let _ = DrawTextW(dis.hDC, &mut wtxt, &mut rc, DT_CENTER | DT_VCENTER);
    } else {
        let mut wtxt: Vec<u16> = "Loading preview...".encode_utf16().collect();
        let _ = SetTextColor(dis.hDC, COLORREF(CLR_MUTED));
        let _ = SelectObject(dis.hDC, state.font_body.into());
        let mut rc = dis.rcItem;
        let _ = DrawTextW(dis.hDC, &mut wtxt, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
}

unsafe extern "system" fn popup_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CREATE {
        apply_dark_titlebar(hwnd);
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(0);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PopupState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let dpi = dpi_for(hwnd);
            let pad = 5 * dpi / 96;
            let rad = 10 * dpi / 96;

            let bg_br = CreateSolidBrush(COLORREF(CLR_CARD));
            FillRect(hdc, &rc, bg_br);
            let _ = DeleteObject(bg_br.into());
            draw_round_box(hdc, rc, CLR_CARD, CLR_POPUP_BDR, rad);

            let _ = SetBkMode(hdc, TRANSPARENT);
            let _ = SelectObject(hdc, st.font.into());
            let end = (st.scroll + st.visible_rows).min(st.items.len());
            for (row, i) in (st.scroll..end).enumerate() {
                let top = pad + (row as i32) * st.row_h;
                let item_rc = RECT {
                    left: pad,
                    top,
                    right: rc.right - pad,
                    bottom: top + st.row_h,
                };
                if i == st.hovered {
                    draw_round_box(hdc, item_rc, CLR_ACCENT, CLR_ACCENT, 8 * dpi / 96);
                }
                if i == st.selected {
                    draw_checkmark(
                        hdc,
                        item_rc.left + 12 * dpi / 96,
                        (item_rc.top + item_rc.bottom) / 2,
                        4 * dpi / 96,
                        CLR_WHITE,
                    );
                }
                let mut wlbl: Vec<u16> = st.items[i].encode_utf16().collect();
                let _ = SetTextColor(hdc, COLORREF(CLR_WHITE));
                let mut trc = RECT {
                    left: item_rc.left + 26 * dpi / 96,
                    top: item_rc.top,
                    right: item_rc.right - 8 * dpi / 96,
                    bottom: item_rc.bottom,
                };
                let _ = DrawTextW(
                    hdc,
                    &mut wlbl,
                    &mut trc,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !st.tracking_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                st.tracking_mouse = true;
            }
            let dpi = dpi_for(hwnd);
            let pad = 5 * dpi / 96;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if y >= pad {
                let row = ((y - pad) / st.row_h) as usize;
                let idx = st.scroll + row;
                if row < st.visible_rows && idx < st.items.len() && idx != st.hovered {
                    st.hovered = idx;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            if delta > 0 && st.scroll > 0 {
                st.scroll -= 1;
                let _ = InvalidateRect(Some(hwnd), None, false);
            } else if delta < 0 && st.scroll + st.visible_rows < st.items.len() {
                st.scroll += 1;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            st.tracking_mouse = false;
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let dpi = dpi_for(hwnd);
            let pad = 5 * dpi / 96;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if y >= pad {
                let row = ((y - pad) / st.row_h) as usize;
                let idx = st.scroll + row;
                if row < st.visible_rows && idx < st.items.len() {
                    let owner = st.owner;
                    let cid = st.control_id;
                    let _ = DestroyWindow(hwnd);
                    let _ = PostMessageW(Some(owner), WM_DROPDOWN_PICK, WPARAM(cid as usize), LPARAM(idx as isize));
                    return LRESULT(0);
                }
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                let _ = DestroyWindow(hwnd);
            } else if vk == VK_UP.0 && st.hovered > 0 {
                st.hovered -= 1;
                if st.hovered < st.scroll {
                    st.scroll = st.hovered;
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            } else if vk == VK_DOWN.0 && st.hovered + 1 < st.items.len() {
                st.hovered += 1;
                if st.hovered >= st.scroll + st.visible_rows {
                    st.scroll = st.hovered + 1 - st.visible_rows;
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            } else if vk == VK_RETURN.0 {
                let owner = st.owner;
                let cid = st.control_id;
                let idx = st.hovered;
                let _ = DestroyWindow(hwnd);
                let _ = PostMessageW(Some(owner), WM_DROPDOWN_PICK, WPARAM(cid as usize), LPARAM(idx as isize));
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_dark_dropdown(
    inst: HINSTANCE,
    owner: HWND,
    anchor: HWND,
    control_id: isize,
    items: &[&str],
    selected: usize,
    font: HFONT,
) {
    let class = WNDCLASSW {
        lpfnWndProc: Some(popup_proc),
        hInstance: inst,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: w!("asciiwall_popup"),
        ..Default::default()
    };
    RegisterClassW(&class);

    let dpi = dpi_for(owner);
    let pad = 5 * dpi / 96;
    let row_h = 28 * dpi / 96;
    let mut ar = RECT::default();
    let _ = GetWindowRect(anchor, &mut ar);
    let visible_rows = items.len().clamp(1, 8);
    let w = (ar.right - ar.left).max(160 * dpi / 96);
    let h = pad * 2 + (visible_rows as i32) * row_h;

    let mon = MonitorFromWindow(anchor, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work = if GetMonitorInfoW(mon, &mut mi).as_bool() {
        mi.rcWork
    } else {
        RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) }
    };

    let x = ar.left.min((work.right - w - 4).max(work.left + 4)).max(work.left + 4);
    let y = if ar.bottom + 4 + h <= work.bottom - 4 {
        ar.bottom + 4
    } else {
        (ar.top - h - 4).max(work.top + 4)
    };

    let sel = selected.min(items.len().saturating_sub(1));
    let scroll = if sel >= visible_rows { sel + 1 - visible_rows } else { 0 };
    let st = Box::into_raw(Box::new(PopupState {
        owner,
        control_id,
        items: items.iter().map(|s| (*s).to_string()).collect(),
        selected: sel,
        hovered: sel,
        scroll,
        visible_rows,
        row_h,
        tracking_mouse: false,
        font,
    }));

    if let Ok(pw) = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        w!("asciiwall_popup"),
        w!(""),
        WS_POPUP | WS_VISIBLE,
        x, y, w, h,
        Some(owner),
        None,
        Some(inst),
        Some(st.cast()),
    ) {
        let _ = ShowWindow(pw, SW_SHOW);
        let _ = SetFocus(Some(pw));
    } else {
        drop(Box::from_raw(st));
    }
}

unsafe fn ensure_ui_resources(state: &mut AppState) {
    if state.brush_bg.is_invalid() {
        state.brush_bg = CreateSolidBrush(COLORREF(CLR_BG));
    }
    if state.brush_sidebar.is_invalid() {
        state.brush_sidebar = CreateSolidBrush(COLORREF(CLR_SIDEBAR));
    }
    if state.brush_card.is_invalid() {
        state.brush_card = CreateSolidBrush(COLORREF(CLR_CARD));
    }
    if state.icon_big.is_invalid() {
        state.icon_big = load_app_icon(state.inst, 32);
    }
    if state.icon_small.is_invalid() {
        state.icon_small = load_app_icon(state.inst, 16);
    }
    apply_window_icons(state.hwnd, state.icon_big, state.icon_small);

    if state.font_title.is_invalid() || state.font_body.is_invalid() {
        let dpi = dpi_for(state.hwnd);
        state.font_title = make_font(dpi, 13, 600, w!("Segoe UI"));
        state.font_body = make_font(dpi, 9, 400, w!("Segoe UI"));
        state.font_sub = make_font(dpi, 8, 400, w!("Segoe UI"));
        state.font_mono = make_font(dpi, 8, 400, w!("Consolas"));
    }
}

unsafe fn free_thumbs(state: &mut AppState) {
    for (_, (hbm, _, _)) in state.thumbs.drain() {
        if !hbm.is_invalid() {
            let _ = DeleteObject(hbm.into());
        }
    }
    state.pending_thumb = None;
}

unsafe fn free_ui_resources(state: &mut AppState) {
    free_thumbs(state);
    if !state.font_title.is_invalid() { let _ = DeleteObject(state.font_title.into()); state.font_title = HFONT::default(); }
    if !state.font_body.is_invalid() { let _ = DeleteObject(state.font_body.into()); state.font_body = HFONT::default(); }
    if !state.font_sub.is_invalid() { let _ = DeleteObject(state.font_sub.into()); state.font_sub = HFONT::default(); }
    if !state.font_mono.is_invalid() { let _ = DeleteObject(state.font_mono.into()); state.font_mono = HFONT::default(); }
    if !state.brush_bg.is_invalid() { let _ = DeleteObject(state.brush_bg.into()); state.brush_bg = HBRUSH::default(); }
    if !state.brush_sidebar.is_invalid() { let _ = DeleteObject(state.brush_sidebar.into()); state.brush_sidebar = HBRUSH::default(); }
    if !state.brush_card.is_invalid() { let _ = DeleteObject(state.brush_card.into()); state.brush_card = HBRUSH::default(); }
}

unsafe fn layout_main_window(state: &AppState) {
    if !state.ui_built {
        return;
    }
    let mut rc = RECT::default();
    if GetClientRect(state.hwnd, &mut rc).is_err() {
        return;
    }
    let dpi = dpi_for(state.hwnd);
    let sc = |v: i32| v * dpi / 96;
    let cw = rc.right - rc.left;
    let ch = rc.bottom - rc.top;

    let side_w = sc(258).min(cw / 3).max(sc(200));
    let mv = |h: HWND, x: i32, y: i32, w: i32, hh: i32| {
        if !h.is_invalid() {
            let _ = MoveWindow(h, x, y, w.max(1), hh.max(1), true);
        }
    };

    // Left sidebar
    mv(state.lib_lbl, sc(18), sc(16), side_w - sc(32), sc(24));
    let list_h = (ch - sc(108)).max(sc(120));
    mv(state.list_box, sc(12), sc(48), side_w - sc(24), list_h);
    let half_btn = (side_w - sc(34)) / 2;
    mv(state.add_btn, sc(12), ch - sc(48), half_btn, sc(34));
    mv(state.remove_btn, sc(22) + half_btn, ch - sc(48), half_btn, sc(34));

    // Right detail pane
    let rx = side_w + sc(22);
    let rw = (cw - rx - sc(22)).max(sc(260));
    let preview_h = ((ch - sc(322)).max(sc(120))).min(sc(220));
    mv(state.preview_card, rx, sc(16), rw, preview_h);

    let y_title = sc(24) + preview_h;
    mv(state.preview_lbl, rx, y_title, rw, sc(24));
    mv(state.preview_sub, rx, y_title + sc(24), rw, sc(18));

    let lbl_w = sc(68);
    let dd_x = rx + lbl_w;
    let dd_w = (rw - lbl_w).max(sc(160));
    let y_row1 = y_title + sc(52);
    mv(state.mode_lbl, rx, y_row1 + sc(6), lbl_w, sc(22));
    mv(state.mode_btn, dd_x, y_row1, dd_w, sc(32));

    let y_row2 = y_row1 + sc(40);
    mv(state.preset_lbl, rx, y_row2 + sc(6), lbl_w, sc(22));
    mv(state.preset_btn, dd_x, y_row2, dd_w, sc(32));
    mv(state.profile_btn, dd_x, y_row2, dd_w, sc(32));

    let y_row3 = y_row2 + sc(40);
    mv(state.color_lbl, rx, y_row3 + sc(6), lbl_w, sc(22));
    mv(state.color_btn, dd_x, y_row3, dd_w, sc(32));

    let y_btns = y_row3 + sc(44);
    let act_w = ((rw - sc(20)) / 3).max(sc(80));
    mv(state.apply_btn, rx, y_btns, act_w, sc(36));
    mv(state.pause_btn, rx + act_w + sc(10), y_btns, act_w, sc(36));
    mv(state.stop_btn, rx + (act_w + sc(10)) * 2, y_btns, rw - (act_w + sc(10)) * 2, sc(36));

    let y_prog = y_btns + sc(46);
    mv(state.progress_bar, rx, y_prog + sc(10), (rw - sc(102)).max(sc(100)), sc(12));
    mv(state.cancel_btn, rx + rw - sc(92), y_prog, sc(92), sc(30));

    // Footer: honest telemetry + status + Settings button
    let set_w = sc(96);
    mv(state.telemetry_lbl, rx, ch - sc(50), rw - set_w - sc(12), sc(18));
    mv(state.status_lbl, rx, ch - sc(30), rw - set_w - sc(12), sc(20));
    mv(state.settings_btn, rx + rw - set_w, ch - sc(48), set_w, sc(34));

    let _ = InvalidateRect(Some(state.hwnd), None, true);
}

unsafe fn ensure_ui_built(state: &mut AppState) {
    if state.ui_built {
        ensure_ui_resources(state);
        return;
    }
    state.ui_built = true;
    ensure_ui_resources(state);
    DragAcceptFiles(state.hwnd, 1);

    let hwnd = state.hwnd;
    let inst = state.inst;
    let dpi = dpi_for(hwnd);
    let sc = |v: i32| v * dpi / 96;

    let create = |class: PCWSTR, text: PCWSTR, style: WINDOW_STYLE, id: isize, hover: bool| -> HWND {
        let hw = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            text,
            WS_CHILD | WS_VISIBLE | style,
            0, 0, sc(100), sc(24),
            Some(hwnd),
            Some(HMENU(id as *mut _)),
            Some(inst),
            None,
        )
        .unwrap_or_default();
        SendMessageW(hw, WM_SETFONT, Some(WPARAM(state.font_body.0 as usize)), Some(LPARAM(1)));
        if hover && !hw.is_invalid() {
            let _ = SetWindowSubclass(hw, Some(hover_subclass), 1, 0);
        }
        hw
    };

    state.lib_lbl = create(w!("STATIC"), w!("Wallpapers"), WINDOW_STYLE(0), ID_LIB_LBL, false);
    SendMessageW(state.lib_lbl, WM_SETFONT, Some(WPARAM(state.font_title.0 as usize)), Some(LPARAM(1)));

    state.list_box = create(
        w!("LISTBOX"),
        w!(""),
        WINDOW_STYLE(LBS_NOTIFY as u32 | LBS_OWNERDRAWFIXED as u32 | LBS_NOINTEGRALHEIGHT as u32 | LBS_WANTKEYBOARDINPUT as u32)
            | WS_VSCROLL
            | WS_TABSTOP,
        ID_LIST,
        false,
    );
    SendMessageW(state.list_box, LB_SETITEMHEIGHT, Some(WPARAM(0)), Some(LPARAM(sc(34) as isize)));
    state.add_btn = create(w!("BUTTON"), w!("+ Add"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, ID_ADD_BTN, true);
    state.remove_btn = create(w!("BUTTON"), w!("Remove"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, ID_REMOVE_BTN, true);

    state.preview_card = create(w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32), ID_PREVIEW_CARD, false);
    state.preview_lbl = create(w!("STATIC"), w!("No wallpaper selected"), WINDOW_STYLE(0x0000_4080), ID_PREVIEW_LBL, false);
    SendMessageW(state.preview_lbl, WM_SETFONT, Some(WPARAM(state.font_title.0 as usize)), Some(LPARAM(1)));
    state.preview_sub = create(w!("STATIC"), w!("Click + Add or drag a video, GIF, image, or .asc file."), WINDOW_STYLE(0x0080), ID_PREVIEW_SUB, false);
    SendMessageW(state.preview_sub, WM_SETFONT, Some(WPARAM(state.font_sub.0 as usize)), Some(LPARAM(1)));

    state.mode_lbl = create(w!("STATIC"), w!("Mode"), WINDOW_STYLE(0), ID_MODE_LBL, false);
    state.mode_btn = create(w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, ID_MODE_BTN, true);

    state.preset_lbl = create(w!("STATIC"), w!("Quality"), WINDOW_STYLE(0), ID_PRESET_LBL, false);
    state.preset_btn = create(w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, ID_PRESET_BTN, true);
    state.profile_btn = create(w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, ID_PROFILE_BTN, true);

    state.color_lbl = create(w!("STATIC"), w!("Color"), WINDOW_STYLE(0), ID_COLOR_LBL, false);
    state.color_btn = create(w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, ID_COLOR_BTN, true);

    state.apply_btn = create(w!("BUTTON"), w!("Apply"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, ID_APPLY_BTN, true);
    state.pause_btn = create(w!("BUTTON"), w!("Pause"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_DISABLED | WS_TABSTOP, ID_PAUSE_BTN, true);
    state.stop_btn = create(w!("BUTTON"), w!("Stop"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_DISABLED | WS_TABSTOP, ID_STOP_BTN, true);

    state.progress_bar = create(w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32), ID_PROGRESS, false);
    state.cancel_btn = create(w!("BUTTON"), w!("Cancel"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, ID_CANCEL_BTN, true);
    let _ = ShowWindow(state.progress_bar, SW_HIDE);
    let _ = ShowWindow(state.cancel_btn, SW_HIDE);

    state.telemetry_lbl = create(w!("STATIC"), w!(""), WINDOW_STYLE(0x0080), ID_TELEMETRY, false);
    SendMessageW(state.telemetry_lbl, WM_SETFONT, Some(WPARAM(state.font_sub.0 as usize)), Some(LPARAM(1)));
    state.status_lbl = create(w!("STATIC"), w!("Ready."), WINDOW_STYLE(0x0000_4080), ID_STATUS, false);
    state.settings_btn = create(w!("BUTTON"), w!("Settings"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, ID_SETTINGS_BTN, true);

    layout_main_window(state);
    refresh_list(state, if state.library.is_empty() { None } else { Some(0) });
    sync_right_panel(state);
    update_telemetry(state);
    if let Some(ref p) = state.player {
        let _ = EnableWindow(state.pause_btn, true);
        let _ = EnableWindow(state.stop_btn, true);
        set_text(state.pause_btn, if p.is_paused() { "Resume" } else { "Pause" });
        set_text(state.status_lbl, if p.is_paused() { "Paused." } else { "Wallpaper active." });
    }
}

unsafe fn update_telemetry(state: &mut AppState) {
    if !state.ui_built {
        return;
    }
    let cm = commit_mb();
    let cpu = state.cpu.next_pct();
    let path_lbl = active_path_label();
    state.telemetry_text = format!("{path_lbl}  ·  Commit {cm:.1} MB  ·  CPU {cpu:.1}%");
    set_text(state.telemetry_lbl, &state.telemetry_text);
}

unsafe fn request_thumbnail(state: &mut AppState, path: PathBuf) {
    if state.thumbs.contains_key(&path) || state.pending_thumb.as_ref() == Some(&path) {
        return;
    }
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("asc")) {
        return;
    }
    state.pending_thumb = Some(path.clone());
    let hwnd_val = state.hwnd.0 as isize;
    std::thread::spawn(move || {
        let info = direct::probe_media_info(&path);
        let thumb = direct::thumbnail_bgra(&path, 420, 236);
        let payload = Box::into_raw(Box::new(ThumbResult { path, info, thumb }));
        let _ = PostMessageW(
            Some(HWND(hwnd_val as *mut _)),
            WM_THUMB_READY,
            WPARAM(0),
            LPARAM(payload as isize),
        );
    });
}

unsafe fn add_tray_icon(state: &mut AppState) {
    if state.tray_added {
        return;
    }
    if state.icon_small.is_invalid() {
        state.icon_small = load_app_icon(state.inst, 16);
    }
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: state.hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: state.icon_small,
        ..Default::default()
    };
    let tip = "asciiwall - Live Wallpaper";
    for (i, c) in tip.encode_utf16().take(127).enumerate() {
        nid.szTip[i] = c;
    }
    if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
        state.tray_added = true;
    }
}

unsafe fn remove_tray_icon(state: &mut AppState) {
    if !state.tray_added {
        return;
    }
    let nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: state.hwnd,
        uID: 1,
        ..Default::default()
    };
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    state.tray_added = false;
}

unsafe fn show_tray_menu(state: &AppState) {
    let Ok(menu) = CreatePopupMenu() else { return };
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN, w!("Open asciiwall"));
    let pause_lbl = if state.player.as_ref().is_some_and(|p| p.is_paused()) {
        w!("Resume")
    } else {
        w!("Pause")
    };
    let pause_flags = if state.player.is_some() { MF_STRING } else { MF_STRING | MF_GRAYED };
    let _ = AppendMenuW(menu, pause_flags, ID_TRAY_PAUSE, pause_lbl);
    let _ = AppendMenuW(menu, pause_flags, ID_TRAY_STOP, w!("Stop Wallpaper"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_EXIT, w!("Exit"));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(state.hwnd);
    let _ = TrackPopupMenu(menu, TPM_BOTTOMALIGN | TPM_LEFTALIGN, pt.x, pt.y, None, state.hwnd, None);
    let _ = DestroyMenu(menu);
}

unsafe fn refresh_list(state: &AppState, select: Option<usize>) {
    if state.list_box.is_invalid() {
        return;
    }
    SendMessageW(state.list_box, LB_RESETCONTENT, Some(WPARAM(0)), Some(LPARAM(0)));
    for item in &state.library {
        let w = to_wide(&item.name);
        SendMessageW(state.list_box, LB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(w.as_ptr() as isize)));
    }
    if let Some(idx) = select {
        if idx < state.library.len() {
            SendMessageW(state.list_box, LB_SETCURSEL, Some(WPARAM(idx)), Some(LPARAM(0)));
        }
    }
}

unsafe fn sync_right_panel(state: &mut AppState) {
    if !state.ui_built {
        return;
    }
    let Some(idx) = list_index(state.list_box) else {
        set_text(state.preview_lbl, "No wallpaper selected");
        set_text(state.preview_sub, "Click + Add or drag a video, GIF, image, or .asc file.");
        let _ = EnableWindow(state.apply_btn, false);
        let _ = EnableWindow(state.remove_btn, false);
        let _ = EnableWindow(state.mode_btn, false);
        let _ = ShowWindow(state.preset_lbl, SW_HIDE);
        let _ = ShowWindow(state.preset_btn, SW_HIDE);
        let _ = ShowWindow(state.profile_btn, SW_HIDE);
        let _ = ShowWindow(state.color_lbl, SW_HIDE);
        let _ = ShowWindow(state.color_btn, SW_HIDE);
        let _ = InvalidateRect(Some(state.preview_card), None, false);
        return;
    };

    let item = state.library[idx].clone();
    let is_still = direct::is_still_image(&item.source_path);
    let is_asc_file = item
        .source_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("asc"));
    let _ = EnableWindow(state.apply_btn, !state.converting);
    let _ = EnableWindow(state.remove_btn, !state.converting);
    let _ = EnableWindow(state.mode_btn, !is_still && !is_asc_file && !state.converting);

    let meta_str = if let Some((w, h, fps, bytes)) = state.media_meta.get(&item.source_path) {
        if *fps > 0.0 {
            format!("{w}×{h}  ·  {fps:.0} fps  ·  {}", fmt_bytes(*bytes))
        } else {
            format!("{w}×{h}  ·  {}", fmt_bytes(*bytes))
        }
    } else if is_still {
        "Still image  ·  Windows Wallpaper API".into()
    } else if is_asc_file {
        let b = std::fs::metadata(&item.source_path).map(|m| m.len()).unwrap_or(0);
        format!("Pre-converted ASC2  ·  {}", fmt_bytes(b))
    } else if item.mode == WallpaperMode::Ascii && item.asc_path.is_none() && !state.ffmpeg_ok {
        "ffmpeg.exe missing — needed to convert videos to ASCII".into()
    } else {
        "Probing media info...".into()
    };

    set_text(state.preview_lbl, &item.name);
    set_text(state.preview_sub, &meta_str);

    state.mode_idx = if item.mode == WallpaperMode::Original { 0 } else { 1 };
    state.preset_idx = item.preset_idx.min(PRESETS.len() - 1);
    state.profile_idx = item.video_profile.idx();
    state.color_idx = item.color_idx.min(COLORS.len() - 1);

    let _ = InvalidateRect(Some(state.mode_btn), None, false);
    let _ = InvalidateRect(Some(state.preset_btn), None, false);
    let _ = InvalidateRect(Some(state.profile_btn), None, false);
    let _ = InvalidateRect(Some(state.color_btn), None, false);
    let _ = InvalidateRect(Some(state.preview_card), None, false);

    if is_still {
        let _ = ShowWindow(state.preset_lbl, SW_HIDE);
        let _ = ShowWindow(state.preset_btn, SW_HIDE);
        let _ = ShowWindow(state.profile_btn, SW_HIDE);
        let _ = ShowWindow(state.color_lbl, SW_HIDE);
        let _ = ShowWindow(state.color_btn, SW_HIDE);
    } else if item.mode == WallpaperMode::Ascii {
        set_text(state.preset_lbl, "Quality");
        let _ = ShowWindow(state.preset_lbl, SW_SHOW);
        let _ = ShowWindow(state.preset_btn, SW_SHOW);
        let _ = ShowWindow(state.profile_btn, SW_HIDE);
        let _ = ShowWindow(state.color_lbl, SW_SHOW);
        let _ = ShowWindow(state.color_btn, SW_SHOW);
    } else {
        set_text(state.preset_lbl, "Profile");
        let _ = ShowWindow(state.preset_lbl, SW_SHOW);
        let _ = ShowWindow(state.preset_btn, SW_HIDE);
        let _ = ShowWindow(state.profile_btn, SW_SHOW);
        let _ = ShowWindow(state.color_lbl, SW_HIDE);
        let _ = ShowWindow(state.color_btn, SW_HIDE);
    }

    request_thumbnail(state, item.source_path);
}

unsafe fn stop_wallpaper(state: &mut AppState) {
    if let Some(mut handle) = state.player.take() {
        handle.stop();
    }
    set_active_path(play::PATH_IDLE);
    if state.ui_built {
        let _ = EnableWindow(state.pause_btn, false);
        let _ = EnableWindow(state.stop_btn, false);
        set_text(state.pause_btn, "Pause");
        set_text(state.status_lbl, "Wallpaper stopped.");
    }
}

unsafe fn start_conversion(state: &mut AppState, idx: usize) {
    if !ffmpeg_available() {
        let msg = to_wide("ASCII conversion requires ffmpeg.exe beside asciiwall.exe (or in Documents\\ffmpeg).\n\nOriginal video and Still image modes work standalone without ffmpeg.");
        let _ = MessageBoxW(Some(state.hwnd), PCWSTR(msg.as_ptr()), w!("ffmpeg.exe Not Found"), MB_OK | MB_ICONINFORMATION);
        if state.ui_built {
            set_text(state.status_lbl, "Install ffmpeg.exe to convert videos to ASCII.");
        }
        return;
    }
    let item = &state.library[idx];
    let (_, cols, rows, fps) = PRESETS[item.preset_idx.min(PRESETS.len() - 1)];
    let src = item.source_path.clone();
    let out = asc_cache_for(&src);
    let name = item.name.clone();

    let cancel = Arc::new(AtomicBool::new(false));
    state.cancel_flag = Some(Arc::clone(&cancel));
    state.converting = true;
    state.progress_pct = 5;
    if state.ui_built {
        let _ = EnableWindow(state.apply_btn, false);
        let _ = EnableWindow(state.add_btn, false);
        let _ = ShowWindow(state.progress_bar, SW_SHOW);
        let _ = ShowWindow(state.cancel_btn, SW_SHOW);
        let _ = InvalidateRect(Some(state.progress_bar), None, false);
        set_text(state.status_lbl, &format!("Converting \"{name}\" ({cols}×{rows} @ {fps} fps)..."));
    }

    let hwnd_val = state.hwnd.0 as isize;
    std::thread::spawn(move || {
        let res = pack::pack_with_progress(
            &src.to_string_lossy(),
            &out.to_string_lossy(),
            cols,
            rows,
            fps,
            &cancel,
            |frames| {
                let _ = PostMessageW(
                    Some(HWND(hwnd_val as *mut _)),
                    WM_PACK_PROGRESS,
                    WPARAM(frames as usize),
                    LPARAM(0),
                );
            },
        )
        .map(|_| out)
        .map_err(|e| e.to_string());
        let payload = Box::into_raw(Box::new(PackResult { item_idx: idx, outcome: res }));
        let _ = PostMessageW(
            Some(HWND(hwnd_val as *mut _)),
            WM_PACK_DONE,
            WPARAM(0),
            LPARAM(payload as isize),
        );
    });
}

unsafe fn start_profile_opt(state: &mut AppState, idx: usize, tw: u32, th: u32, profile: VideoProfile) {
    let item = state.library[idx].clone();
    let cancel = Arc::new(AtomicBool::new(false));
    state.cancel_flag = Some(Arc::clone(&cancel));
    state.converting = true;
    state.progress_pct = 8;
    set_active_path(PATH_OPTIMIZING);
    if state.ui_built {
        let _ = EnableWindow(state.apply_btn, false);
        let _ = EnableWindow(state.add_btn, false);
        let _ = ShowWindow(state.progress_bar, SW_SHOW);
        let _ = ShowWindow(state.cancel_btn, SW_SHOW);
        let _ = InvalidateRect(Some(state.progress_bar), None, false);
        set_text(
            state.status_lbl,
            &format!("Optimizing once to {} ({tw}×{th}) for lower RAM...", profile.short_tag()),
        );
    }
    let src = item.source_path;
    let hwnd_val = state.hwnd.0 as isize;
    std::thread::spawn(move || {
        let needs_opt = direct::video_dimensions(&src).is_some_and(|(vw, vh)| vw > tw || vh > th);
        let res = if !needs_opt {
            Ok(src)
        } else {
            direct::build_screen_res_copy(&src, tw, th, profile, &cancel, |pct| {
                let _ = PostMessageW(
                    Some(HWND(hwnd_val as *mut _)),
                    WM_PACK_PROGRESS,
                    WPARAM(pct as usize),
                    LPARAM(1),
                );
            })
        };
        let payload = Box::into_raw(Box::new(PackResult { item_idx: idx, outcome: res }));
        let _ = PostMessageW(
            Some(HWND(hwnd_val as *mut _)),
            WM_OPT_DONE,
            WPARAM(0),
            LPARAM(payload as isize),
        );
    });
}

unsafe fn start_original_direct(state: &mut AppState, idx: usize, play_target: &Path, allow_anim: bool) {
    let item = state.library[idx].clone();
    let opts = Arc::clone(&state.live_opts);
    let animate = allow_anim && state.config.apply_anim;
    let sw_decode = item.video_profile.prefers_sw_decode();
    let is_opt = play_target != item.source_path.as_path();

    if animate {
        play::minimize_all_windows();
        if state.ui_built && IsWindowVisible(state.hwnd).as_bool() {
            let _ = ShowWindow(state.hwnd, SW_MINIMIZE);
        }
    }

    match direct::spawn(play_target.to_string_lossy().into_owned(), opts, sw_decode, animate) {
        Ok((handle, rgb32_fallback)) => {
            state.player = Some(handle);
            if state.ui_built {
                let _ = EnableWindow(state.pause_btn, true);
                let _ = EnableWindow(state.stop_btn, true);
                set_text(state.pause_btn, "Pause");
                set_text(state.status_lbl, &format!("Playing: {} ({})", item.name, item.video_profile.short_tag()));
                update_telemetry(state);
            }
            state.config.last_source = Some(item.source_path.clone());
            state.config.last_asc = None;
            state.config.last_mode = WallpaperMode::Original;
            save_config(&state.config);

            if rgb32_fallback && !is_opt && !direct::is_gif(&item.source_path) && state.ui_built {
                let msg = to_wide(&format!(
                    "No hardware decoder was available for \"{}\", so it fell back to software RGB32 (high RAM).\n\nSwitch this wallpaper to Balanced 720p or Ultra-Low 540p?",
                    item.name
                ));
                let ans = MessageBoxW(
                    Some(state.hwnd),
                    PCWSTR(msg.as_ptr()),
                    w!("High RAM Decoder Fallback"),
                    MB_YESNO | MB_ICONWARNING,
                );
                if ans == IDYES {
                    stop_wallpaper(state);
                    let (sw, sh) = direct::monitor_aligned_size();
                    if let Some((tw, th)) = VideoProfile::Balanced720p.max_bounds(sw, sh) {
                        start_profile_opt(state, idx, tw, th, VideoProfile::Balanced720p);
                    }
                }
            }
        }
        Err(err) => {
            set_active_path(play::PATH_IDLE);
            if state.ui_built {
                set_text(state.status_lbl, &err);
                if ffmpeg_available() {
                    let msg = to_wide(&format!(
                        "{err}\n\nConvert \"{}\" to ASCII with FFmpeg instead?",
                        item.name
                    ));
                    if MessageBoxW(Some(state.hwnd), PCWSTR(msg.as_ptr()), w!("Unsupported Format"), MB_YESNO | MB_ICONINFORMATION) == IDYES {
                        state.library[idx].mode = WallpaperMode::Ascii;
                        save_library(&state.library);
                        refresh_list(state, Some(idx));
                        sync_right_panel(state);
                        start_conversion(state, idx);
                    }
                } else {
                    let msg = to_wide(&format!("{err}\n\nTip: Convert unsupported formats to MP4 (H.264), or bundle ffmpeg.exe for ASCII mode."));
                    let _ = MessageBoxW(Some(state.hwnd), PCWSTR(msg.as_ptr()), w!("Unsupported Format"), MB_OK | MB_ICONWARNING);
                }
            }
        }
    }
}

unsafe fn apply_item(state: &mut AppState, idx: usize, allow_anim: bool) {
    if idx >= state.library.len() || state.converting {
        return;
    }
    stop_wallpaper(state);

    let item = state.library[idx].clone();
    let opts = Arc::clone(&state.live_opts);
    let animate = allow_anim && state.config.apply_anim;

    if direct::is_still_image(&item.source_path) {
        if animate {
            play::minimize_all_windows();
            if state.ui_built && IsWindowVisible(state.hwnd).as_bool() {
                let _ = ShowWindow(state.hwnd, SW_MINIMIZE);
            }
            let br = state.live_opts.brightness_scale();
            let alpha = state.live_opts.alpha_byte();
            state.player = Some(direct::spawn_still_reveal(item.source_path.clone(), br, alpha));
            state.config.last_source = Some(item.source_path);
            state.config.last_mode = WallpaperMode::Original;
            save_config(&state.config);
            if state.ui_built {
                set_text(state.status_lbl, &format!("Applying \"{}\"...", item.name));
            }
            return;
        }
        match direct::set_still_wallpaper(&item.source_path) {
            Ok(()) => {
                set_active_path(PATH_STILL);
                state.config.last_source = Some(item.source_path);
                state.config.last_mode = WallpaperMode::Original;
                save_config(&state.config);
                if state.ui_built {
                    set_text(state.status_lbl, &format!("Applied \"{}\" (Windows static wallpaper).", item.name));
                    update_telemetry(state);
                }
            }
            Err(e) => set_text(state.status_lbl, &e),
        }
        return;
    }

    if item.mode == WallpaperMode::Original {
        if !direct::is_gif(&item.source_path) {
            let (sw, sh) = direct::monitor_aligned_size();
            if let Some((tw, th)) = item.video_profile.max_bounds(sw, sh) {
                let cached = screen_opt_cache_for(&item.source_path, tw, th, item.video_profile);
                if cached.is_file() {
                    start_original_direct(state, idx, &cached, allow_anim);
                    return;
                }
                start_profile_opt(state, idx, tw, th, item.video_profile);
                return;
            }
        }
        start_original_direct(state, idx, &item.source_path, allow_anim);
        return;
    }

    if let Some(asc) = &item.asc_path {
        if asc.is_file() {
            if animate {
                play::minimize_all_windows();
                if state.ui_built && IsWindowVisible(state.hwnd).as_bool() {
                    let _ = ShowWindow(state.hwnd, SW_MINIMIZE);
                }
            }
            let color = COLORS[item.color_idx.min(COLORS.len() - 1)].1;
            match play::spawn(asc.to_string_lossy().into_owned(), color, opts, animate) {
                Ok(handle) => {
                    state.player = Some(handle);
                    if state.ui_built {
                        let _ = EnableWindow(state.pause_btn, true);
                        let _ = EnableWindow(state.stop_btn, true);
                        set_text(state.pause_btn, "Pause");
                        set_text(state.status_lbl, &format!("ASCII active: {}", item.name));
                        update_telemetry(state);
                    }
                    state.config.last_source = Some(item.source_path);
                    state.config.last_asc = Some(asc.clone());
                    state.config.last_mode = WallpaperMode::Ascii;
                    state.config.last_color = item.color_idx;
                    save_config(&state.config);
                }
                Err(e) => set_text(state.status_lbl, &format!("Failed to play ASCII: {e}")),
            }
            return;
        }
    }

    start_conversion(state, idx);
}

unsafe fn add_media_path(state: &mut AppState, path: PathBuf, auto_apply: bool) {
    if !is_supported_media(&path) || !path.is_file() {
        return;
    }
    // Duplicate guard: select existing item instead of duplicating.
    if let Some(existing) = state.library.iter().position(|it| it.source_path == path) {
        refresh_list(state, Some(existing));
        sync_right_panel(state);
        if auto_apply {
            apply_item(state, existing, true);
        }
        return;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Wallpaper".into());
    let is_asc = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("asc"));
    let mode = if is_asc { WallpaperMode::Ascii } else { state.config.default_mode };
    state.library.push(LibraryItem {
        name,
        source_path: path.clone(),
        asc_path: if is_asc { Some(path) } else { None },
        mode,
        preset_idx: 0,
        color_idx: 0,
        video_profile: state.config.default_video_profile,
    });
    let new_idx = state.library.len() - 1;
    save_library(&state.library);
    refresh_list(state, Some(new_idx));
    sync_right_panel(state);
    if auto_apply {
        apply_item(state, new_idx, true);
    }
}

unsafe fn pick_media_file(owner: HWND) -> Option<PathBuf> {
    let mut filter: Vec<u16> = Vec::new();
    let add_part = |buf: &mut Vec<u16>, s: &str| {
        buf.extend(s.encode_utf16());
        buf.push(0);
    };
    add_part(&mut filter, "Media & ASCII Files");
    add_part(&mut filter, "*.mp4;*.mkv;*.mov;*.avi;*.webm;*.gif;*.wmv;*.m4v;*.jpg;*.jpeg;*.png;*.bmp;*.webp;*.asc");
    add_part(&mut filter, "Videos & GIFs");
    add_part(&mut filter, "*.mp4;*.mkv;*.mov;*.avi;*.webm;*.gif;*.wmv;*.m4v");
    add_part(&mut filter, "Images");
    add_part(&mut filter, "*.jpg;*.jpeg;*.png;*.bmp;*.webp");
    add_part(&mut filter, "ASCII Movies (*.asc)");
    add_part(&mut filter, "*.asc");
    filter.push(0);

    let mut file_buf = vec![0u16; 1024];
    let title = to_wide("Add Wallpaper");
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    if GetOpenFileNameW(&mut ofn).as_bool() {
        Some(PathBuf::from(from_wide(&file_buf)))
    } else {
        None
    }
}

unsafe fn remove_selected(state: &mut AppState) {
    let Some(idx) = list_index(state.list_box) else { return };
    let name = state.library[idx].name.clone();
    let msg = to_wide(&format!("Remove \"{name}\" from your library?\n(Your original file will not be deleted.)"));
    if MessageBoxW(Some(state.hwnd), PCWSTR(msg.as_ptr()), w!("Remove Wallpaper"), MB_YESNO | MB_ICONQUESTION) != IDYES {
        return;
    }
    let removed = state.library.remove(idx);
    if let Some((hbm, _, _)) = state.thumbs.remove(&removed.source_path) {
        if !hbm.is_invalid() {
            let _ = DeleteObject(hbm.into());
        }
    }
    save_library(&state.library);
    let next_sel = if state.library.is_empty() {
        None
    } else {
        Some(idx.min(state.library.len() - 1))
    };
    refresh_list(state, next_sel);
    sync_right_panel(state);
}

unsafe fn spawn_update_check(hwnd: HWND, manual: bool) {
    let hwnd_val = hwnd.0 as isize;
    std::thread::spawn(move || {
        let res = updater::check_for_update();
        let payload = Box::into_raw(Box::new((manual, res)));
        let _ = PostMessageW(
            Some(HWND(hwnd_val as *mut _)),
            WM_UPDATE_CHECK_DONE,
            WPARAM(0),
            LPARAM(payload as isize),
        );
    });
}

fn find_brightness_idx(v: u8) -> usize {
    BRIGHTNESS_OPTS.iter().position(|(_, x)| *x == v).unwrap_or(2)
}

fn find_opacity_idx(v: u8) -> usize {
    OPACITY_OPTS.iter().position(|(_, x)| *x == v).unwrap_or(3)
}

fn find_fps_cap_idx(v: u16) -> usize {
    FPS_CAP_OPTS.iter().position(|(_, x)| *x == v).unwrap_or(0)
}

unsafe fn sync_settings_tab(st: &SettingsState) {
    for row in &st.rows {
        let _ = ShowWindow(row.hwnd, if row.tab == st.tab { SW_SHOW } else { SW_HIDE });
    }
    if st.tab == 2 && !st.storage_info.is_invalid() {
        let (opt_b, asc_b, cnt) = cache_stats();
        let ff = if ffmpeg_available() { "Available" } else { "Not found (ASCII convert disabled)" };
        let txt = format!(
            "Video profile cache:  {}\r\nASCII (.asc) cache:   {}\r\nTotal cached files:   {cnt}\r\nFFmpeg status:        {ff}\r\nCache limit:          256 MB (auto-pruned oldest first)",
            fmt_bytes(opt_b),
            fmt_bytes(asc_b),
        );
        set_text(st.storage_info, &txt);
    }
    let _ = InvalidateRect(Some(st.hwnd), None, true);
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CREATE {
        apply_dark_titlebar(hwnd);
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let st_ptr = cs.lpCreateParams as *mut SettingsState;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, st_ptr as isize);
        let st = &mut *st_ptr;
        st.hwnd = hwnd;

        let app = &*st.app;
        apply_window_icons(hwnd, app.icon_big, app.icon_small);

        let dpi = dpi_for(hwnd);
        let sc = |v: i32| v * dpi / 96;
        st.font_title = make_font(dpi, 13, 600, w!("Segoe UI"));
        st.font_section = make_font(dpi, 8, 600, w!("Segoe UI"));
        st.font_body = make_font(dpi, 9, 400, w!("Segoe UI"));
        st.brush_bg = CreateSolidBrush(COLORREF(CLR_BG));
        st.brush_card = CreateSolidBrush(COLORREF(CLR_CARD));

        let inst = cs.hInstance;
        let (f_title, f_section, f_body) = (st.font_title, st.font_section, st.font_body);
        let mut rows: Vec<SettingsRow> = Vec::new();
        let mut mk_ctrl = |tab: usize, class: PCWSTR, text: PCWSTR, style: WINDOW_STYLE, x: i32, y: i32, w: i32, h: i32, id: isize, font: HFONT| -> HWND {
            let ctrl = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                text,
                WS_CHILD | WS_VISIBLE | style,
                sc(x), sc(y), sc(w), sc(h),
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(inst),
                None,
            )
            .unwrap_or_default();
            SendMessageW(ctrl, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            if tab != usize::MAX {
                rows.push(SettingsRow { hwnd: ctrl, tab });
            }
            ctrl
        };

        // Top header & segmented tab bar (always visible)
        mk_ctrl(usize::MAX, w!("STATIC"), w!("Settings"), WINDOW_STYLE(0x0080), 20, 12, 160, 24, 0, f_title);
        mk_ctrl(usize::MAX, w!("BUTTON"), w!("General"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 20, 44, 108, 30, ID_SET_TAB_GEN, f_body);
        mk_ctrl(usize::MAX, w!("BUTTON"), w!("Playback"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 132, 44, 108, 30, ID_SET_TAB_PLAY, f_body);
        mk_ctrl(usize::MAX, w!("BUTTON"), w!("Storage"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 244, 44, 108, 30, ID_SET_TAB_STORE, f_body);
        mk_ctrl(usize::MAX, w!("BUTTON"), w!("About"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 356, 44, 108, 30, ID_SET_TAB_ABOUT, f_body);

        // Tab 0: General (5 rows inside Card y=90..290)
        let gen_rows: [(PCWSTR, isize, i32); 5] = [
            (w!("Start with Windows (minimized to tray)"), ID_SET_AUTOSTART, 96),
            (w!("Restore last wallpaper on startup"), ID_SET_RESTORE, 136),
            (w!("Pause on battery power"), ID_SET_BATTERY, 176),
            (w!("Pause on fullscreen or maximized window"), ID_SET_FULLSCREEN, 216),
            (w!("Check for updates on startup"), ID_SET_CHECK_UPDATES, 256),
        ];
        for (lbl, id, y) in gen_rows {
            mk_ctrl(0, w!("STATIC"), lbl, WINDOW_STYLE(0x0080), 34, y + 8, 350, 22, 0, f_body);
            mk_ctrl(0, w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 398, y + 4, 46, 26, id, f_body);
        }
        mk_ctrl(0, w!("STATIC"), w!("Settings save atomically and take effect right away."), WINDOW_STYLE(0x0080), 24, 308, 420, 20, ID_SET_INFO_STATIC, f_section);

        // Tab 1: Playback (5 dropdowns + 2 toggles inside Card y=90..374)
        let pb_dds: [(PCWSTR, isize, i32); 5] = [
            (w!("Default mode for new videos"), ID_SET_DEF_MODE, 96),
            (w!("Default video RAM profile"), ID_SET_DEF_PROFILE, 136),
            (w!("Wallpaper brightness"), ID_SET_BRIGHTNESS, 176),
            (w!("Wallpaper opacity"), ID_SET_OPACITY, 216),
            (w!("Max frame rate"), ID_SET_FPS_CAP, 256),
        ];
        for (lbl, id, y) in pb_dds {
            mk_ctrl(1, w!("STATIC"), lbl, WINDOW_STYLE(0x0080), 34, y + 8, 206, 22, 0, f_body);
            mk_ctrl(1, w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 244, y + 3, 202, 30, id, f_body);
        }
        let pb_toggles: [(PCWSTR, isize, i32); 2] = [
            (w!("Play ASCII reveal animation on apply"), ID_SET_APPLY_ANIM, 296),
            (w!("Blue desktop drag-selection box"), ID_SET_SELBOX, 336),
        ];
        for (lbl, id, y) in pb_toggles {
            mk_ctrl(1, w!("STATIC"), lbl, WINDOW_STYLE(0x0080), 34, y + 8, 350, 22, 0, f_body);
            mk_ctrl(1, w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 398, y + 4, 46, 26, id, f_body);
        }

        // Tab 2: Storage
        let storage_info = mk_ctrl(2, w!("STATIC"), w!("Calculating..."), WINDOW_STYLE(0x0080), 34, 108, 412, 110, 0, f_body);
        mk_ctrl(2, w!("BUTTON"), w!("Clear Video Cache"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 20, 246, 152, 34, ID_SET_CLEAR_CACHE, f_body);
        mk_ctrl(2, w!("BUTTON"), w!("Open Data & Logs"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 184, 246, 152, 34, ID_SET_LOGS, f_body);
        mk_ctrl(2, w!("STATIC"), w!("Clearing the video cache removes transcoded MP4 copies only.\r\nYour original wallpapers and library stay untouched."), WINDOW_STYLE(0x0080), 24, 296, 430, 42, ID_SET_INFO_STATIC, f_section);

        // Tab 3: About
        let about_txt = to_wide(&format!(
            "asciiwall  v{}\r\n\r\nNative Win32 live wallpaper engine with Direct3D 11.\r\n\r\nHonest memory reporting:\r\nThis app does NOT use fake working-set trimming.\r\nCommit MB in the main window reflects real allocated memory.\r\n• ASCII (.asc) & Static images: under 25 MB typical.\r\n• 720p HW video: driver ring buffer (~45-65 MB typical).\r\n• 540p SW video: lower RAM (~25-42 MB), higher CPU.",
            updater::CURRENT_VERSION
        ));
        mk_ctrl(3, w!("STATIC"), PCWSTR(about_txt.as_ptr()), WINDOW_STYLE(0x0080), 34, 106, 414, 168, 0, f_body);
        mk_ctrl(3, w!("BUTTON"), w!("Check for Updates"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 20, 298, 152, 34, ID_SET_UPDATE_NOW, f_body);
        mk_ctrl(3, w!("BUTTON"), w!("Open GitHub"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 184, 298, 128, 34, ID_SET_GITHUB, f_body);

        // Bottom actions (always visible, fits well within 488 logical px height!)
        mk_ctrl(usize::MAX, w!("BUTTON"), w!("Cancel"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 276, 404, 88, 32, ID_SET_CANCEL, f_body);
        mk_ctrl(usize::MAX, w!("BUTTON"), w!("Save"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 374, 404, 90, 32, ID_SET_SAVE, f_body);

        st.rows = rows;
        st.storage_info = storage_info;
        sync_settings_tab(st);
        return LRESULT(0);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => {
            let hdc = HDC(wparam.0 as *mut _);
            let dpi = dpi_for(hwnd);
            let sc = |v: i32| v * dpi / 96;
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            FillRect(hdc, &rc, st.brush_bg);

            let card_bot = match st.tab {
                0 => 296,
                1 => 376,
                2 => 232,
                _ => 282,
            };
            let card = RECT { left: sc(20), top: sc(90), right: sc(464), bottom: sc(card_bot) };
            draw_round_box(hdc, card, CLR_CARD, CLR_BORDER, sc(12));

            let div_br = CreateSolidBrush(COLORREF(CLR_BORDER));
            if st.tab == 0 {
                for y in [134, 174, 214, 254] {
                    FillRect(hdc, &RECT { left: sc(34), top: sc(y), right: sc(450), bottom: sc(y) + 1 }, div_br);
                }
            } else if st.tab == 1 {
                for y in [134, 174, 214, 254, 294, 334] {
                    FillRect(hdc, &RECT { left: sc(34), top: sc(y), right: sc(450), bottom: sc(y) + 1 }, div_br);
                }
            }
            let _ = DeleteObject(div_br.into());
            LRESULT(1)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut _);
            let ctrl = HWND(lparam.0 as *mut _);
            let cid = GetDlgCtrlID(ctrl) as isize;
            let mut r = RECT::default();
            let _ = GetWindowRect(ctrl, &mut r);
            let mut pt = [POINT { x: r.left, y: r.top }];
            MapWindowPoints(None, Some(hwnd), &mut pt);
            let dpi = dpi_for(hwnd);
            let sc = |v: i32| v * dpi / 96;
            let card_bot = match st.tab {
                0 => 296,
                1 => 376,
                2 => 232,
                _ => 282,
            };
            let in_card = pt[0].y >= sc(90) && pt[0].y < sc(card_bot);
            let _ = SetTextColor(hdc, COLORREF(if cid == ID_SET_INFO_STATIC { CLR_MUTED } else { CLR_TEXT }));
            if in_card {
                let _ = SetBkColor(hdc, COLORREF(CLR_CARD));
                LRESULT(st.brush_card.0 as isize)
            } else {
                let _ = SetBkColor(hdc, COLORREF(CLR_BG));
                LRESULT(st.brush_bg.0 as isize)
            }
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            let id = dis.CtlID as isize;
            let dpi = dpi_for(hwnd);
            match id {
                ID_SET_TAB_GEN | ID_SET_TAB_PLAY | ID_SET_TAB_STORE | ID_SET_TAB_ABOUT => {
                    let active = (id - ID_SET_TAB_GEN) as usize == st.tab;
                    let fill = if active { CLR_ACCENT } else { CLR_CARD };
                    let bdr = if active { CLR_ACCENT } else { CLR_BORDER };
                    let txt = if active { CLR_WHITE } else { CLR_MUTED };
                    draw_pill_button(dis, CLR_BG, fill, bdr, txt, st.font_body, 10 * dpi / 96);
                }
                ID_SET_AUTOSTART => draw_pill_toggle(dis, st.autostart, CLR_CARD),
                ID_SET_RESTORE => draw_pill_toggle(dis, st.restore_on_startup, CLR_CARD),
                ID_SET_BATTERY => draw_pill_toggle(dis, st.pause_on_battery, CLR_CARD),
                ID_SET_FULLSCREEN => draw_pill_toggle(dis, st.pause_on_fullscreen, CLR_CARD),
                ID_SET_CHECK_UPDATES => draw_pill_toggle(dis, st.check_updates, CLR_CARD),
                ID_SET_APPLY_ANIM => draw_pill_toggle(dis, st.apply_anim, CLR_CARD),
                ID_SET_SELBOX => draw_pill_toggle(dis, st.selection_box, CLR_CARD),
                ID_SET_DEF_MODE => draw_dropdown_button(dis, MODE_LABELS[st.default_mode_idx], st.font_body, CLR_CARD, false),
                ID_SET_DEF_PROFILE => draw_dropdown_button(dis, VideoProfile::from_idx(st.default_profile_idx).label(), st.font_body, CLR_CARD, false),
                ID_SET_BRIGHTNESS => draw_dropdown_button(dis, BRIGHTNESS_OPTS[st.brightness_idx].0, st.font_body, CLR_CARD, false),
                ID_SET_OPACITY => draw_dropdown_button(dis, OPACITY_OPTS[st.opacity_idx].0, st.font_body, CLR_CARD, false),
                ID_SET_FPS_CAP => draw_dropdown_button(dis, FPS_CAP_OPTS[st.fps_cap_idx].0, st.font_body, CLR_CARD, false),
                ID_SET_SAVE => draw_pill_button(dis, CLR_BG, CLR_ACCENT, CLR_ACCENT, CLR_WHITE, st.font_body, 12 * dpi / 96),
                _ => draw_pill_button(dis, CLR_BG, CLR_BTN, CLR_BORDER, CLR_TEXT, st.font_body, 12 * dpi / 96),
            }
            LRESULT(1)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as isize;
            let app = &mut *st.app;
            let flip = |v: &mut bool, cid: isize| {
                *v = !*v;
                if let Ok(h) = GetDlgItem(Some(hwnd), cid as i32) {
                    let _ = InvalidateRect(Some(h), None, false);
                }
            };
            match id {
                ID_SET_TAB_GEN | ID_SET_TAB_PLAY | ID_SET_TAB_STORE | ID_SET_TAB_ABOUT => {
                    st.tab = (id - ID_SET_TAB_GEN) as usize;
                    sync_settings_tab(st);
                }
                ID_SET_AUTOSTART => flip(&mut st.autostart, id),
                ID_SET_RESTORE => flip(&mut st.restore_on_startup, id),
                ID_SET_BATTERY => flip(&mut st.pause_on_battery, id),
                ID_SET_FULLSCREEN => flip(&mut st.pause_on_fullscreen, id),
                ID_SET_CHECK_UPDATES => flip(&mut st.check_updates, id),
                ID_SET_APPLY_ANIM => flip(&mut st.apply_anim, id),
                ID_SET_SELBOX => flip(&mut st.selection_box, id),
                ID_SET_DEF_MODE => {
                    if let Ok(btn) = GetDlgItem(Some(hwnd), id as i32) {
                        show_dark_dropdown(app.inst, hwnd, btn, id, &MODE_LABELS, st.default_mode_idx, st.font_body);
                    }
                }
                ID_SET_DEF_PROFILE => {
                    if let Ok(btn) = GetDlgItem(Some(hwnd), id as i32) {
                        let lbls: Vec<&str> = VideoProfile::ALL.iter().map(|p| p.label()).collect();
                        show_dark_dropdown(app.inst, hwnd, btn, id, &lbls, st.default_profile_idx, st.font_body);
                    }
                }
                ID_SET_BRIGHTNESS => {
                    if let Ok(btn) = GetDlgItem(Some(hwnd), id as i32) {
                        let lbls: Vec<&str> = BRIGHTNESS_OPTS.iter().map(|(l, _)| *l).collect();
                        show_dark_dropdown(app.inst, hwnd, btn, id, &lbls, st.brightness_idx, st.font_body);
                    }
                }
                ID_SET_OPACITY => {
                    if let Ok(btn) = GetDlgItem(Some(hwnd), id as i32) {
                        let lbls: Vec<&str> = OPACITY_OPTS.iter().map(|(l, _)| *l).collect();
                        show_dark_dropdown(app.inst, hwnd, btn, id, &lbls, st.opacity_idx, st.font_body);
                    }
                }
                ID_SET_FPS_CAP => {
                    if let Ok(btn) = GetDlgItem(Some(hwnd), id as i32) {
                        let lbls: Vec<&str> = FPS_CAP_OPTS.iter().map(|(l, _)| *l).collect();
                        show_dark_dropdown(app.inst, hwnd, btn, id, &lbls, st.fps_cap_idx, st.font_body);
                    }
                }
                ID_SET_CLEAR_CACHE => {
                    let freed = clear_screen_cache();
                    sync_settings_tab(st);
                    let msg = format!("Cleared {} of cached video files.", fmt_bytes(freed));
                    set_text(app.status_lbl, &msg);
                }
                ID_SET_LOGS => {
                    let dir = to_wide(&data_dir().to_string_lossy());
                    let _ = ShellExecuteW(Some(hwnd), w!("open"), PCWSTR(dir.as_ptr()), None, None, SW_SHOWNORMAL);
                }
                ID_SET_GITHUB => {
                    let url = to_wide(GITHUB_URL);
                    let _ = ShellExecuteW(Some(hwnd), w!("open"), PCWSTR(url.as_ptr()), None, None, SW_SHOWNORMAL);
                }
                ID_SET_UPDATE_NOW => {
                    set_text(app.status_lbl, "Checking GitHub for updates...");
                    spawn_update_check(app.hwnd, true);
                }
                ID_SET_CANCEL => {
                    let _ = DestroyWindow(hwnd);
                }
                ID_SET_SAVE => {
                    app.config.autostart = st.autostart;
                    app.config.restore_on_startup = st.restore_on_startup;
                    app.config.pause_on_battery = st.pause_on_battery;
                    app.config.pause_on_fullscreen = st.pause_on_fullscreen;
                    app.config.check_updates = st.check_updates;
                    app.config.apply_anim = st.apply_anim;
                    app.config.selection_box = st.selection_box;
                    app.config.default_mode = if st.default_mode_idx == 0 { WallpaperMode::Original } else { WallpaperMode::Ascii };
                    app.config.default_video_profile = VideoProfile::from_idx(st.default_profile_idx);
                    app.config.brightness = BRIGHTNESS_OPTS[st.brightness_idx].1;
                    app.config.opacity = OPACITY_OPTS[st.opacity_idx].1;
                    app.config.fps_cap = FPS_CAP_OPTS[st.fps_cap_idx].1;
                    save_config(&app.config);
                    app.live_opts.update_from_config(&app.config);
                    set_windows_autostart(app.config.autostart);
                    set_text(app.status_lbl, "Settings saved.");
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DROPDOWN_PICK => {
            let cid = wparam.0 as isize;
            let idx = lparam.0 as usize;
            match cid {
                ID_SET_DEF_MODE => st.default_mode_idx = idx.min(MODE_LABELS.len() - 1),
                ID_SET_DEF_PROFILE => st.default_profile_idx = idx.min(VideoProfile::ALL.len() - 1),
                ID_SET_BRIGHTNESS => st.brightness_idx = idx.min(BRIGHTNESS_OPTS.len() - 1),
                ID_SET_OPACITY => st.opacity_idx = idx.min(OPACITY_OPTS.len() - 1),
                ID_SET_FPS_CAP => st.fps_cap_idx = idx.min(FPS_CAP_OPTS.len() - 1),
                _ => {}
            }
            if let Ok(btn) = GetDlgItem(Some(hwnd), cid as i32) {
                let _ = InvalidateRect(Some(btn), None, false);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let app = &mut *st.app;
            app.settings_hwnd = HWND::default();
            if !st.font_title.is_invalid() { let _ = DeleteObject(st.font_title.into()); }
            if !st.font_section.is_invalid() { let _ = DeleteObject(st.font_section.into()); }
            if !st.font_body.is_invalid() { let _ = DeleteObject(st.font_body.into()); }
            if !st.brush_bg.is_invalid() { let _ = DeleteObject(st.brush_bg.into()); }
            if !st.brush_card.is_invalid() { let _ = DeleteObject(st.brush_card.into()); }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn open_settings(state: &mut AppState) {
    if !state.settings_hwnd.is_invalid() && IsWindow(Some(state.settings_hwnd)).as_bool() {
        let _ = SetForegroundWindow(state.settings_hwnd);
        return;
    }
    let class = WNDCLASSW {
        lpfnWndProc: Some(settings_proc),
        hInstance: state.inst,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        hIcon: state.icon_big,
        lpszClassName: w!("asciiwall_settings"),
        ..Default::default()
    };
    RegisterClassW(&class);

    // Compact 496x488 logical px: fits cleanly inside 1366x768 even at 150% DPI.
    let dpi = dpi_for(state.hwnd);
    let w = 496 * dpi / 96;
    let h = 488 * dpi / 96;
    let mut pr = RECT::default();
    let _ = GetWindowRect(state.hwnd, &mut pr);
    let x = (pr.left + ((pr.right - pr.left) - w) / 2).max(12);
    let y = (pr.top + ((pr.bottom - pr.top) - h) / 2).max(12);

    let st = Box::into_raw(Box::new(SettingsState {
        app: state as *mut AppState,
        hwnd: HWND::default(),
        tab: 0,
        autostart: state.config.autostart,
        restore_on_startup: state.config.restore_on_startup,
        pause_on_battery: state.config.pause_on_battery,
        pause_on_fullscreen: state.config.pause_on_fullscreen,
        selection_box: state.config.selection_box,
        apply_anim: state.config.apply_anim,
        check_updates: state.config.check_updates,
        default_mode_idx: if state.config.default_mode == WallpaperMode::Original { 0 } else { 1 },
        default_profile_idx: state.config.default_video_profile.idx(),
        brightness_idx: find_brightness_idx(state.config.brightness),
        opacity_idx: find_opacity_idx(state.config.opacity),
        fps_cap_idx: find_fps_cap_idx(state.config.fps_cap),
        rows: Vec::new(),
        storage_info: HWND::default(),
        font_title: HFONT::default(),
        font_section: HFONT::default(),
        font_body: HFONT::default(),
        brush_bg: HBRUSH::default(),
        brush_card: HBRUSH::default(),
    }));

    if let Ok(shwnd) = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("asciiwall_settings"),
        w!("Settings"),
        WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
        x, y, w, h,
        Some(state.hwnd),
        None,
        Some(state.inst),
        Some(st.cast()),
    ) {
        state.settings_hwnd = shwnd;
        let _ = ShowWindow(shwnd, SW_SHOW);
        let _ = UpdateWindow(shwnd);
    } else {
        drop(Box::from_raw(st));
    }
}

unsafe fn draw_list_item(dis: &DRAWITEMSTRUCT, state: &AppState) {
    let idx = dis.itemID as usize;
    let bg_br = CreateSolidBrush(COLORREF(CLR_SIDEBAR));
    FillRect(dis.hDC, &dis.rcItem, bg_br);
    let _ = DeleteObject(bg_br.into());
    if idx >= state.library.len() {
        return;
    }

    let selected = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let focused = (dis.itemState.0 & ODS_FOCUS.0) != 0;
    let dpi = dpi_for(dis.hwndItem);
    let pad = 4 * dpi / 96;
    if selected {
        let sel_rc = RECT {
            left: dis.rcItem.left + pad,
            top: dis.rcItem.top + 2,
            right: dis.rcItem.right - pad,
            bottom: dis.rcItem.bottom - 2,
        };
        draw_round_box(dis.hDC, sel_rc, CLR_ACCENT, CLR_ACCENT, 10 * dpi / 96);
        if focused {
            draw_focus_ring(dis.hDC, sel_rc, 10 * dpi / 96, dpi);
        }
    }

    let item = &state.library[idx];
    let mut wname: Vec<u16> = item.name.encode_utf16().collect();
    let tag = if direct::is_still_image(&item.source_path) {
        "IMG".to_string()
    } else if item.mode == WallpaperMode::Original {
        item.video_profile.short_tag().to_string()
    } else {
        "ASC".to_string()
    };
    let mut wtag: Vec<u16> = tag.encode_utf16().collect();

    let _ = SetBkMode(dis.hDC, TRANSPARENT);
    let _ = SelectObject(dis.hDC, state.font_body.into());
    let _ = SetTextColor(dis.hDC, COLORREF(if selected { CLR_WHITE } else { CLR_TEXT }));
    let mut rc_left = RECT {
        left: dis.rcItem.left + 12 * dpi / 96,
        top: dis.rcItem.top,
        right: dis.rcItem.right - 54 * dpi / 96,
        bottom: dis.rcItem.bottom,
    };
    let _ = DrawTextW(dis.hDC, &mut wname, &mut rc_left, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);

    let _ = SetTextColor(dis.hDC, COLORREF(if selected { CLR_WHITE } else { CLR_MUTED }));
    let mut rc_right = RECT {
        left: dis.rcItem.right - 52 * dpi / 96,
        top: dis.rcItem.top,
        right: dis.rcItem.right - 12 * dpi / 96,
        bottom: dis.rcItem.bottom,
    };
    let _ = DrawTextW(dis.hDC, &mut wtag, &mut rc_right, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
}

unsafe fn open_main_window(state: &mut AppState) {
    ensure_ui_built(state);
    let _ = ShowWindow(state.hwnd, SW_SHOW);
    let _ = UpdateWindow(state.hwnd);
    let _ = SetForegroundWindow(state.hwnd);
    let _ = SetTimer(Some(state.hwnd), TIMER_TELEMETRY, 2000, None);
    update_telemetry(state);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CREATE {
        apply_dark_titlebar(hwnd);
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let state_ptr = cs.lpCreateParams as *mut AppState;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let state = &mut *state_ptr;
        state.hwnd = hwnd;
        state.inst = cs.hInstance;
        add_tray_icon(state);
        return LRESULT(0);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *state_ptr;

    match msg {
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            let dpi = dpi_for(hwnd);
            mmi.ptMinTrackSize.x = 700 * dpi / 96;
            mmi.ptMinTrackSize.y = 468 * dpi / 96;
            LRESULT(0)
        }
        WM_SIZE => {
            layout_main_window(state);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_TELEMETRY && IsWindowVisible(hwnd).as_bool() {
                update_telemetry(state);
            }
            LRESULT(0)
        }
        WM_DROPFILES_MSG => {
            let hdrop = wparam.0 as isize;
            let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
            let mut buf = vec![0u16; 1024];
            let mut first = true;
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32);
                if len > 0 {
                    let p = PathBuf::from(from_wide(&buf[..len as usize]));
                    add_media_path(state, p, first && count == 1);
                    first = false;
                }
            }
            DragFinish(hdrop);
            LRESULT(0)
        }
        WM_VKEYTOITEM => {
            let vk = (wparam.0 & 0xFFFF) as u16;
            if vk == VK_DELETE.0 {
                remove_selected(state);
                return LRESULT(-2);
            } else if vk == VK_RETURN.0 {
                if let Some(idx) = list_index(state.list_box) {
                    apply_item(state, idx, true);
                }
                return LRESULT(-2);
            }
            LRESULT(-1)
        }
        WM_ERASEBKGND => {
            if !state.ui_built {
                return LRESULT(1);
            }
            let hdc = HDC(wparam.0 as *mut _);
            let dpi = dpi_for(hwnd);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            FillRect(hdc, &rc, state.brush_bg);

            let cw = rc.right - rc.left;
            let side_w = (258 * dpi / 96).min(cw / 3).max(200 * dpi / 96);
            FillRect(hdc, &RECT { left: 0, top: 0, right: side_w, bottom: rc.bottom }, state.brush_sidebar);
            let div_br = CreateSolidBrush(COLORREF(CLR_BORDER));
            FillRect(hdc, &RECT { left: side_w, top: 0, right: side_w + 1, bottom: rc.bottom }, div_br);
            let _ = DeleteObject(div_br.into());
            LRESULT(1)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut _);
            let ctrl = HWND(lparam.0 as *mut _);
            let id = GetDlgCtrlID(ctrl) as isize;
            let txt_clr = if id == ID_PREVIEW_SUB || id == ID_STATUS {
                CLR_MUTED
            } else if id == ID_TELEMETRY {
                match active_path_label() {
                    "Idle" => CLR_MUTED,
                    "SW RGB32" | "Optimizing..." => CLR_WARN,
                    _ => CLR_OK,
                }
            } else {
                CLR_TEXT
            };
            let _ = SetTextColor(hdc, COLORREF(txt_clr));
            if id == ID_LIB_LBL {
                let _ = SetBkColor(hdc, COLORREF(CLR_SIDEBAR));
                LRESULT(state.brush_sidebar.0 as isize)
            } else {
                let _ = SetBkColor(hdc, COLORREF(CLR_BG));
                LRESULT(state.brush_bg.0 as isize)
            }
        }
        WM_CTLCOLORLISTBOX => {
            let hdc = HDC(wparam.0 as *mut _);
            let _ = SetTextColor(hdc, COLORREF(CLR_TEXT));
            let _ = SetBkColor(hdc, COLORREF(CLR_SIDEBAR));
            LRESULT(state.brush_sidebar.0 as isize)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            let dpi = dpi_for(hwnd);
            let id = dis.CtlID as isize;
            let hov = state.hovered_id == id;
            let prs = state.pressed_id == id;
            match id {
                ID_LIST => draw_list_item(dis, state),
                ID_PREVIEW_CARD => draw_preview_card(dis, state),
                ID_MODE_BTN => draw_dropdown_button(dis, MODE_LABELS[state.mode_idx.min(1)], state.font_body, CLR_BG, hov),
                ID_PRESET_BTN => draw_dropdown_button(dis, PRESETS[state.preset_idx.min(PRESETS.len() - 1)].0, state.font_body, CLR_BG, hov),
                ID_PROFILE_BTN => draw_dropdown_button(dis, VideoProfile::from_idx(state.profile_idx).label(), state.font_body, CLR_BG, hov),
                ID_COLOR_BTN => draw_dropdown_button(dis, COLORS[state.color_idx.min(COLORS.len() - 1)].0, state.font_body, CLR_BG, hov),
                ID_PROGRESS => draw_progress_bar(dis, state.progress_pct),
                _ => {
                    let is_disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
                    let fill = if is_disabled {
                        CLR_CARD
                    } else if id == ID_APPLY_BTN {
                        if prs { CLR_ACCENT_PRS } else if hov { CLR_ACCENT_HOV } else { CLR_ACCENT }
                    } else if prs || hov {
                        CLR_BTN_HOVER
                    } else {
                        CLR_BTN
                    };
                    let border = if is_disabled {
                        CLR_BORDER
                    } else if id == ID_APPLY_BTN {
                        fill
                    } else if hov {
                        CLR_POPUP_BDR
                    } else {
                        CLR_BORDER
                    };
                    let parent_bg = if id == ID_ADD_BTN || id == ID_REMOVE_BTN { CLR_SIDEBAR } else { CLR_BG };
                    let txt = if is_disabled { CLR_DIS_TXT } else if id == ID_APPLY_BTN { CLR_WHITE } else { CLR_TEXT };
                    draw_pill_button(dis, parent_bg, fill, border, txt, state.font_body, 12 * dpi / 96);
                }
            }
            LRESULT(1)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as isize;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match id {
                ID_ADD_BTN => {
                    if !state.converting {
                        if let Some(p) = pick_media_file(state.hwnd) {
                            add_media_path(state, p, true);
                        }
                    }
                }
                ID_REMOVE_BTN => remove_selected(state),
                ID_LIST if code == LBN_SELCHANGE => sync_right_panel(state),
                ID_LIST if code == LBN_DBLCLK => {
                    if let Some(idx) = list_index(state.list_box) {
                        apply_item(state, idx, true);
                    }
                }
                ID_MODE_BTN => {
                    show_dark_dropdown(state.inst, hwnd, state.mode_btn, ID_MODE_BTN, &MODE_LABELS, state.mode_idx, state.font_body);
                }
                ID_PRESET_BTN => {
                    let lbls: Vec<&str> = PRESETS.iter().map(|(l, _, _, _)| *l).collect();
                    show_dark_dropdown(state.inst, hwnd, state.preset_btn, ID_PRESET_BTN, &lbls, state.preset_idx, state.font_body);
                }
                ID_PROFILE_BTN => {
                    let lbls: Vec<&str> = VideoProfile::ALL.iter().map(|p| p.label()).collect();
                    show_dark_dropdown(state.inst, hwnd, state.profile_btn, ID_PROFILE_BTN, &lbls, state.profile_idx, state.font_body);
                }
                ID_COLOR_BTN => {
                    let lbls: Vec<&str> = COLORS.iter().map(|(l, _)| *l).collect();
                    show_dark_dropdown(state.inst, hwnd, state.color_btn, ID_COLOR_BTN, &lbls, state.color_idx, state.font_body);
                }
                ID_APPLY_BTN => {
                    if let Some(idx) = list_index(state.list_box) {
                        apply_item(state, idx, true);
                    }
                }
                ID_PAUSE_BTN => {
                    if let Some(ref p) = state.player {
                        let next = !p.is_paused();
                        p.set_paused(next);
                        set_text(state.pause_btn, if next { "Resume" } else { "Pause" });
                        set_text(state.status_lbl, if next { "Paused." } else { "Playing." });
                    }
                }
                ID_STOP_BTN => stop_wallpaper(state),
                ID_CANCEL_BTN => {
                    if let Some(ref c) = state.cancel_flag {
                        c.store(true, Ordering::Relaxed);
                        set_text(state.status_lbl, "Cancelling...");
                    }
                }
                ID_SETTINGS_BTN => open_settings(state),
                x if x == ID_TRAY_OPEN as isize => open_main_window(state),
                x if x == ID_TRAY_PAUSE as isize => {
                    if let Some(ref p) = state.player {
                        let next = !p.is_paused();
                        p.set_paused(next);
                        if state.ui_built {
                            set_text(state.pause_btn, if next { "Resume" } else { "Pause" });
                        }
                    }
                }
                x if x == ID_TRAY_STOP as isize => stop_wallpaper(state),
                x if x == ID_TRAY_EXIT as isize => {
                    stop_wallpaper(state);
                    remove_tray_icon(state);
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DROPDOWN_PICK => {
            let cid = wparam.0 as isize;
            let picked = lparam.0 as usize;
            if let Some(idx) = list_index(state.list_box) {
                match cid {
                    ID_MODE_BTN => {
                        state.mode_idx = picked.min(1);
                        state.library[idx].mode = if state.mode_idx == 0 { WallpaperMode::Original } else { WallpaperMode::Ascii };
                        save_library(&state.library);
                        refresh_list(state, Some(idx));
                        sync_right_panel(state);
                    }
                    ID_PRESET_BTN => {
                        let p = picked.min(PRESETS.len() - 1);
                        state.preset_idx = p;
                        if state.library[idx].preset_idx != p {
                            state.library[idx].preset_idx = p;
                            state.library[idx].asc_path = None;
                            save_library(&state.library);
                        }
                        let _ = InvalidateRect(Some(state.preset_btn), None, false);
                    }
                    ID_PROFILE_BTN => {
                        let prof = VideoProfile::from_idx(picked);
                        state.profile_idx = prof.idx();
                        state.library[idx].video_profile = prof;
                        save_library(&state.library);
                        refresh_list(state, Some(idx));
                        let _ = InvalidateRect(Some(state.profile_btn), None, false);
                    }
                    ID_COLOR_BTN => {
                        let c = picked.min(COLORS.len() - 1);
                        state.color_idx = c;
                        state.library[idx].color_idx = c;
                        save_library(&state.library);
                        let _ = InvalidateRect(Some(state.color_btn), None, false);
                        if state.player.is_some() && state.library[idx].mode == WallpaperMode::Ascii {
                            apply_item(state, idx, false);
                        }
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_THUMB_READY => {
            let res = Box::from_raw(lparam.0 as *mut ThumbResult);
            if state.pending_thumb.as_ref() == Some(&res.path) {
                state.pending_thumb = None;
            }
            if let Some(info) = res.info {
                state.media_meta.insert(res.path.clone(), info);
            }
            if let Some((w, h, pixels)) = res.thumb {
                if state.ui_built {
                    let hbm = create_bgra_bitmap(w, h, &pixels);
                    if !hbm.is_invalid() {
                        if let Some((old, _, _)) = state.thumbs.insert(res.path.clone(), (hbm, w, h)) {
                            if !old.is_invalid() {
                                let _ = DeleteObject(old.into());
                            }
                        }
                    }
                }
            }
            if state.ui_built {
                if let Some(idx) = list_index(state.list_box) {
                    if state.library[idx].source_path == res.path {
                        sync_right_panel(state);
                    }
                }
            }
            LRESULT(0)
        }
        WM_PACK_PROGRESS => {
            let val = wparam.0 as u32;
            let is_opt = lparam.0 == 1;
            state.progress_pct = if is_opt { val.clamp(5, 95) } else { ((val % 250) * 100 / 250).max(5) };
            if state.ui_built {
                let _ = InvalidateRect(Some(state.progress_bar), None, false);
                if !is_opt {
                    set_text(state.status_lbl, &format!("Converting... {val} frames processed"));
                }
            }
            LRESULT(0)
        }
        WM_OPT_DONE => {
            let res = Box::from_raw(lparam.0 as *mut PackResult);
            state.converting = false;
            state.cancel_flag = None;
            state.progress_pct = 0;
            if state.ui_built {
                let _ = ShowWindow(state.progress_bar, SW_HIDE);
                let _ = ShowWindow(state.cancel_btn, SW_HIDE);
                let _ = EnableWindow(state.apply_btn, true);
                let _ = EnableWindow(state.add_btn, true);
            }
            match res.outcome {
                Ok(play_path) => {
                    if res.item_idx < state.library.len() {
                        start_original_direct(state, res.item_idx, &play_path, true);
                    }
                }
                Err(err) => {
                    set_active_path(play::PATH_IDLE);
                    if err == "cancelled" {
                        set_text(state.status_lbl, "Optimization cancelled.");
                    } else if res.item_idx < state.library.len() {
                        set_text(state.status_lbl, &format!("Optimize failed ({err}) — playing original."));
                        let src = state.library[res.item_idx].source_path.clone();
                        start_original_direct(state, res.item_idx, &src, true);
                    }
                }
            }
            LRESULT(0)
        }
        WM_PACK_DONE => {
            let res = Box::from_raw(lparam.0 as *mut PackResult);
            state.converting = false;
            state.cancel_flag = None;
            state.progress_pct = 0;
            if state.ui_built {
                let _ = ShowWindow(state.progress_bar, SW_HIDE);
                let _ = ShowWindow(state.cancel_btn, SW_HIDE);
                let _ = EnableWindow(state.apply_btn, true);
                let _ = EnableWindow(state.add_btn, true);
            }
            match res.outcome {
                Ok(asc_path) => {
                    if res.item_idx < state.library.len() {
                        state.library[res.item_idx].asc_path = Some(asc_path);
                        save_library(&state.library);
                        apply_item(state, res.item_idx, true);
                    }
                }
                Err(err) => set_text(state.status_lbl, &format!("Conversion: {err}")),
            }
            LRESULT(0)
        }
        WM_TRAY => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONDBLCLK || ev == WM_LBUTTONUP {
                open_main_window(state);
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(state);
            }
            LRESULT(0)
        }
        WM_UPDATE_CHECK_DONE => {
            let boxed = Box::from_raw(lparam.0 as *mut (bool, Result<Option<UpdateInfo>, String>));
            let (manual, res) = *boxed;
            match res {
                Ok(Some(info)) => {
                    let msg = to_wide(&format!(
                        "asciiwall {} is available (you have v{}).\n\nDownload and install it now?",
                        info.version,
                        updater::CURRENT_VERSION
                    ));
                    if MessageBoxW(Some(hwnd), PCWSTR(msg.as_ptr()), w!("Update Available"), MB_YESNO | MB_ICONINFORMATION) == IDYES {
                        if state.ui_built {
                            set_text(state.status_lbl, &format!("Downloading {}...", info.version));
                        }
                        let hwnd_val = hwnd.0 as isize;
                        std::thread::spawn(move || {
                            let dl = updater::download_and_launch_update(&info);
                            let payload = Box::into_raw(Box::new(dl));
                            let _ = PostMessageW(
                                Some(HWND(hwnd_val as *mut _)),
                                WM_UPDATE_INSTALL_DONE,
                                WPARAM(0),
                                LPARAM(payload as isize),
                            );
                        });
                    }
                }
                Ok(None) => {
                    if manual {
                        let msg = to_wide(&format!("You're up to date!\n\nCurrent version: v{}", updater::CURRENT_VERSION));
                        let _ = MessageBoxW(Some(hwnd), PCWSTR(msg.as_ptr()), w!("asciiwall Updater"), MB_OK | MB_ICONINFORMATION);
                        set_text(state.status_lbl, "Up to date.");
                    }
                }
                Err(err) => {
                    if manual {
                        let msg = to_wide(&format!("Update check failed: {err}"));
                        let _ = MessageBoxW(Some(hwnd), PCWSTR(msg.as_ptr()), w!("asciiwall Updater"), MB_OK | MB_ICONWARNING);
                        set_text(state.status_lbl, &format!("Update check failed: {err}"));
                    }
                }
            }
            LRESULT(0)
        }
        WM_UPDATE_INSTALL_DONE => {
            let res = Box::from_raw(lparam.0 as *mut Result<(), String>);
            match *res {
                Ok(()) => {
                    stop_wallpaper(state);
                    remove_tray_icon(state);
                    let _ = DestroyWindow(hwnd);
                }
                Err(err) => {
                    let msg = to_wide(&format!("Update failed: {err}"));
                    let _ = MessageBoxW(Some(hwnd), PCWSTR(msg.as_ptr()), w!("asciiwall Updater"), MB_OK | MB_ICONWARNING);
                    if state.ui_built {
                        set_text(state.status_lbl, &format!("Update failed: {err}"));
                    }
                }
            }
            LRESULT(0)
        }
        WM_SHOW_EXISTING => {
            open_main_window(state);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = KillTimer(Some(hwnd), TIMER_TELEMETRY);
            let _ = ShowWindow(hwnd, SW_HIDE);
            if !state.settings_hwnd.is_invalid() && IsWindow(Some(state.settings_hwnd)).as_bool() {
                let _ = DestroyWindow(state.settings_hwnd);
            }
            free_ui_resources(state);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), TIMER_TELEMETRY);
            stop_wallpaper(state);
            remove_tray_icon(state);
            free_ui_resources(state);
            if !state.icon_big.is_invalid() { let _ = DestroyIcon(state.icon_big); }
            if !state.icon_small.is_invalid() { let _ = DestroyIcon(state.icon_small); }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(state_ptr));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn run_app(autostart: bool) -> Result<(), Error> {
    unsafe {
        let mname = w!("Local\\asciiwall_single_instance");
        let mutex = CreateMutexW(std::ptr::null(), 0, mname.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !autostart {
                if let Ok(existing) = FindWindowW(w!("asciiwall_ui"), w!("asciiwall")) {
                    let _ = PostMessageW(Some(existing), WM_SHOW_EXISTING, WPARAM(0), LPARAM(0));
                }
            }
            if !mutex.is_invalid() {
                let _ = CloseHandle(mutex);
            }
            return Ok(());
        }
        let _keep_mutex = mutex;

        let _ = cleanup_orphaned_parts();
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);

        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: w!("asciiwall_ui"),
            ..Default::default()
        };
        RegisterClassW(&class);

        let dpi = GetDpiForSystem() as i32;
        let width = 780 * dpi / 96;
        let height = 504 * dpi / 96;
        let x = (GetSystemMetrics(SM_CXSCREEN) - width) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - height) / 2;

        let config = load_config();
        let live_opts = Arc::new(LiveOptions::from_config(&config));
        let library = load_library(config.default_video_profile);
        let cpu = CpuSampler::new();
        let ff_ok = ffmpeg_available();

        let state = Box::new(AppState {
            hwnd: HWND::default(),
            inst,
            ui_built: false,
            settings_hwnd: HWND::default(),
            lib_lbl: HWND::default(),
            list_box: HWND::default(),
            add_btn: HWND::default(),
            remove_btn: HWND::default(),
            preview_card: HWND::default(),
            preview_lbl: HWND::default(),
            preview_sub: HWND::default(),
            mode_lbl: HWND::default(),
            mode_btn: HWND::default(),
            preset_lbl: HWND::default(),
            preset_btn: HWND::default(),
            profile_btn: HWND::default(),
            color_lbl: HWND::default(),
            color_btn: HWND::default(),
            apply_btn: HWND::default(),
            pause_btn: HWND::default(),
            stop_btn: HWND::default(),
            progress_bar: HWND::default(),
            cancel_btn: HWND::default(),
            telemetry_lbl: HWND::default(),
            settings_btn: HWND::default(),
            status_lbl: HWND::default(),
            font_title: HFONT::default(),
            font_body: HFONT::default(),
            font_sub: HFONT::default(),
            font_mono: HFONT::default(),
            brush_bg: HBRUSH::default(),
            brush_sidebar: HBRUSH::default(),
            brush_card: HBRUSH::default(),
            icon_big: HICON::default(),
            icon_small: HICON::default(),
            mode_idx: 0,
            preset_idx: 0,
            profile_idx: config.default_video_profile.idx(),
            color_idx: 0,
            progress_pct: 0,
            hovered_id: 0,
            pressed_id: 0,
            thumbs: HashMap::new(),
            media_meta: HashMap::new(),
            pending_thumb: None,
            cpu,
            telemetry_text: String::new(),
            ffmpeg_ok: ff_ok,
            config,
            live_opts,
            library,
            player: None,
            converting: false,
            cancel_flag: None,
            tray_added: false,
        });
        let state_ptr = Box::into_raw(state);

        let _hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("asciiwall_ui"),
            w!("asciiwall"),
            WS_OVERLAPPEDWINDOW,
            x, y, width, height,
            None,
            None,
            Some(inst),
            Some(state_ptr.cast()),
        )?;

        let state = &mut *state_ptr;
        if state.config.check_updates {
            spawn_update_check(state.hwnd, false);
        }
        if autostart {
            if state.config.restore_on_startup {
                if let Some(src) = state.config.last_source.clone() {
                    if let Some(idx) = state.library.iter().position(|it| it.source_path == src) {
                        apply_item(state, idx, true);
                    } else if let Some(asc) = state.config.last_asc.clone() {
                        if asc.is_file() {
                            let animate = state.config.apply_anim;
                            if animate {
                                play::minimize_all_windows();
                            }
                            let color = COLORS[state.config.last_color.min(COLORS.len() - 1)].1;
                            if let Ok(handle) = play::spawn(
                                asc.to_string_lossy().into_owned(),
                                color,
                                Arc::clone(&state.live_opts),
                                animate,
                            ) {
                                state.player = Some(handle);
                            }
                        }
                    }
                }
            }
        } else {
            open_main_window(state);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}
