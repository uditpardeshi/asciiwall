//! Phase 2 & 3: Dark-themed native Win32 UI, library, tray icon, settings, and background conversion.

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
    InitCommonControlsEx, SetWindowTheme, DRAWITEMSTRUCT, ICC_PROGRESS_CLASS,
    ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, ODS_DISABLED, PBM_SETPOS, PBM_SETRANGE32,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{
    asc_cache_for, load_config, load_library, save_config, save_library, set_windows_autostart,
    AppConfig, LibraryItem, WallpaperMode,
};
use crate::direct;
use crate::pack::{self, Error};
use crate::play::{self, PausePolicy, PlayHandle};

const ID_LIST: isize = 101;
const ID_ADD_BTN: isize = 102;
const ID_REMOVE_BTN: isize = 103;
const ID_MODE_COMBO: isize = 104;
const ID_PRESET_COMBO: isize = 105;
const ID_COLOR_COMBO: isize = 106;
const ID_APPLY_BTN: isize = 107;
const ID_PAUSE_BTN: isize = 108;
const ID_STOP_BTN: isize = 109;
const ID_CANCEL_BTN: isize = 110;
const ID_SETTINGS_BTN: isize = 111;
const ID_PROGRESS: isize = 112;
const ID_STATUS: isize = 113;
const ID_PREVIEW_LBL: isize = 114;
const ID_PRESET_LBL: isize = 115;
const ID_COLOR_LBL: isize = 116;

const ID_TRAY_OPEN: usize = 201;
const ID_TRAY_PAUSE: usize = 202;
const ID_TRAY_STOP: usize = 203;
const ID_TRAY_EXIT: usize = 204;

const ID_SET_AUTOSTART: isize = 301;
const ID_SET_BATTERY: isize = 302;
const ID_SET_FULLSCREEN: isize = 303;
const ID_SET_OK: isize = 304;

const WM_PACK_PROGRESS: u32 = WM_APP + 1;
const WM_PACK_DONE: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 3;

const CLR_BG: u32 = 0x001E_1C1C;       // #1C1C1E macOS dark window base
const CLR_SIDEBAR: u32 = 0x0025_2222;  // #222225 macOS sidebar surface
const CLR_CARD: u32 = 0x002E_2C2C;     // #2C2C2E macOS inset grouped card
const CLR_BTN: u32 = 0x003C_3A3A;      // #3A3A3C secondary pill button
const CLR_TEXT: u32 = 0x00F7_F5F5;     // #F5F5F7 primary text
const CLR_MUTED: u32 = 0x00A8_A19E;    // #9EA1A8 muted label
const CLR_ACCENT: u32 = 0x00FF_840A;   // #0A84FF Apple systemBlue (Apply & selection pill)
const CLR_BORDER: u32 = 0x003A_3838;   // #38383A hairline divider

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

struct PackResult {
    item_idx: usize,
    outcome: Result<PathBuf, String>,
}

struct AppState {
    hwnd: HWND,
    inst: HINSTANCE,
    list_box: HWND,
    add_btn: HWND,
    remove_btn: HWND,
    preview_lbl: HWND,
    mode_combo: HWND,
    preset_lbl: HWND,
    preset_combo: HWND,
    color_lbl: HWND,
    color_combo: HWND,
    apply_btn: HWND,
    pause_btn: HWND,
    stop_btn: HWND,
    progress_bar: HWND,
    cancel_btn: HWND,
    settings_btn: HWND,
    status_lbl: HWND,

    font_title: HFONT,
    font_body: HFONT,
    brush_bg: HBRUSH,
    brush_sidebar: HBRUSH,
    brush_card: HBRUSH,

    config: AppConfig,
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
    let w = to_wide(msg);
    let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
}

unsafe fn combo_index(combo: HWND) -> usize {
    let idx = SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0;
    if idx < 0 { 0 } else { idx as usize }
}

