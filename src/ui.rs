//! Apple-style dark native Win32 UI with custom dark dropdowns, pill toggles,
//! embedded icon, live settings, tray icon, background conversion, and fast lazy autostart.

use std::path::PathBuf;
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
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, DRAWITEMSTRUCT, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, ODS_DISABLED,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_ESCAPE,
    VK_RETURN, VK_UP,
};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{
    asc_cache_for, data_dir, load_config, load_library, save_config, save_library,
    screen_opt_cache_for, set_windows_autostart, AppConfig, LibraryItem, LiveOptions,
    WallpaperMode,
};
use crate::direct;
use crate::pack::{self, Error};
use crate::play::{self, PlayHandle};
use crate::updater::{self, UpdateInfo};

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

const ID_TRAY_OPEN: usize = 201;
const ID_TRAY_PAUSE: usize = 202;
const ID_TRAY_STOP: usize = 203;
const ID_TRAY_EXIT: usize = 204;

const ID_SET_AUTOSTART: isize = 301;
const ID_SET_RESTORE: isize = 302;
const ID_SET_BATTERY: isize = 303;
const ID_SET_FULLSCREEN: isize = 304;
const ID_SET_DEF_MODE: isize = 305;
const ID_SET_BRIGHTNESS: isize = 306;
const ID_SET_OPACITY: isize = 307;
const ID_SET_FPS_CAP: isize = 308;
const ID_SET_SELBOX: isize = 309;
const ID_SET_LOGS: isize = 311;
const ID_SET_CANCEL: isize = 312;
const ID_SET_SAVE: isize = 313;
const ID_SET_TITLE: isize = 314;
const ID_SET_SW_DECODE: isize = 315;
const ID_SET_APPLY_ANIM: isize = 316;
const ID_SET_CHECK_UPDATES: isize = 317;
const ID_SET_UPDATE_NOW: isize = 318;
const ID_SET_MATCH_RES: isize = 319;

const WM_PACK_PROGRESS: u32 = WM_APP + 1;
const WM_PACK_DONE: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 3;
const WM_DROPDOWN_PICK: u32 = WM_APP + 4;
const WM_SHOW_EXISTING: u32 = WM_APP + 10;
const WM_UPDATE_CHECK_DONE: u32 = WM_APP + 11;
const WM_UPDATE_INSTALL_DONE: u32 = WM_APP + 12;
const WM_OPT_DONE: u32 = WM_APP + 13;

const CLR_BG: u32 = 0x001E_1C1C;          // #1C1C1E macOS dark window base
const CLR_SIDEBAR: u32 = 0x0025_2222;     // #222225 macOS sidebar surface
const CLR_CARD: u32 = 0x002E_2C2C;        // #2C2C2E macOS inset grouped card / dropdown
const CLR_BTN: u32 = 0x003C_3A3A;         // #3A3A3C secondary button / hover
const CLR_TOGGLE_OFF: u32 = 0x004A_4848;  // #48484A inactive toggle track
const CLR_TEXT: u32 = 0x00F7_F5F5;        // #F5F5F7 primary text
const CLR_MUTED: u32 = 0x00A8_A19E;       // #9EA1A8 muted secondary label
const CLR_ACCENT: u32 = 0x00FF_840A;      // #0A84FF Apple systemBlue
const CLR_BORDER: u32 = 0x003A_3838;      // #38383A hairline divider
const CLR_POPUP_BDR: u32 = 0x004F_4D4A;   // #4A4D4F popup border
const CLR_WHITE: u32 = 0x00FF_FFFF;

const MODE_LABELS: [&str; 2] = ["Original", "ASCII"];

const PRESETS: [(&str, u16, u16, u16); 7] = [
    ("Ultra Crisp 4K-Like (320x90 @ 20 fps)", 320, 90, 20),
    ("8K-Like Detail (480x135 @ 24 fps)", 480, 135, 24),
    ("16K-Like Ultra (640x180 @ 24 fps)", 640, 180, 24),
    ("32K-Like Extreme (960x270 @ 24 fps)", 960, 270, 24),
    ("Balanced (240x67 @ 15 fps)", 240, 67, 15),
    ("Smooth Motion (240x67 @ 30 fps)", 240, 67, 30),
    ("Low CPU (160x45 @ 12 fps)", 160, 45, 12),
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

struct PackResult {
    item_idx: usize,
    outcome: Result<PathBuf, String>,
}

struct PopupState {
    owner: HWND,
    control_id: isize,
    items: Vec<String>,
    selected: usize,
    hovered: usize,
    row_h: i32,
    tracking_mouse: bool,
    font: HFONT,
}

struct SettingsState {
    app: *mut AppState,
    hwnd: HWND,
    autostart: bool,
    restore_on_startup: bool,
    pause_on_battery: bool,
    pause_on_fullscreen: bool,
    selection_box: bool,
    sw_decode: bool,
    apply_anim: bool,
    check_updates: bool,
    match_screen_res: bool,
    default_mode_idx: usize,
    brightness_idx: usize,
    opacity_idx: usize,
    fps_cap_idx: usize,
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
    preview_lbl: HWND,
    preview_sub: HWND,
    mode_lbl: HWND,
    mode_btn: HWND,
    preset_lbl: HWND,
    preset_btn: HWND,
    color_lbl: HWND,
    color_btn: HWND,
    apply_btn: HWND,
    pause_btn: HWND,
    stop_btn: HWND,
    progress_bar: HWND,
    cancel_btn: HWND,
    settings_btn: HWND,
    status_lbl: HWND,

    font_title: HFONT,
    font_body: HFONT,
    font_sub: HFONT,
    brush_bg: HBRUSH,
    brush_sidebar: HBRUSH,
    brush_card: HBRUSH,
    icon_big: HICON,
    icon_small: HICON,

    mode_idx: usize,
    preset_idx: usize,
    color_idx: usize,
    progress_pct: u32,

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
        SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(small.0 as isize)),
        );
    }
}