unsafe fn list_index(list: HWND) -> Option<usize> {
    let idx = SendMessageW(list, LB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0;
    if idx < 0 { None } else { Some(idx as usize) }
}

unsafe fn make_font(dpi: i32, pt: i32, bold: bool) -> HFONT {
    CreateFontW(
        -(pt * dpi / 72),
        0,
        0,
        0,
        if bold { 600 } else { 400 },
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
    if state.font_title.is_invalid() || state.font_body.is_invalid() {
        let dpi = GetDpiForSystem() as i32;
        state.font_title = make_font(dpi, 12, true);
        state.font_body = make_font(dpi, 9, false);
        for &ctrl in &[
            state.list_box,
            state.add_btn,
            state.remove_btn,
            state.preview_lbl,
            state.mode_combo,
            state.preset_lbl,
            state.preset_combo,
            state.color_lbl,
            state.color_combo,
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
        if !state.preview_lbl.is_invalid() {
            SendMessageW(
                state.preview_lbl,
                WM_SETFONT,
                Some(WPARAM(state.font_title.0 as usize)),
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

unsafe fn add_tray_icon(state: &mut AppState) {
    if state.tray_added {
        return;
    }
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: state.hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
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
    SendMessageW(state.list_box, LB_RESETCONTENT, Some(WPARAM(0)), Some(LPARAM(0)));
    for item in &state.library {
        let short: String = if item.name.chars().count() > 22 {
            let mut s: String = item.name.chars().take(19).collect();
            s.push_str("...");
            s
        } else {
            item.name.clone()
        };
        let label = format!("{short} [{}]", item.mode.as_str());
        let w = to_wide(&label);
        SendMessageW(state.list_box, LB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(w.as_ptr() as isize)));
    }
    if let Some(idx) = select {
        if idx < state.library.len() {
            SendMessageW(state.list_box, LB_SETCURSEL, Some(WPARAM(idx)), Some(LPARAM(0)));
        }
    }
}

unsafe fn sync_right_panel(state: &AppState) {
    let Some(idx) = list_index(state.list_box) else {
        set_text(state.preview_lbl, "No wallpaper selected\nClick + Add to pick a video, GIF, or image.");
        let _ = EnableWindow(state.apply_btn, false);
        let _ = EnableWindow(state.remove_btn, false);
        let _ = ShowWindow(state.preset_lbl, SW_HIDE);
        let _ = ShowWindow(state.preset_combo, SW_HIDE);
        let _ = ShowWindow(state.color_lbl, SW_HIDE);
        let _ = ShowWindow(state.color_combo, SW_HIDE);
        return;
    };
    let item = &state.library[idx];
    let _ = EnableWindow(state.apply_btn, !state.converting);
    let _ = EnableWindow(state.remove_btn, !state.converting);

    let kind = if direct::is_still_image(&item.source_path) {
        "Still Image - Windows Wallpaper API"
    } else if item.mode == WallpaperMode::Original {
        "Original Video - D3D11 Hardware Decode"
    } else {
        "Dynamic 3D ASCII - Streaming .asc"
    };
    set_text(state.preview_lbl, &format!("{}\n{}", item.name, kind));

    let mode_idx = if item.mode == WallpaperMode::Original { 0 } else { 1 };
    SendMessageW(state.mode_combo, CB_SETCURSEL, Some(WPARAM(mode_idx)), Some(LPARAM(0)));
    SendMessageW(
        state.preset_combo,
        CB_SETCURSEL,
        Some(WPARAM(item.preset_idx.min(PRESETS.len() - 1))),
        Some(LPARAM(0)),
    );
    SendMessageW(
        state.color_combo,
        CB_SETCURSEL,
        Some(WPARAM(item.color_idx.min(COLORS.len() - 1))),
        Some(LPARAM(0)),
    );

    let show_ascii = if item.mode == WallpaperMode::Ascii && !direct::is_still_image(&item.source_path) {
        SW_SHOW
    } else {
        SW_HIDE
    };
    let _ = ShowWindow(state.preset_lbl, show_ascii);
    let _ = ShowWindow(state.preset_combo, show_ascii);
    let _ = ShowWindow(state.color_lbl, show_ascii);
    let _ = ShowWindow(state.color_combo, show_ascii);
}

unsafe fn stop_wallpaper(state: &mut AppState) {
    if let Some(mut handle) = state.player.take() {
        handle.stop();
    }
    let _ = EnableWindow(state.pause_btn, false);
    let _ = EnableWindow(state.stop_btn, false);
    set_text(state.pause_btn, "Pause");
    set_text(state.status_lbl, "Wallpaper stopped.");
}

unsafe fn pause_policy(cfg: &AppConfig) -> PausePolicy {
    PausePolicy {
        on_battery: cfg.pause_on_battery,
        on_fullscreen: cfg.pause_on_fullscreen,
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
    let _ = EnableWindow(state.apply_btn, false);
    let _ = EnableWindow(state.add_btn, false);
    let _ = ShowWindow(state.progress_bar, SW_SHOW);
    let _ = ShowWindow(state.cancel_btn, SW_SHOW);
    SendMessageW(state.progress_bar, PBM_SETRANGE32, Some(WPARAM(0)), Some(LPARAM(300)));
    SendMessageW(state.progress_bar, PBM_SETPOS, Some(WPARAM(5)), Some(LPARAM(0)));
    set_text(state.status_lbl, &format!("Converting \"{name}\" ({cols}x{rows} @ {fps} fps)..."));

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

unsafe fn apply_item(state: &mut AppState, idx: usize) {
    if idx >= state.library.len() || state.converting {
        return;
    }
    stop_wallpaper(state);

    let item = state.library[idx].clone();
    let policy = pause_policy(&state.config);

    // Still image: apply with Windows Wallpaper API (no background process needed).
    if direct::is_still_image(&item.source_path) {
        match direct::set_still_wallpaper(&item.source_path) {
            Ok(()) => {
                state.config.last_source = Some(item.source_path);
                state.config.last_mode = WallpaperMode::Original;
                save_config(&state.config);
                set_text(
                    state.status_lbl,
                    &format!("Applied still image \"{}\" via Windows Wallpaper API (0% CPU/GPU).", item.name),
                );
            }
            Err(e) => set_text(state.status_lbl, &e),
        }
        return;
    }

    if item.mode == WallpaperMode::Original {
        match direct::spawn(item.source_path.to_string_lossy().into_owned(), policy) {
            Ok(handle) => {
                state.player = Some(handle);
                let _ = EnableWindow(state.pause_btn, true);
                let _ = EnableWindow(state.stop_btn, true);
                set_text(state.pause_btn, "Pause");
                state.config.last_source = Some(item.source_path);
                state.config.last_asc = None;
                state.config.last_mode = WallpaperMode::Original;
                save_config(&state.config);
                set_text(state.status_lbl, &format!("Original active: {}", item.name));
            }
            Err(err) => {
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
        return;
    }

    // ASCII mode
    if let Some(asc) = &item.asc_path {
        if asc.is_file() {
            let color = COLORS[item.color_idx.min(COLORS.len() - 1)].1;
            match play::spawn(asc.to_string_lossy().into_owned(), color, policy) {
                Ok(handle) => {
                    state.player = Some(handle);
                    let _ = EnableWindow(state.pause_btn, true);
                    let _ = EnableWindow(state.stop_btn, true);
                    set_text(state.pause_btn, "Pause");
                    state.config.last_source = Some(item.source_path);
                    state.config.last_asc = Some(asc.clone());
                    state.config.last_mode = WallpaperMode::Ascii;
                    state.config.last_color = item.color_idx;
                    save_config(&state.config);
                    set_text(state.status_lbl, &format!("ASCII active: {}", item.name));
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

    let item = LibraryItem {
        name,
        source_path: path.clone(),
        asc_path: if is_asc { Some(path) } else { None },
        mode: if is_asc { WallpaperMode::Ascii } else { WallpaperMode::Original },
        preset_idx: 0,
        color_idx: 0,
    };
    state.library.push(item);
    let new_idx = state.library.len() - 1;
    save_library(&state.library);
    refresh_list(state, Some(new_idx));
    sync_right_panel(state);
    apply_item(state, new_idx);
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CREATE {
        apply_dark_titlebar(hwnd);
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        let state = &mut *(cs.lpCreateParams as *mut AppState);
        let dpi = GetDpiForSystem() as i32;
        let sc = |v: i32| v * dpi / 96;
        let inst = cs.hInstance;

        let mk_chk = |text: PCWSTR, y: i32, id: isize, checked: bool| {
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                text,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                sc(20),
                sc(y),
                sc(300),
                sc(24),
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(inst),
                None,
            )
            .unwrap_or_default();
            let _ = SetWindowTheme(h, w!(""), w!(""));
            SendMessageW(h, WM_SETFONT, Some(WPARAM(state.font_body.0 as usize)), Some(LPARAM(1)));
            SendMessageW(h, BM_SETCHECK, Some(WPARAM(if checked { 1 } else { 0 })), Some(LPARAM(0)));
        };
        mk_chk(w!("Start with Windows (minimized to tray)"), 20, ID_SET_AUTOSTART, state.config.autostart);
        mk_chk(w!("Pause on battery"), 52, ID_SET_BATTERY, state.config.pause_on_battery);
        mk_chk(w!("Pause on fullscreen / maximized window"), 84, ID_SET_FULLSCREEN, state.config.pause_on_fullscreen);

        let ok = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("Save"),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            sc(220),
            sc(126),
            sc(90),
            sc(30),
            Some(hwnd),
            Some(HMENU(ID_SET_OK as *mut _)),
            Some(inst),
            None,
        )
        .unwrap_or_default();
        SendMessageW(ok, WM_SETFONT, Some(WPARAM(state.font_body.0 as usize)), Some(LPARAM(1)));
        return LRESULT(0);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *state_ptr;

    match msg {
        WM_ERASEBKGND => {
            let hdc = HDC(wparam.0 as *mut _);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            FillRect(hdc, &rc, state.brush_bg);
            LRESULT(1)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = HDC(wparam.0 as *mut _);
            let _ = SetTextColor(hdc, COLORREF(CLR_TEXT));
            let _ = SetBkColor(hdc, COLORREF(CLR_BG));
            LRESULT(state.brush_bg.0 as isize)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as isize;
            if id == ID_SET_OK {
                let chk = |cid: isize| -> bool {
                    if let Ok(h) = GetDlgItem(Some(hwnd), cid as i32) {
                        SendMessageW(h, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 == 1
                    } else {
                        false
                    }
                };
                state.config.autostart = chk(ID_SET_AUTOSTART);
                state.config.pause_on_battery = chk(ID_SET_BATTERY);
                state.config.pause_on_fullscreen = chk(ID_SET_FULLSCREEN);
                save_config(&state.config);
                set_windows_autostart(state.config.autostart);
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn open_settings(state: &mut AppState) {
    let class = WNDCLASSW {
        lpfnWndProc: Some(settings_proc),
        hInstance: state.inst,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: w!("asciiwall_settings"),
        ..Default::default()
    };
    RegisterClassW(&class);

    let dpi = GetDpiForSystem() as i32;
    let w = 340 * dpi / 96;
    let h = 210 * dpi / 96;
    let mut pr = RECT::default();
    let _ = GetWindowRect(state.hwnd, &mut pr);
    let x = pr.left + ((pr.right - pr.left) - w) / 2;
    let y = pr.top + ((pr.bottom - pr.top) - h) / 2;

    if let Ok(shwnd) = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("asciiwall_settings"),
        w!("Settings"),
        WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
        x,
        y,
        w,
        h,
        Some(state.hwnd),
        None,
        Some(state.inst),
        Some((state as *mut AppState).cast()),
    ) {
        let _ = ShowWindow(shwnd, SW_SHOW);
    }
}

unsafe fn draw_owner_button(dis: &DRAWITEMSTRUCT, state: &AppState) {
    let id = dis.CtlID as isize;
    let is_disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
    let bg = if is_disabled {
        CLR_CARD
    } else if id == ID_APPLY_BTN {
        CLR_ACCENT
    } else {
        CLR_BTN
    };

    // Paint parent background behind rounded corners first.
    let parent_clr = if id == ID_ADD_BTN || id == ID_REMOVE_BTN { CLR_SIDEBAR } else { CLR_BG };
    let parent_br = CreateSolidBrush(COLORREF(parent_clr));
    FillRect(dis.hDC, &dis.rcItem, parent_br);
    let _ = DeleteObject(parent_br.into());

    let dpi = GetDpiForSystem() as i32;
    let rad = 14 * dpi / 96;
    let brush = CreateSolidBrush(COLORREF(bg));
    let pen = CreatePen(
        PS_SOLID,
        1,
        COLORREF(if id == ID_APPLY_BTN && !is_disabled { CLR_ACCENT } else { CLR_BORDER }),
    );
    let old_b = SelectObject(dis.hDC, brush.into());
    let old_p = SelectObject(dis.hDC, pen.into());
    let _ = RoundRect(
        dis.hDC,
        dis.rcItem.left,
        dis.rcItem.top,
        dis.rcItem.right,
        dis.rcItem.bottom,
        rad,
        rad,
    );
    SelectObject(dis.hDC, old_p);
    SelectObject(dis.hDC, old_b);
    let _ = DeleteObject(pen.into());
    let _ = DeleteObject(brush.into());

    let mut buf = [0u16; 64];
    let len = GetWindowTextW(dis.hwndItem, &mut buf) as usize;
    let _ = SetBkMode(dis.hDC, TRANSPARENT);
    let txt_clr = if is_disabled { CLR_MUTED } else { CLR_TEXT };
    let _ = SetTextColor(dis.hDC, COLORREF(txt_clr));
    let _ = SelectObject(dis.hDC, state.font_body.into());
    let mut rc = dis.rcItem;
    let _ = DrawTextW(dis.hDC, &mut buf[..len], &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}

unsafe fn draw_list_item(dis: &DRAWITEMSTRUCT, state: &AppState) {
    let idx = dis.itemID as usize;
    let bg_br = CreateSolidBrush(COLORREF(CLR_SIDEBAR));
    FillRect(dis.hDC, &dis.rcItem, bg_br);
    let _ = DeleteObject(bg_br.into());
    if idx >= state.library.len() {
        return;
    }

    let selected = (dis.itemState.0 & 0x0001) != 0; // ODS_SELECTED
    let dpi = GetDpiForSystem() as i32;
    let pad = 4 * dpi / 96;
    let rad = 10 * dpi / 96;
    if selected {
        let sel_br = CreateSolidBrush(COLORREF(CLR_ACCENT));
        let sel_pen = CreatePen(PS_SOLID, 1, COLORREF(CLR_ACCENT));
        let ob = SelectObject(dis.hDC, sel_br.into());
        let op = SelectObject(dis.hDC, sel_pen.into());
        let _ = RoundRect(
            dis.hDC,
            dis.rcItem.left + pad,
            dis.rcItem.top + 2,
            dis.rcItem.right - pad,
            dis.rcItem.bottom - 2,
            rad,
            rad,
        );
        SelectObject(dis.hDC, op);
        SelectObject(dis.hDC, ob);
        let _ = DeleteObject(sel_pen.into());
        let _ = DeleteObject(sel_br.into());
    }

    let item = &state.library[idx];
    let short: String = if item.name.chars().count() > 19 {
        let mut s: String = item.name.chars().take(16).collect();
        s.push_str("...");
        s
    } else {
        item.name.clone()
    };
    let mut wname: Vec<u16> = short.encode_utf16().collect();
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
        right: dis.rcItem.right - 48 * dpi / 96,
        bottom: dis.rcItem.bottom,
    };
    let _ = DrawTextW(dis.hDC, &mut wname, &mut rc_left, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    let _ = SetTextColor(dis.hDC, COLORREF(if selected { CLR_TEXT } else { CLR_MUTED }));
    let mut rc_right = RECT {
        left: dis.rcItem.right - 46 * dpi / 96,
        top: dis.rcItem.top,
        right: dis.rcItem.right - 10 * dpi / 96,
        bottom: dis.rcItem.bottom,
    };
    let _ = DrawTextW(dis.hDC, &mut wtag, &mut rc_right, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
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
        state.brush_bg = CreateSolidBrush(COLORREF(CLR_BG));
        state.brush_sidebar = CreateSolidBrush(COLORREF(CLR_SIDEBAR));
        state.brush_card = CreateSolidBrush(COLORREF(CLR_CARD));

        let dpi = GetDpiForSystem() as i32;
        let sc = |v: i32| v * dpi / 96;
        state.font_title = make_font(dpi, 13, true);
        state.font_body = make_font(dpi, 9, false);

        let create = |class: PCWSTR, text: PCWSTR, style: WINDOW_STYLE, ex: WINDOW_EX_STYLE, x: i32, y: i32, w: i32, h: i32, id: isize| -> HWND {
            let hw = CreateWindowExW(
                ex,
                class,
                text,
                WS_CHILD | WS_VISIBLE | style,
                sc(x),
                sc(y),
                sc(w),
                sc(h),
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(cs.hInstance),
                None,
            )
            .unwrap_or_default();
            SendMessageW(hw, WM_SETFONT, Some(WPARAM(state.font_body.0 as usize)), Some(LPARAM(1)));
            hw
        };

        // Left sidebar: Wallpapers library (24px margins, 28px list row height)
        let lib_lbl = create(w!("STATIC"), w!("Wallpapers"), WINDOW_STYLE(0), WINDOW_EX_STYLE(0), 24, 20, 232, 24, 0);
        SendMessageW(lib_lbl, WM_SETFONT, Some(WPARAM(state.font_title.0 as usize)), Some(LPARAM(1)));

        state.list_box = create(
            w!("LISTBOX"),
            w!(""),
            WINDOW_STYLE(LBS_NOTIFY as u32 | LBS_OWNERDRAWFIXED as u32 | LBS_NOINTEGRALHEIGHT as u32)
                | WS_VSCROLL
                | WS_TABSTOP,
            WINDOW_EX_STYLE(0),
            16,
            52,
            240,
            280,
            ID_LIST,
        );
        SendMessageW(state.list_box, LB_SETITEMHEIGHT, Some(WPARAM(0)), Some(LPARAM(sc(32) as isize)));
        state.add_btn = create(w!("BUTTON"), w!("+ Add"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, WINDOW_EX_STYLE(0), 16, 344, 114, 34, ID_ADD_BTN);
        state.remove_btn = create(w!("BUTTON"), w!("Remove"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, WINDOW_EX_STYLE(0), 142, 344, 114, 34, ID_REMOVE_BTN);

        // Right detail pane: Selected wallpaper, Mode, Quality/Color (ASCII only), Apply/Pause/Stop
        state.preview_lbl = create(w!("STATIC"), w!("Select or add a wallpaper"), WINDOW_STYLE(0), WINDOW_EX_STYLE(0), 296, 20, 396, 48, ID_PREVIEW_LBL);
        SendMessageW(state.preview_lbl, WM_SETFONT, Some(WPARAM(state.font_title.0 as usize)), Some(LPARAM(1)));

        create(w!("STATIC"), w!("Mode"), WINDOW_STYLE(0), WINDOW_EX_STYLE(0), 296, 84, 72, 24, 0);
        state.mode_combo = create(w!("COMBOBOX"), w!(""), WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP, WINDOW_EX_STYLE(0), 372, 80, 320, 120, ID_MODE_COMBO);
        for m in ["Original", "ASCII"] {
            let wm = to_wide(m);
            SendMessageW(state.mode_combo, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(wm.as_ptr() as isize)));
        }

        state.preset_lbl = create(w!("STATIC"), w!("Quality"), WINDOW_STYLE(0), WINDOW_EX_STYLE(0), 296, 124, 72, 24, ID_PRESET_LBL);
        state.preset_combo = create(w!("COMBOBOX"), w!(""), WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP, WINDOW_EX_STYLE(0), 372, 120, 320, 220, ID_PRESET_COMBO);
        for (label, _, _, _) in PRESETS {
            let wl = to_wide(label);
            SendMessageW(state.preset_combo, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(wl.as_ptr() as isize)));
        }

        state.color_lbl = create(w!("STATIC"), w!("Color"), WINDOW_STYLE(0), WINDOW_EX_STYLE(0), 296, 164, 72, 24, ID_COLOR_LBL);
        state.color_combo = create(w!("COMBOBOX"), w!(""), WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP, WINDOW_EX_STYLE(0), 372, 160, 320, 160, ID_COLOR_COMBO);
        for (label, _) in COLORS {
            let wc = to_wide(label);
            SendMessageW(state.color_combo, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(wc.as_ptr() as isize)));
        }

        state.apply_btn = create(w!("BUTTON"), w!("Apply"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, WINDOW_EX_STYLE(0), 296, 214, 124, 38, ID_APPLY_BTN);
        state.pause_btn = create(w!("BUTTON"), w!("Pause"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_DISABLED | WS_TABSTOP, WINDOW_EX_STYLE(0), 432, 214, 124, 38, ID_PAUSE_BTN);
        state.stop_btn = create(w!("BUTTON"), w!("Stop"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_DISABLED | WS_TABSTOP, WINDOW_EX_STYLE(0), 568, 214, 124, 38, ID_STOP_BTN);

        // Bottom: Progress, Cancel, Status, Settings
        state.progress_bar = create(w!("msctls_progress32"), w!(""), WINDOW_STYLE(0), WINDOW_EX_STYLE(0), 296, 272, 288, 18, ID_PROGRESS);
        state.cancel_btn = create(w!("BUTTON"), w!("Cancel"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, WINDOW_EX_STYLE(0), 594, 266, 98, 30, ID_CANCEL_BTN);
        let _ = ShowWindow(state.progress_bar, SW_HIDE);
        let _ = ShowWindow(state.cancel_btn, SW_HIDE);

        state.status_lbl = create(w!("STATIC"), w!("Ready."), WINDOW_STYLE(0), WINDOW_EX_STYLE(0), 296, 342, 290, 40, ID_STATUS);
        state.settings_btn = create(w!("BUTTON"), w!("Settings"), WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP, WINDOW_EX_STYLE(0), 594, 344, 98, 34, ID_SETTINGS_BTN);

        add_tray_icon(state);
        refresh_list(state, if state.library.is_empty() { None } else { Some(0) });
        sync_right_panel(state);
        return LRESULT(0);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *state_ptr;

    match msg {
        WM_ERASEBKGND => {
            let hdc = HDC(wparam.0 as *mut _);
            let dpi = GetDpiForSystem() as i32;
            let sc = |v: i32| v * dpi / 96;
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            // Main pane background
            FillRect(hdc, &rc, state.brush_bg);
            // macOS-style sidebar background + 1px divider
            let side_rc = RECT { left: 0, top: 0, right: sc(272), bottom: rc.bottom };
            let side_br = CreateSolidBrush(COLORREF(CLR_SIDEBAR));
            FillRect(hdc, &side_rc, side_br);
            let _ = DeleteObject(side_br.into());
            let div_rc = RECT { left: sc(272), top: 0, right: sc(273), bottom: rc.bottom };
            let div_br = CreateSolidBrush(COLORREF(CLR_BORDER));
            FillRect(hdc, &div_rc, div_br);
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
            let in_sidebar = pt[0].x < (272 * dpi / 96);
            let _ = SetTextColor(hdc, COLORREF(CLR_TEXT));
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
            if dis.CtlID == ID_LIST as u32 {
                draw_list_item(dis, state);
            } else {
                draw_owner_button(dis, state);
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
                        let next_sel = if state.library.is_empty() { None } else { Some(idx.min(state.library.len() - 1)) };
                        refresh_list(state, next_sel);
                        sync_right_panel(state);
                    }
                }
                ID_LIST if code == LBN_SELCHANGE => sync_right_panel(state),
                ID_MODE_COMBO if code == CBN_SELCHANGE => {
                    if let Some(idx) = list_index(state.list_box) {
                        state.library[idx].mode = if combo_index(state.mode_combo) == 0 {
                            WallpaperMode::Original
                        } else {
                            WallpaperMode::Ascii
                        };
                        save_library(&state.library);
                        refresh_list(state, Some(idx));
                        sync_right_panel(state);
                    }
                }
                ID_PRESET_COMBO if code == CBN_SELCHANGE => {
                    if let Some(idx) = list_index(state.list_box) {
                        let p = combo_index(state.preset_combo);
                        if state.library[idx].preset_idx != p {
                            state.library[idx].preset_idx = p;
                            state.library[idx].asc_path = None; // re-convert on next Apply
                            save_library(&state.library);
                        }
                    }
                }
                ID_COLOR_COMBO if code == CBN_SELCHANGE => {
                    if let Some(idx) = list_index(state.list_box) {
                        state.library[idx].color_idx = combo_index(state.color_combo);
                        save_library(&state.library);
                        if state.player.is_some() && state.library[idx].mode == WallpaperMode::Ascii {
                            apply_item(state, idx);
                        }
                    }
                }
                ID_APPLY_BTN => {
                    if let Some(idx) = list_index(state.list_box) {
                        apply_item(state, idx);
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
                x if x == ID_TRAY_OPEN as isize => {
                    ensure_ui_resources(state);
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                }
                x if x == ID_TRAY_PAUSE as isize => {
                    if let Some(ref p) = state.player {
                        let next = !p.is_paused();
                        p.set_paused(next);
                        set_text(state.pause_btn, if next { "Resume" } else { "Pause" });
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
        WM_PACK_PROGRESS => {
            let frames = wparam.0 as i32;
            SendMessageW(state.progress_bar, PBM_SETPOS, Some(WPARAM((frames % 300) as usize)), Some(LPARAM(0)));
            set_text(state.status_lbl, &format!("Converting... {frames} frames processed"));
            LRESULT(0)
        }
        WM_PACK_DONE => {
            let res = Box::from_raw(lparam.0 as *mut PackResult);
            state.converting = false;
            state.cancel_flag = None;
            let _ = ShowWindow(state.progress_bar, SW_HIDE);
            let _ = ShowWindow(state.cancel_btn, SW_HIDE);
            let _ = EnableWindow(state.apply_btn, true);
            let _ = EnableWindow(state.add_btn, true);
            match res.outcome {
                Ok(asc_path) => {
                    if res.item_idx < state.library.len() {
                        state.library[res.item_idx].asc_path = Some(asc_path);
                        save_library(&state.library);
                        apply_item(state, res.item_idx);
                    }
                }
                Err(err) => set_text(state.status_lbl, &format!("Conversion: {err}")),
            }
            LRESULT(0)
        }
        WM_TRAY => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONDBLCLK || ev == WM_LBUTTONUP {
                ensure_ui_resources(state);
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(state);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // Hide to tray and free UI GDI resources + trim working set while keeping wallpaper running.
            let _ = ShowWindow(hwnd, SW_HIDE);
            free_ui_resources(state);
            play::trim_working_set();
            LRESULT(0)
        }
        WM_DESTROY => {
            stop_wallpaper(state);
            remove_tray_icon(state);
            free_ui_resources(state);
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
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES | ICC_PROGRESS_CLASS,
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
        let width = 728 * dpi / 96;
        let height = 436 * dpi / 96;
        let x = (GetSystemMetrics(SM_CXSCREEN) - width) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - height) / 2;

        let config = load_config();
        let library = load_library();

        let state = Box::new(AppState {
            hwnd: HWND::default(),
            inst,
            list_box: HWND::default(),
            add_btn: HWND::default(),
            remove_btn: HWND::default(),
            preview_lbl: HWND::default(),
            mode_combo: HWND::default(),
            preset_lbl: HWND::default(),
            preset_combo: HWND::default(),
            color_lbl: HWND::default(),
            color_combo: HWND::default(),
            apply_btn: HWND::default(),
            pause_btn: HWND::default(),
            stop_btn: HWND::default(),
            progress_bar: HWND::default(),
            cancel_btn: HWND::default(),
            settings_btn: HWND::default(),
            status_lbl: HWND::default(),
            font_title: HFONT::default(),
            font_body: HFONT::default(),
            brush_bg: HBRUSH::default(),
            brush_sidebar: HBRUSH::default(),
            brush_card: HBRUSH::default(),
            config,
            library,
            player: None,
            converting: false,
            cancel_flag: None,
            tray_added: false,
        });
        let state_ptr = Box::into_raw(state);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("asciiwall_ui"),
            w!("asciiwall"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(inst),
            Some(state_ptr.cast()),
        )?;

        if autostart {
            let state = &mut *state_ptr;
            // Restore last wallpaper silently in background.
            if let Some(src) = state.config.last_source.clone() {
                if let Some(idx) = state.library.iter().position(|it| it.source_path == src) {
                    apply_item(state, idx);
                } else if let Some(asc) = state.config.last_asc.clone() {
                    if asc.is_file() {
                        let color = COLORS[state.config.last_color.min(COLORS.len() - 1)].1;
                        let policy = pause_policy(&state.config);
                        if let Ok(handle) = play::spawn(asc.to_string_lossy().into_owned(), color, policy) {
                            state.player = Some(handle);
                            let _ = EnableWindow(state.pause_btn, true);
                            let _ = EnableWindow(state.stop_btn, true);
                        }
                    }
                }
            }
            free_ui_resources(state);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}