unsafe fn make_font(dpi: i32, pt: i32, weight: i32) -> HFONT {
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
        w!("Segoe UI"),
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

unsafe fn draw_dropdown_button(dis: &DRAWITEMSTRUCT, text: &str, font: HFONT, parent_bg: u32) {
    let bg_br = CreateSolidBrush(COLORREF(parent_bg));
    FillRect(dis.hDC, &dis.rcItem, bg_br);
    let _ = DeleteObject(bg_br.into());

    let dpi = GetDpiForSystem() as i32;
    let rad = 10 * dpi / 96;
    let is_disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
    let is_pressed = (dis.itemState.0 & 0x0001) != 0;
    let fill = if is_pressed { CLR_BTN } else { CLR_CARD };
    let border = if is_pressed { CLR_POPUP_BDR } else { CLR_BORDER };
    draw_round_box(dis.hDC, dis.rcItem, fill, border, rad);

    let mut wtxt: Vec<u16> = text.encode_utf16().collect();
    let _ = SetBkMode(dis.hDC, TRANSPARENT);
    let _ = SetTextColor(dis.hDC, COLORREF(if is_disabled { CLR_MUTED } else { CLR_TEXT }));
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
    draw_chevron(dis.hDC, cx, cy, 4 * dpi / 96, if is_disabled { CLR_BORDER } else { CLR_MUTED });
}

unsafe fn draw_pill_toggle(dis: &DRAWITEMSTRUCT, on: bool, parent_bg: u32) {
    let bg_br = CreateSolidBrush(COLORREF(parent_bg));
    FillRect(dis.hDC, &dis.rcItem, bg_br);
    let _ = DeleteObject(bg_br.into());

    let h = dis.rcItem.bottom - dis.rcItem.top;
    let w = dis.rcItem.right - dis.rcItem.left;
    let dpi = GetDpiForSystem() as i32;
    let tw = 42 * dpi / 96;
    let th = 24 * dpi / 96;
    let tx = dis.rcItem.left + (w - tw).max(0);
    let ty = dis.rcItem.top + (h - th) / 2;

    let track_clr = if on { CLR_ACCENT } else { CLR_TOGGLE_OFF };
    draw_round_box(
        dis.hDC,
        RECT { left: tx, top: ty, right: tx + tw, bottom: ty + th },
        track_clr,
        track_clr,
        th,
    );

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

    draw_round_box(dis.hDC, dis.rcItem, fill, border, radius);

    let mut buf = [0u16; 64];
    let len = GetWindowTextW(dis.hwndItem, &mut buf) as usize;
    let _ = SetBkMode(dis.hDC, TRANSPARENT);
    let _ = SetTextColor(dis.hDC, COLORREF(text_clr));
    let _ = SelectObject(dis.hDC, font.into());
    let mut rc = dis.rcItem;
    let _ = DrawTextW(dis.hDC, &mut buf[..len], &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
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
            let dpi = GetDpiForSystem() as i32;
            let pad = 5 * dpi / 96;

            let bg_br = CreateSolidBrush(COLORREF(CLR_CARD));
            FillRect(hdc, &rc, bg_br);
            let _ = DeleteObject(bg_br.into());

            // Subtle outer border for the floating popup list.
            let bpen = CreatePen(PS_SOLID, 1, COLORREF(CLR_POPUP_BDR));
            let ob = SelectObject(hdc, GetStockObject(NULL_BRUSH));
            let op = SelectObject(hdc, bpen.into());
            let _ = Rectangle(hdc, rc.left, rc.top, rc.right, rc.bottom);
            SelectObject(hdc, op);
            SelectObject(hdc, ob);
            let _ = DeleteObject(bpen.into());

            let _ = SetBkMode(hdc, TRANSPARENT);
            let _ = SelectObject(hdc, st.font.into());
            for (i, label) in st.items.iter().enumerate() {
                let top = pad + (i as i32) * st.row_h;
                let item_rc = RECT {
                    left: pad,
                    top,
                    right: rc.right - pad,
                    bottom: top + st.row_h,
                };
                let is_hov = i == st.hovered;
                let is_sel = i == st.selected;
                if is_hov {
                    draw_round_box(hdc, item_rc, CLR_ACCENT, CLR_ACCENT, 8 * dpi / 96);
                }
                if is_sel {
                    draw_checkmark(
                        hdc,
                        item_rc.left + 12 * dpi / 96,
                        (item_rc.top + item_rc.bottom) / 2,
                        4 * dpi / 96,
                        CLR_TEXT,
                    );
                }
                let mut wlbl: Vec<u16> = label.encode_utf16().collect();
                let _ = SetTextColor(hdc, COLORREF(CLR_TEXT));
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
            let dpi = GetDpiForSystem() as i32;
            let pad = 5 * dpi / 96;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if y >= pad {
                let idx = ((y - pad) / st.row_h) as usize;
                if idx < st.items.len() && idx != st.hovered {
                    st.hovered = idx;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        0x02A3 /* WM_MOUSELEAVE */ => {
            st.tracking_mouse = false;
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let dpi = GetDpiForSystem() as i32;
            let pad = 5 * dpi / 96;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if y >= pad {
                let idx = ((y - pad) / st.row_h) as usize;
                if idx < st.items.len() {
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
                let _ = InvalidateRect(Some(hwnd), None, false);
            } else if vk == VK_DOWN.0 && st.hovered + 1 < st.items.len() {
                st.hovered += 1;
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

    let dpi = GetDpiForSystem() as i32;
    let pad = 5 * dpi / 96;
    let row_h = 28 * dpi / 96;
    let mut ar = RECT::default();
    let _ = GetWindowRect(anchor, &mut ar);
    let w = ar.right - ar.left;
    let h = pad * 2 + (items.len() as i32) * row_h;
    let sh = GetSystemMetrics(SM_CYSCREEN);
    let x = ar.left;
    let y = if ar.bottom + 4 + h <= sh - 8 {
        ar.bottom + 4
    } else {
        (ar.top - h - 4).max(4)
    };

    let st = Box::into_raw(Box::new(PopupState {
        owner,
        control_id,
        items: items.iter().map(|s| (*s).to_string()).collect(),
        selected: selected.min(items.len().saturating_sub(1)),
        hovered: selected.min(items.len().saturating_sub(1)),
        row_h,
        tracking_mouse: false,
        font,
    }));

    if let Ok(pw) = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        w!("asciiwall_popup"),
        w!(""),
        WS_POPUP | WS_VISIBLE,
        x,
        y,
        w,
        h,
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

    if state.font_title.is_invalid() || state.font_body.is_invalid() || state.font_sub.is_invalid() {
        let dpi = GetDpiForSystem() as i32;
        state.font_title = make_font(dpi, 13, 600);
        state.font_body = make_font(dpi, 9, 400);
        state.font_sub = make_font(dpi, 8, 400);
        for &ctrl in &[
            state.list_box,
            state.add_btn,
            state.remove_btn,
            state.mode_lbl,
            state.mode_btn,
            state.preset_lbl,
            state.preset_btn,
            state.color_lbl,
            state.color_btn,
            state.apply_btn,
            state.pause_btn,
            state.stop_btn,
            state.cancel_btn,
            state.settings_btn,
            state.status_lbl,
        ] {
            if !ctrl.is_invalid() {
                SendMessageW(
                    ctrl,
                    WM_SETFONT,
                    Some(WPARAM(state.font_body.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }
        if !state.lib_lbl.is_invalid() {
            SendMessageW(
                state.lib_lbl,
                WM_SETFONT,
                Some(WPARAM(state.font_title.0 as usize)),
                Some(LPARAM(1)),
            );
        }
        if !state.preview_lbl.is_invalid() {
            SendMessageW(
                state.preview_lbl,
                WM_SETFONT,
                Some(WPARAM(state.font_title.0 as usize)),
                Some(LPARAM(1)),
            );
        }
        if !state.preview_sub.is_invalid() {
            SendMessageW(
                state.preview_sub,
                WM_SETFONT,
                Some(WPARAM(state.font_sub.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
}

unsafe fn free_ui_resources(state: &mut AppState) {
    if !state.font_title.is_invalid() {
        let _ = DeleteObject(state.font_title.into());
        state.font_title = HFONT::default();
    }
    if !state.font_body.is_invalid() {
        let _ = DeleteObject(state.font_body.into());
        state.font_body = HFONT::default();
    }
    if !state.font_sub.is_invalid() {
        let _ = DeleteObject(state.font_sub.into());
        state.font_sub = HFONT::default();
    }
    if !state.brush_bg.is_invalid() {
        let _ = DeleteObject(state.brush_bg.into());
        state.brush_bg = HBRUSH::default();
    }
    if !state.brush_sidebar.is_invalid() {
        let _ = DeleteObject(state.brush_sidebar.into());
        state.brush_sidebar = HBRUSH::default();
    }
    if !state.brush_card.is_invalid() {
        let _ = DeleteObject(state.brush_card.into());
        state.brush_card = HBRUSH::default();
    }
}

unsafe fn ensure_ui_built(state: &mut AppState) {
    if state.ui_built {
        ensure_ui_resources(state);
        return;
    }
    state.ui_built = true;
    ensure_ui_resources(state);

    let hwnd = state.hwnd;
    let inst = state.inst;
    let dpi = GetDpiForSystem() as i32;
    let sc = |v: i32| v * dpi / 96;

    let create = |class: PCWSTR, text: PCWSTR, style: WINDOW_STYLE, x: i32, y: i32, w: i32, h: i32, id: isize| -> HWND {
        let hw = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            text,
            WS_CHILD | WS_VISIBLE | style,
            sc(x),
            sc(y),
            sc(w),
            sc(h),
            Some(hwnd),
            Some(HMENU(id as *mut _)),
            Some(inst),
            None,
        )
        .unwrap_or_default();
        SendMessageW(hw, WM_SETFONT, Some(WPARAM(state.font_body.0 as usize)), Some(LPARAM(1)));
        hw
    };

    // Left sidebar: Wallpapers library
    state.lib_lbl = create(w!("STATIC"), w!("Wallpapers"), WINDOW_STYLE(0), 22, 18, 228, 26, ID_LIB_LBL);
    SendMessageW(state.lib_lbl, WM_SETFONT, Some(WPARAM(state.font_title.0 as usize)), Some(LPARAM(1)));

    state.list_box = create(
        w!("LISTBOX"),
        w!(""),
        WINDOW_STYLE(LBS_NOTIFY as u32 | LBS_OWNERDRAWFIXED as u32 | LBS_NOINTEGRALHEIGHT as u32)
            | WS_VSCROLL
            | WS_TABSTOP,
        14,
        52,
        244,
        282,
        ID_LIST,
    );
    SendMessageW(state.list_box, LB_SETITEMHEIGHT, Some(WPARAM(0)), Some(LPARAM(sc(32) as isize)));
    state.add_btn = create(w!("BUTTON"), w!("+ Add"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 14, 346, 116, 34, ID_ADD_BTN);
    state.remove_btn = create(w!("BUTTON"), w!("Remove"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 142, 346, 116, 34, ID_REMOVE_BTN);

    // Right detail pane
    state.preview_lbl = create(w!("STATIC"), w!("No wallpaper selected"), WINDOW_STYLE(0x0000_4080), 296, 18, 400, 26, ID_PREVIEW_LBL); // SS_ENDELLIPSIS | SS_NOPREFIX
    SendMessageW(state.preview_lbl, WM_SETFONT, Some(WPARAM(state.font_title.0 as usize)), Some(LPARAM(1)));
    state.preview_sub = create(w!("STATIC"), w!("Click + Add to choose a video, GIF, or image."), WINDOW_STYLE(0), 296, 46, 400, 20, ID_PREVIEW_SUB);
    SendMessageW(state.preview_sub, WM_SETFONT, Some(WPARAM(state.font_sub.0 as usize)), Some(LPARAM(1)));

    state.mode_lbl = create(w!("STATIC"), w!("Mode"), WINDOW_STYLE(0), 296, 86, 72, 24, ID_MODE_LBL);
    state.mode_btn = create(w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 372, 80, 322, 32, ID_MODE_BTN);

    state.preset_lbl = create(w!("STATIC"), w!("Quality"), WINDOW_STYLE(0), 296, 128, 72, 24, ID_PRESET_LBL);
    state.preset_btn = create(w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 372, 122, 322, 32, ID_PRESET_BTN);

    state.color_lbl = create(w!("STATIC"), w!("Color"), WINDOW_STYLE(0), 296, 170, 72, 24, ID_COLOR_LBL);
    state.color_btn = create(w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 372, 164, 322, 32, ID_COLOR_BTN);

    state.apply_btn = create(w!("BUTTON"), w!("Apply"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 296, 218, 124, 36, ID_APPLY_BTN);
    state.pause_btn = create(w!("BUTTON"), w!("Pause"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_DISABLED | WS_TABSTOP, 432, 218, 124, 36, ID_PAUSE_BTN);
    state.stop_btn = create(w!("BUTTON"), w!("Stop"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_DISABLED | WS_TABSTOP, 568, 218, 126, 36, ID_STOP_BTN);

    // Custom dark rounded progress bar + cancel button
    state.progress_bar = create(w!("BUTTON"), w!(""), WINDOW_STYLE(BS_OWNERDRAW as u32), 296, 276, 286, 12, ID_PROGRESS);
    state.cancel_btn = create(w!("BUTTON"), w!("Cancel"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 594, 266, 100, 32, ID_CANCEL_BTN);
    let _ = ShowWindow(state.progress_bar, SW_HIDE);
    let _ = ShowWindow(state.cancel_btn, SW_HIDE);

    // Footer: status & Settings button
    state.status_lbl = create(w!("STATIC"), w!("Ready."), WINDOW_STYLE(0), 296, 344, 288, 38, ID_STATUS);
    state.settings_btn = create(w!("BUTTON"), w!("Settings"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, 594, 346, 100, 34, ID_SETTINGS_BTN);

    refresh_list(state, if state.library.is_empty() { None } else { Some(0) });
    sync_right_panel(state);
    if let Some(ref p) = state.player {
        let _ = EnableWindow(state.pause_btn, true);
        let _ = EnableWindow(state.stop_btn, true);
        set_text(state.pause_btn, if p.is_paused() { "Resume" } else { "Pause" });
        set_text(state.status_lbl, if p.is_paused() { "Paused." } else { "Wallpaper active." });
    }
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
        set_text(state.preview_sub, "Click + Add to choose a video, GIF, or image.");
        let _ = EnableWindow(state.apply_btn, false);
        let _ = EnableWindow(state.remove_btn, false);
        let _ = EnableWindow(state.mode_btn, false);
        let _ = ShowWindow(state.preset_lbl, SW_HIDE);
        let _ = ShowWindow(state.preset_btn, SW_HIDE);
        let _ = ShowWindow(state.color_lbl, SW_HIDE);
        let _ = ShowWindow(state.color_btn, SW_HIDE);
        return;
    };
    let item = state.library[idx].clone();
    let is_still = direct::is_still_image(&item.source_path);
    let _ = EnableWindow(state.apply_btn, !state.converting);
    let _ = EnableWindow(state.remove_btn, !state.converting);
    let _ = EnableWindow(state.mode_btn, !is_still && !state.converting);

    let kind = if is_still {
        "Still Image, Windows Wallpaper API (0% CPU/GPU)"
    } else if item.mode == WallpaperMode::Original {
        "Original Video, D3D11 Hardware Decode"
    } else {
        "Dynamic 3D ASCII, Streaming .asc"
    };
    set_text(state.preview_lbl, &item.name);
    set_text(state.preview_sub, kind);

    state.mode_idx = if item.mode == WallpaperMode::Original { 0 } else { 1 };
    state.preset_idx = item.preset_idx.min(PRESETS.len() - 1);
    state.color_idx = item.color_idx.min(COLORS.len() - 1);

    let _ = InvalidateRect(Some(state.mode_btn), None, false);
    let _ = InvalidateRect(Some(state.preset_btn), None, false);
    let _ = InvalidateRect(Some(state.color_btn), None, false);

    let show_ascii = if item.mode == WallpaperMode::Ascii && !is_still {
        SW_SHOW
    } else {
        SW_HIDE
    };
    let _ = ShowWindow(state.preset_lbl, show_ascii);
    let _ = ShowWindow(state.preset_btn, show_ascii);
    let _ = ShowWindow(state.color_lbl, show_ascii);
    let _ = ShowWindow(state.color_btn, show_ascii);
}

unsafe fn stop_wallpaper(state: &mut AppState) {
    if let Some(mut handle) = state.player.take() {
        handle.stop();
    }
    if state.ui_built {
        let _ = EnableWindow(state.pause_btn, false);
        let _ = EnableWindow(state.stop_btn, false);
        set_text(state.pause_btn, "Pause");
        set_text(state.status_lbl, "Wallpaper stopped.");
    }
}

unsafe fn start_conversion(state: &mut AppState, idx: usize) {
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
        set_text(state.status_lbl, &format!("Converting \"{name}\" ({cols}x{rows} @ {fps} fps)..."));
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

unsafe fn start_screen_opt(state: &mut AppState, idx: usize) {
    let item = state.library[idx].clone();
    let (tw, th) = direct::monitor_aligned_size();
    let cancel = Arc::new(AtomicBool::new(false));
    state.cancel_flag = Some(Arc::clone(&cancel));
    state.converting = true;
    state.progress_pct = 12;
    if state.ui_built {
        let _ = EnableWindow(state.apply_btn, false);
        let _ = EnableWindow(state.add_btn, false);
        let _ = ShowWindow(state.progress_bar, SW_SHOW);
        let _ = ShowWindow(state.cancel_btn, SW_SHOW);
        let _ = InvalidateRect(Some(state.progress_bar), None, false);
        set_text(
            state.status_lbl,
            &format!("Optimizing \"{}\" to {tw}x{th} for lower RAM...", item.name),
        );
    }
    let src = item.source_path;
    let hwnd_val = state.hwnd.0 as isize;
    std::thread::spawn(move || {
        let res = direct::build_screen_res_copy(&src, tw, th, &cancel, |tick| {
            let pct = 10 + (tick * 3 % 85);
            let _ = PostMessageW(
                Some(HWND(hwnd_val as *mut _)),
                WM_PACK_PROGRESS,
                WPARAM(pct as usize),
                LPARAM(1),
            );
        });
        let payload = Box::into_raw(Box::new(PackResult { item_idx: idx, outcome: res }));
        let _ = PostMessageW(
            Some(HWND(hwnd_val as *mut _)),
            WM_OPT_DONE,
            WPARAM(0),
            LPARAM(payload as isize),
        );
    });
}

unsafe fn apply_item(state: &mut AppState, idx: usize, allow_anim: bool) {
    if idx >= state.library.len() || state.converting {
        return;
    }
    stop_wallpaper(state);

    let item = state.library[idx].clone();
    let opts = Arc::clone(&state.live_opts);
    let animate = allow_anim && state.config.apply_anim;

    if animate {
        // Minimize all open windows and keep them minimized so the desktop reveal is visible.
        play::minimize_all_windows();
        if state.ui_built && IsWindowVisible(state.hwnd).as_bool() {
            let _ = ShowWindow(state.hwnd, SW_MINIMIZE);
        }
    }

    if direct::is_still_image(&item.source_path) {
        if animate {
            let br = state.live_opts.brightness_scale();
            let alpha = state.live_opts.alpha_byte();
            state.player = Some(direct::spawn_still_reveal(item.source_path.clone(), br, alpha));
            state.config.last_source = Some(item.source_path);
            state.config.last_mode = WallpaperMode::Original;
            save_config(&state.config);
            if state.ui_built {
                set_text(
                    state.status_lbl,
                    &format!("Applying still image \"{}\" with ASCII reveal...", item.name),
                );
            }
            return;
        }
        match direct::set_still_wallpaper(&item.source_path) {
            Ok(()) => {
                state.config.last_source = Some(item.source_path);
                state.config.last_mode = WallpaperMode::Original;
                save_config(&state.config);
                if state.ui_built {
                    set_text(
                        state.status_lbl,
                        &format!("Applied still image \"{}\" (0% CPU/GPU).", item.name),
                    );
                }
            }
            Err(e) => set_text(state.status_lbl, &e),
        }
        return;
    }

    if item.mode == WallpaperMode::Original {
        let (tw, th) = direct::monitor_aligned_size();
        let opt_cached = screen_opt_cache_for(&item.source_path, tw, th);
        let play_target = if state.config.match_screen_res && !direct::is_gif(&item.source_path) {
            if opt_cached.is_file() {
                opt_cached
            } else if direct::video_dimensions(&item.source_path).is_some_and(|(vw, vh)| vw > tw || vh > th) {
                start_screen_opt(state, idx);
                return;
            } else {
                item.source_path.clone()
            }
        } else if opt_cached.is_file() && !direct::is_gif(&item.source_path) {
            opt_cached
        } else {
            item.source_path.clone()
        };

        let is_opt = play_target != item.source_path;
        match direct::spawn(play_target.to_string_lossy().into_owned(), opts, animate) {
            Ok((handle, rgb32_fallback)) => {
                state.player = Some(handle);
                if state.ui_built {
                    let _ = EnableWindow(state.pause_btn, true);
                    let _ = EnableWindow(state.stop_btn, true);
                    set_text(state.pause_btn, "Pause");
                    set_text(state.status_lbl, &format!("Original active: {}", item.name));
                }
                state.config.last_source = Some(item.source_path.clone());
                state.config.last_asc = None;
                state.config.last_mode = WallpaperMode::Original;
                save_config(&state.config);

                // Warn when a non-GIF video falls back to heavy RGB32 software decoding (300-500+ MB on 4K).
                if rgb32_fallback && !is_opt && !direct::is_gif(&item.source_path) && state.ui_built {
                    let msg = to_wide(&format!(
                        "Your GPU doesn't have a hardware decoder for \"{}\", so it fell back to heavy RGB32 software decoding (can use 300-500+ MB RAM).\n\nOptimize it into a lightweight H.264 copy matching your screen ({tw}x{th})?",
                        item.name
                    ));
                    let ans = MessageBoxW(
                        Some(state.hwnd),
                        PCWSTR(msg.as_ptr()),
                        w!("High RAM Decoding Detected"),
                        MB_YESNO | MB_ICONWARNING,
                    );
                    if ans == IDYES {
                        stop_wallpaper(state);
                        start_screen_opt(state, idx);
                    }
                }
            }
            Err(err) => {
                if state.ui_built {
                    set_text(state.status_lbl, &err);
                    let msg = to_wide(&format!(
                        "{err}\n\nConvert \"{}\" to 3D ASCII with FFmpeg instead?",
                        item.name
                    ));
                    let ans = MessageBoxW(
                        Some(state.hwnd),
                        PCWSTR(msg.as_ptr()),
                        w!("Unsupported Direct Format"),
                        MB_YESNO | MB_ICONINFORMATION,
                    );
                    if ans == IDYES {
                        state.library[idx].mode = WallpaperMode::Ascii;
                        save_library(&state.library);
                        refresh_list(state, Some(idx));
                        sync_right_panel(state);
                        start_conversion(state, idx);
                    }
                }
            }
        }
        return;
    }

    if let Some(asc) = &item.asc_path {
        if asc.is_file() {
            let color = COLORS[item.color_idx.min(COLORS.len() - 1)].1;
            match play::spawn(asc.to_string_lossy().into_owned(), color, opts, animate) {
                Ok(handle) => {
                    state.player = Some(handle);
                    if state.ui_built {
                        let _ = EnableWindow(state.pause_btn, true);
                        let _ = EnableWindow(state.stop_btn, true);
                        set_text(state.pause_btn, "Pause");
                        set_text(state.status_lbl, &format!("ASCII active: {}", item.name));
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

unsafe fn on_add_wallpaper(state: &mut AppState) {
    if state.converting {
        return;
    }
    let Some(path) = pick_media_file(state.hwnd) else {
        return;
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Wallpaper".into());
    let is_asc = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("asc"));

    let mode = if is_asc { WallpaperMode::Ascii } else { state.config.default_mode };
    let item = LibraryItem {
        name,
        source_path: path.clone(),
        asc_path: if is_asc { Some(path) } else { None },
        mode,
        preset_idx: 0,
        color_idx: 0,
    };
    state.library.push(item);
    let new_idx = state.library.len() - 1;
    save_library(&state.library);
    refresh_list(state, Some(new_idx));
    sync_right_panel(state);
    apply_item(state, new_idx, true);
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

unsafe fn find_brightness_idx(v: u8) -> usize {
    BRIGHTNESS_OPTS.iter().position(|(_, x)| *x == v).unwrap_or(2)
}

unsafe fn find_opacity_idx(v: u8) -> usize {
    OPACITY_OPTS.iter().position(|(_, x)| *x == v).unwrap_or(3)
}

unsafe fn find_fps_cap_idx(v: u16) -> usize {
    FPS_CAP_OPTS.iter().position(|(_, x)| *x == v).unwrap_or(0)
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

        let dpi = GetDpiForSystem() as i32;
        let sc = |v: i32| v * dpi / 96;
        st.font_title = make_font(dpi, 14, 600);
        st.font_section = make_font(dpi, 8, 600);
        st.font_body = make_font(dpi, 9, 400);
        st.brush_bg = CreateSolidBrush(COLORREF(CLR_BG));
        st.brush_card = CreateSolidBrush(COLORREF(CLR_CARD));

        let inst = cs.hInstance;
        let mk_lbl = |text: PCWSTR, x: i32, y: i32, w: i32, h: i32, font: HFONT, id: isize| {
            let ctrl = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                text,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x0080), // SS_NOPREFIX
                sc(x), sc(y), sc(w), sc(h),
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(inst),
                None,
            )
            .unwrap_or_default();
            SendMessageW(ctrl, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            ctrl
        };
        let mk_owner = |text: PCWSTR, x: i32, y: i32, w: i32, h: i32, id: isize| {
            let ctrl = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                text,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP,
                sc(x), sc(y), sc(w), sc(h),
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(inst),
                None,
            )
            .unwrap_or_default();
            SendMessageW(ctrl, WM_SETFONT, Some(WPARAM(st.font_body.0 as usize)), Some(LPARAM(1)));
            ctrl
        };

        mk_lbl(w!("Settings"), 24, 16, 200, 26, st.font_title, ID_SET_TITLE);
        mk_lbl(w!("Changes apply immediately to active wallpapers."), 24, 42, 420, 18, st.font_body, 0);

        mk_lbl(w!("STARTUP & POWER"), 28, 70, 240, 18, st.font_section, 0);
        // 5 toggle rows inside Card 1 (y=90, h=190 -> 38px per row)
        let toggle_rows_1: [(PCWSTR, isize, i32); 5] = [
            (w!("Start with Windows (minimized to tray)"), ID_SET_AUTOSTART, 90),
            (w!("Restore last wallpaper on startup"), ID_SET_RESTORE, 128),
            (w!("Pause on battery power"), ID_SET_BATTERY, 166),
            (w!("Pause on fullscreen or maximized window"), ID_SET_FULLSCREEN, 204),
            (w!("Check for updates on startup"), ID_SET_CHECK_UPDATES, 242),
        ];
        for (lbl, id, y) in toggle_rows_1 {
            mk_lbl(lbl, 36, y + 10, 340, 20, st.font_body, 0);
            mk_owner(w!(""), 396, y + 6, 46, 26, id);
        }

        mk_lbl(w!("PLAYBACK & DESKTOP"), 28, 296, 240, 18, st.font_section, 0);
        // 4 dropdown rows + 3 toggle rows inside Card 2 (y=316, h=266 -> 38px per row)
        let dd_rows: [(PCWSTR, isize, i32); 4] = [
            (w!("Default mode for new videos"), ID_SET_DEF_MODE, 316),
            (w!("Wallpaper brightness"), ID_SET_BRIGHTNESS, 354),
            (w!("Wallpaper opacity"), ID_SET_OPACITY, 392),
            (w!("Max frame rate"), ID_SET_FPS_CAP, 430),
        ];
        for (lbl, id, y) in dd_rows {
            mk_lbl(lbl, 36, y + 10, 224, 20, st.font_body, 0);
            mk_owner(w!(""), 264, y + 4, 178, 30, id);
        }
        let toggle_rows_2: [(PCWSTR, isize, i32); 4] = [
            (w!("Match monitor resolution (lower RAM)"), ID_SET_MATCH_RES, 468),
            (w!("Software video decoding (lower RAM commit)"), ID_SET_SW_DECODE, 506),
            (w!("Play ASCII reveal animation on apply"), ID_SET_APPLY_ANIM, 544),
            (w!("Blue desktop drag-selection box"), ID_SET_SELBOX, 582),
        ];
        for (lbl, id, y) in toggle_rows_2 {
            mk_lbl(lbl, 36, y + 10, 340, 20, st.font_body, 0);
            mk_owner(w!(""), 396, y + 6, 46, 26, id);
        }

        // Bottom actions
        mk_owner(w!("Open Logs"), 24, 638, 92, 32, ID_SET_LOGS);
        mk_owner(w!("Updates"), 126, 638, 86, 32, ID_SET_UPDATE_NOW);
        mk_owner(w!("Cancel"), 268, 638, 86, 32, ID_SET_CANCEL);
        mk_owner(w!("Save"), 366, 638, 90, 32, ID_SET_SAVE);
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
            let dpi = GetDpiForSystem() as i32;
            let sc = |v: i32| v * dpi / 96;
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            FillRect(hdc, &rc, st.brush_bg);

            // Card 1: Startup & Power
            let c1 = RECT { left: sc(20), top: sc(90), right: sc(458), bottom: sc(280) };
            draw_round_box(hdc, c1, CLR_CARD, CLR_BORDER, sc(12));
            let div_br = CreateSolidBrush(COLORREF(CLR_BORDER));
            for y in [128, 166, 204, 242] {
                let d = RECT { left: sc(36), top: sc(y), right: sc(442), bottom: sc(y) + 1 };
                FillRect(hdc, &d, div_br);
            }

            // Card 2: Playback & Desktop
            let c2 = RECT { left: sc(20), top: sc(316), right: sc(458), bottom: sc(620) };
            draw_round_box(hdc, c2, CLR_CARD, CLR_BORDER, sc(12));
            for y in [354, 392, 430, 468, 506, 544, 582] {
                let d = RECT { left: sc(36), top: sc(y), right: sc(442), bottom: sc(y) + 1 };
                FillRect(hdc, &d, div_br);
            }
            let _ = DeleteObject(div_br.into());
            LRESULT(1)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut _);
            let ctrl = HWND(lparam.0 as *mut _);
            let mut r = RECT::default();
            let _ = GetWindowRect(ctrl, &mut r);
            let mut pt = [POINT { x: r.left, y: r.top }];
            MapWindowPoints(None, Some(hwnd), &mut pt);
            let dpi = GetDpiForSystem() as i32;
            let sc = |v: i32| v * dpi / 96;
            let in_c1 = pt[0].y >= sc(90) && pt[0].y < sc(280);
            let in_c2 = pt[0].y >= sc(316) && pt[0].y < sc(620);
            let cid = GetDlgCtrlID(ctrl) as isize;
            if in_c1 || in_c2 {
                let _ = SetTextColor(hdc, COLORREF(CLR_TEXT));
                let _ = SetBkColor(hdc, COLORREF(CLR_CARD));
                LRESULT(st.brush_card.0 as isize)
            } else {
                let _ = SetTextColor(hdc, COLORREF(if cid == ID_SET_TITLE { CLR_TEXT } else { CLR_MUTED }));
                let _ = SetBkColor(hdc, COLORREF(CLR_BG));
                LRESULT(st.brush_bg.0 as isize)
            }
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            let id = dis.CtlID as isize;
            let dpi = GetDpiForSystem() as i32;
            match id {
                ID_SET_AUTOSTART => draw_pill_toggle(dis, st.autostart, CLR_CARD),
                ID_SET_RESTORE => draw_pill_toggle(dis, st.restore_on_startup, CLR_CARD),
                ID_SET_BATTERY => draw_pill_toggle(dis, st.pause_on_battery, CLR_CARD),
                ID_SET_FULLSCREEN => draw_pill_toggle(dis, st.pause_on_fullscreen, CLR_CARD),
                ID_SET_CHECK_UPDATES => draw_pill_toggle(dis, st.check_updates, CLR_CARD),
                ID_SET_MATCH_RES => draw_pill_toggle(dis, st.match_screen_res, CLR_CARD),
                ID_SET_SW_DECODE => draw_pill_toggle(dis, st.sw_decode, CLR_CARD),
                ID_SET_APPLY_ANIM => draw_pill_toggle(dis, st.apply_anim, CLR_CARD),
                ID_SET_SELBOX => draw_pill_toggle(dis, st.selection_box, CLR_CARD),
                ID_SET_DEF_MODE => draw_dropdown_button(dis, MODE_LABELS[st.default_mode_idx], st.font_body, CLR_CARD),
                ID_SET_BRIGHTNESS => draw_dropdown_button(dis, BRIGHTNESS_OPTS[st.brightness_idx].0, st.font_body, CLR_CARD),
                ID_SET_OPACITY => draw_dropdown_button(dis, OPACITY_OPTS[st.opacity_idx].0, st.font_body, CLR_CARD),
                ID_SET_FPS_CAP => draw_dropdown_button(dis, FPS_CAP_OPTS[st.fps_cap_idx].0, st.font_body, CLR_CARD),
                ID_SET_SAVE => draw_pill_button(dis, CLR_BG, CLR_ACCENT, CLR_ACCENT, CLR_TEXT, st.font_body, 12 * dpi / 96),
                ID_SET_CANCEL | ID_SET_LOGS | ID_SET_UPDATE_NOW => draw_pill_button(dis, CLR_BG, CLR_BTN, CLR_BORDER, CLR_TEXT, st.font_body, 12 * dpi / 96),
                _ => {}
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
                ID_SET_AUTOSTART => flip(&mut st.autostart, id),
                ID_SET_RESTORE => flip(&mut st.restore_on_startup, id),
                ID_SET_BATTERY => flip(&mut st.pause_on_battery, id),
                ID_SET_FULLSCREEN => flip(&mut st.pause_on_fullscreen, id),
                ID_SET_CHECK_UPDATES => flip(&mut st.check_updates, id),
                ID_SET_MATCH_RES => flip(&mut st.match_screen_res, id),
                ID_SET_SW_DECODE => flip(&mut st.sw_decode, id),
                ID_SET_APPLY_ANIM => flip(&mut st.apply_anim, id),
                ID_SET_SELBOX => flip(&mut st.selection_box, id),
                ID_SET_DEF_MODE => {
                    if let Ok(btn) = GetDlgItem(Some(hwnd), id as i32) {
                        show_dark_dropdown(app.inst, hwnd, btn, id, &MODE_LABELS, st.default_mode_idx, st.font_body);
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
                ID_SET_LOGS => {
                    let dir = to_wide(&data_dir().to_string_lossy());
                    let _ = ShellExecuteW(
                        Some(hwnd),
                        w!("open"),
                        PCWSTR(dir.as_ptr()),
                        None,
                        None,
                        SW_SHOWNORMAL,
                    );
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
                    app.config.selection_box = st.selection_box;
                    app.config.sw_decode = st.sw_decode;
                    app.config.apply_anim = st.apply_anim;
                    app.config.check_updates = st.check_updates;
                    app.config.match_screen_res = st.match_screen_res;
                    app.config.default_mode = if st.default_mode_idx == 0 {
                        WallpaperMode::Original
                    } else {
                        WallpaperMode::Ascii
                    };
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

    let dpi = GetDpiForSystem() as i32;
    let w = 492 * dpi / 96;
    let h = 724 * dpi / 96;
    let mut pr = RECT::default();
    let _ = GetWindowRect(state.hwnd, &mut pr);
    let x = (pr.left + ((pr.right - pr.left) - w) / 2).max(16);
    let y = (pr.top + ((pr.bottom - pr.top) - h) / 2).max(16);

    let st = Box::into_raw(Box::new(SettingsState {
        app: state as *mut AppState,
        hwnd: HWND::default(),
        autostart: state.config.autostart,
        restore_on_startup: state.config.restore_on_startup,
        pause_on_battery: state.config.pause_on_battery,
        pause_on_fullscreen: state.config.pause_on_fullscreen,
        selection_box: state.config.selection_box,
        sw_decode: state.config.sw_decode,
        apply_anim: state.config.apply_anim,
        check_updates: state.config.check_updates,
        match_screen_res: state.config.match_screen_res,
        default_mode_idx: if state.config.default_mode == WallpaperMode::Original { 0 } else { 1 },
        brightness_idx: find_brightness_idx(state.config.brightness),
        opacity_idx: find_opacity_idx(state.config.opacity),
        fps_cap_idx: find_fps_cap_idx(state.config.fps_cap),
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

    let selected = (dis.itemState.0 & 0x0001) != 0;
    let dpi = GetDpiForSystem() as i32;
    let pad = 4 * dpi / 96;
    if selected {
        let sel_rc = RECT {
            left: dis.rcItem.left + pad,
            top: dis.rcItem.top + 2,
            right: dis.rcItem.right - pad,
            bottom: dis.rcItem.bottom - 2,
        };
        draw_round_box(dis.hDC, sel_rc, CLR_ACCENT, CLR_ACCENT, 10 * dpi / 96);
    }

    let item = &state.library[idx];
    let mut wname: Vec<u16> = item.name.encode_utf16().collect();
    let tag = if direct::is_still_image(&item.source_path) {
        "IMG"
    } else if item.mode == WallpaperMode::Original {
        "ORIG"
    } else {
        "ASCII"
    };
    let mut wtag: Vec<u16> = tag.encode_utf16().collect();

    let _ = SetBkMode(dis.hDC, TRANSPARENT);
    let _ = SelectObject(dis.hDC, state.font_body.into());
    let _ = SetTextColor(dis.hDC, COLORREF(CLR_TEXT));
    let mut rc_left = RECT {
        left: dis.rcItem.left + 12 * dpi / 96,
        top: dis.rcItem.top,
        right: dis.rcItem.right - 50 * dpi / 96,
        bottom: dis.rcItem.bottom,
    };
    let _ = DrawTextW(
        dis.hDC,
        &mut wname,
        &mut rc_left,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    let _ = SetTextColor(dis.hDC, COLORREF(if selected { CLR_TEXT } else { CLR_MUTED }));
    let mut rc_right = RECT {
        left: dis.rcItem.right - 48 * dpi / 96,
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
        WM_ERASEBKGND => {
            if !state.ui_built {
                return LRESULT(1);
            }
            let hdc = HDC(wparam.0 as *mut _);
            let dpi = GetDpiForSystem() as i32;
            let sc = |v: i32| v * dpi / 96;
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            FillRect(hdc, &rc, state.brush_bg);

            let side_rc = RECT { left: 0, top: 0, right: sc(272), bottom: rc.bottom };
            FillRect(hdc, &side_rc, state.brush_sidebar);

            let div_rc = RECT { left: sc(272), top: 0, right: sc(273), bottom: rc.bottom };
            let div_br = CreateSolidBrush(COLORREF(CLR_BORDER));
            FillRect(hdc, &div_rc, div_br);
            let _ = DeleteObject(div_br.into());
            LRESULT(1)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut _);
            let ctrl = HWND(lparam.0 as *mut _);
            let id = GetDlgCtrlID(ctrl) as isize;
            let in_sidebar = id == ID_LIB_LBL;
            let txt_clr = if id == ID_PREVIEW_SUB || id == ID_STATUS {
                CLR_MUTED
            } else {
                CLR_TEXT
            };
            let _ = SetTextColor(hdc, COLORREF(txt_clr));
            if in_sidebar {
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
            let dpi = GetDpiForSystem() as i32;
            let id = dis.CtlID as isize;
            match id {
                ID_LIST => draw_list_item(dis, state),
                ID_MODE_BTN => draw_dropdown_button(dis, MODE_LABELS[state.mode_idx.min(1)], state.font_body, CLR_BG),
                ID_PRESET_BTN => draw_dropdown_button(dis, PRESETS[state.preset_idx.min(PRESETS.len() - 1)].0, state.font_body, CLR_BG),
                ID_COLOR_BTN => draw_dropdown_button(dis, COLORS[state.color_idx.min(COLORS.len() - 1)].0, state.font_body, CLR_BG),
                ID_PROGRESS => draw_progress_bar(dis, state.progress_pct),
                _ => {
                    let is_disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
                    let fill = if is_disabled {
                        CLR_CARD
                    } else if id == ID_APPLY_BTN {
                        CLR_ACCENT
                    } else {
                        CLR_BTN
                    };
                    let border = if id == ID_APPLY_BTN && !is_disabled { CLR_ACCENT } else { CLR_BORDER };
                    let parent_bg = if id == ID_ADD_BTN || id == ID_REMOVE_BTN { CLR_SIDEBAR } else { CLR_BG };
                    let txt = if is_disabled { CLR_MUTED } else { CLR_TEXT };
                    draw_pill_button(dis, parent_bg, fill, border, txt, state.font_body, 12 * dpi / 96);
                }
            }
            LRESULT(1)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as isize;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match id {
                ID_ADD_BTN => on_add_wallpaper(state),
                ID_REMOVE_BTN => {
                    if let Some(idx) = list_index(state.list_box) {
                        state.library.remove(idx);
                        save_library(&state.library);
                        let next_sel = if state.library.is_empty() {
                            None
                        } else {
                            Some(idx.min(state.library.len() - 1))
                        };
                        refresh_list(state, next_sel);
                        sync_right_panel(state);
                    }
                }
                ID_LIST if code == LBN_SELCHANGE => sync_right_panel(state),
                ID_MODE_BTN => {
                    show_dark_dropdown(state.inst, hwnd, state.mode_btn, ID_MODE_BTN, &MODE_LABELS, state.mode_idx, state.font_body);
                }
                ID_PRESET_BTN => {
                    let lbls: Vec<&str> = PRESETS.iter().map(|(l, _, _, _)| *l).collect();
                    show_dark_dropdown(state.inst, hwnd, state.preset_btn, ID_PRESET_BTN, &lbls, state.preset_idx, state.font_body);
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
                        set_text(state.status_lbl, "Cancelling conversion...");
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
                        state.library[idx].mode = if state.mode_idx == 0 {
                            WallpaperMode::Original
                        } else {
                            WallpaperMode::Ascii
                        };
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
        WM_PACK_PROGRESS => {
            let val = wparam.0 as u32;
            let is_opt = lparam.0 == 1;
            state.progress_pct = if is_opt {
                val.clamp(5, 95)
            } else {
                ((val % 250) * 100 / 250).max(5)
            };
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
                Ok(_) => {
                    if res.item_idx < state.library.len() {
                        apply_item(state, res.item_idx, true);
                    }
                }
                Err(err) => set_text(state.status_lbl, &format!("Optimization: {err}")),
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
                    let ans = MessageBoxW(
                        Some(hwnd),
                        PCWSTR(msg.as_ptr()),
                        w!("Update Available"),
                        MB_YESNO | MB_ICONINFORMATION,
                    );
                    if ans == IDYES {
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
                        let msg = to_wide(&format!(
                            "You're up to date!\n\nCurrent version: v{}",
                            updater::CURRENT_VERSION
                        ));
                        let _ = MessageBoxW(
                            Some(hwnd),
                            PCWSTR(msg.as_ptr()),
                            w!("asciiwall Updater"),
                            MB_OK | MB_ICONINFORMATION,
                        );
                        set_text(state.status_lbl, "Up to date.");
                    }
                }
                Err(err) => {
                    if manual {
                        let msg = to_wide(&format!("Update check failed: {err}"));
                        let _ = MessageBoxW(
                            Some(hwnd),
                            PCWSTR(msg.as_ptr()),
                            w!("asciiwall Updater"),
                            MB_OK | MB_ICONWARNING,
                        );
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
                    let _ = MessageBoxW(
                        Some(hwnd),
                        PCWSTR(msg.as_ptr()),
                        w!("asciiwall Updater"),
                        MB_OK | MB_ICONWARNING,
                    );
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
            let _ = ShowWindow(hwnd, SW_HIDE);
            if !state.settings_hwnd.is_invalid() && IsWindow(Some(state.settings_hwnd)).as_bool() {
                let _ = DestroyWindow(state.settings_hwnd);
            }
            free_ui_resources(state);
            play::trim_working_set();
            LRESULT(0)
        }
        WM_DESTROY => {
            stop_wallpaper(state);
            remove_tray_icon(state);
            free_ui_resources(state);
            if !state.icon_big.is_invalid() {
                let _ = DestroyIcon(state.icon_big);
            }
            if !state.icon_small.is_invalid() {
                let _ = DestroyIcon(state.icon_small);
            }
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
        // Single-instance guard: prevents duplicate background processes stacking wallpapers.
        #[link(name = "kernel32")]
        extern "system" {
            fn CreateMutexW(
                lp_mutex_attributes: *const std::ffi::c_void,
                b_initial_owner: i32,
                lp_name: *const u16,
            ) -> HANDLE;
        }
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
        let width = 732 * dpi / 96;
        let height = 438 * dpi / 96;
        let x = (GetSystemMetrics(SM_CXSCREEN) - width) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - height) / 2;

        let config = load_config();
        let live_opts = Arc::new(LiveOptions::from_config(&config));
        let library = load_library();

        let state = Box::new(AppState {
            hwnd: HWND::default(),
            inst,
            ui_built: false,
            settings_hwnd: HWND::default(),
            lib_lbl: HWND::default(),
            list_box: HWND::default(),
            add_btn: HWND::default(),
            remove_btn: HWND::default(),
            preview_lbl: HWND::default(),
            preview_sub: HWND::default(),
            mode_lbl: HWND::default(),
            mode_btn: HWND::default(),
            preset_lbl: HWND::default(),
            preset_btn: HWND::default(),
            color_lbl: HWND::default(),
            color_btn: HWND::default(),
            apply_btn: HWND::default(),
            pause_btn: HWND::default(),
            stop_btn: HWND::default(),
            progress_bar: HWND::default(),
            cancel_btn: HWND::default(),
            settings_btn: HWND::default(),
            status_lbl: HWND::default(),
            font_title: HFONT::default(),
            font_body: HFONT::default(),
            font_sub: HFONT::default(),
            brush_bg: HBRUSH::default(),
            brush_sidebar: HBRUSH::default(),
            brush_card: HBRUSH::default(),
            icon_big: HICON::default(),
            icon_small: HICON::default(),
            mode_idx: 0,
            preset_idx: 0,
            color_idx: 0,
            progress_pct: 0,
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
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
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
            // Fast path: restore wallpaper immediately without building any hidden UI controls.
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
            play::trim_working_set();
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
