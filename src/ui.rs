//! Native Windows UI popup for selecting a video, converting it to .asc,
//! and auto-applying it as the desktop ASCII wallpaper.

use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::pack::{self, Error};
use crate::play::{self, PlayHandle};

const ID_PRESET: isize = 101;
const ID_COLOR: isize = 102;
const ID_SELECT_BTN: isize = 103;
const ID_STOP_BTN: isize = 104;
const ID_STATUS: isize = 105;

const WM_PACK_DONE: u32 = WM_APP + 1;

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

struct AppState {
    hwnd: HWND,
    preset_combo: HWND,
    color_combo: HWND,
    select_btn: HWND,
    stop_btn: HWND,
    status_lbl: HWND,
    font_title: HFONT,
    font_body: HFONT,
    converting: bool,
    active_asc: Option<PathBuf>,
    active_name: Option<String>,
    player: Option<PlayHandle>,
}

struct PackResult {
    outcome: Result<(PathBuf, String), String>,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn cache_asc_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("asciiwall");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("current.asc")
}

unsafe fn set_status(state: &AppState, msg: &str) {
    let wmsg = to_wide(msg);
    let _ = SetWindowTextW(state.status_lbl, PCWSTR(wmsg.as_ptr()));
}

unsafe fn combo_index(combo: HWND) -> usize {
    let idx = SendMessageW(combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0;
    if idx < 0 { 0 } else { idx as usize }
}

unsafe fn apply_asc(state: &mut AppState, asc_path: &Path, display_name: &str) {
    if let Some(mut handle) = state.player.take() {
        handle.stop();
    }
    let color = COLORS[combo_index(state.color_combo).min(COLORS.len() - 1)].1;
    match play::spawn(asc_path.to_string_lossy().into_owned(), color) {
        Ok(handle) => {
            state.player = Some(handle);
            state.active_asc = Some(asc_path.to_path_buf());
            state.active_name = Some(display_name.to_string());
            let _ = EnableWindow(state.stop_btn, true);
            set_status(
                state,
                &format!(
                    "Wallpaper active: {display_name}\nMinimize or close to keep playing. Click Stop Wallpaper to restore."
                ),
            );
        }
        Err(e) => {
            let _ = EnableWindow(state.stop_btn, false);
            set_status(state, &format!("Failed to apply wallpaper: {e}"));
        }
    }
}

unsafe fn stop_wallpaper(state: &mut AppState) {
    if let Some(mut handle) = state.player.take() {
        handle.stop();
    }
    state.active_asc = None;
    state.active_name = None;
    let _ = EnableWindow(state.stop_btn, false);
    set_status(state, "Wallpaper stopped. Select a video to apply a new one.");
}

unsafe fn pick_video_file(owner: HWND) -> Option<PathBuf> {
    let mut filter: Vec<u16> = Vec::new();
    let add_part = |buf: &mut Vec<u16>, s: &str| {
        buf.extend(s.encode_utf16());
        buf.push(0);
    };
    add_part(&mut filter, "Video & ASCII Files");
    add_part(&mut filter, "*.mp4;*.mkv;*.mov;*.avi;*.webm;*.gif;*.wmv;*.m4v;*.asc");
    add_part(&mut filter, "Video Files");
    add_part(&mut filter, "*.mp4;*.mkv;*.mov;*.avi;*.webm;*.gif;*.wmv;*.m4v");
    add_part(&mut filter, "ASCII Movies (*.asc)");
    add_part(&mut filter, "*.asc");
    add_part(&mut filter, "All Files (*.*)");
    add_part(&mut filter, "*.*");
    filter.push(0);

    let mut file_buf = vec![0u16; 1024];
    let title = to_wide("Select Video for ASCII Wallpaper");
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

unsafe fn on_select_video(state: &mut AppState) {
    if state.converting {
        return;
    }
    let Some(path) = pick_video_file(state.hwnd) else {
        return;
    };
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());

    let is_asc = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("asc"))
        .unwrap_or(false);

    if is_asc {
        apply_asc(state, &path, &file_name);
        return;
    }

    let (_, cols, rows, fps) = PRESETS[combo_index(state.preset_combo).min(PRESETS.len() - 1)];
    let out_path = cache_asc_path();
    state.converting = true;
    let _ = EnableWindow(state.select_btn, false);
    set_status(
        state,
        &format!("Converting \"{file_name}\" ({cols}x{rows} @ {fps} fps)...\nPlease wait."),
    );

    let hwnd_val = state.hwnd.0 as isize;
    std::thread::spawn(move || {
        let in_str = path.to_string_lossy().into_owned();
        let out_str = out_path.to_string_lossy().into_owned();
        let outcome = pack::pack(&in_str, &out_str, cols, rows, fps)
            .map(|_| (out_path, file_name))
            .map_err(|e| e.to_string());
        let payload = Box::into_raw(Box::new(PackResult { outcome }));
        let _ = PostMessageW(
            Some(HWND(hwnd_val as *mut _)),
            WM_PACK_DONE,
            WPARAM(0),
            LPARAM(payload as isize),
        );
    });
}

unsafe fn make_font(dpi: i32, pt: i32, bold: bool) -> HFONT {
    let height = -(pt * dpi / 72);
    CreateFontW(
        height,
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

unsafe fn set_font(hwnd: HWND, font: HFONT) {
    SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let state_ptr = cs.lpCreateParams as *mut AppState;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let state = &mut *state_ptr;
        state.hwnd = hwnd;

        let dpi = GetDpiForSystem() as i32;
        let sc = |v: i32| v * dpi / 96;
        state.font_title = make_font(dpi, 13, true);
        state.font_body = make_font(dpi, 9, false);

        let inst = cs.hInstance;
        let create = |class: PCWSTR,
                      text: PCWSTR,
                      style: WINDOW_STYLE,
                      x: i32,
                      y: i32,
                      w: i32,
                      h: i32,
                      id: isize|
         -> HWND {
            CreateWindowExW(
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
            .unwrap_or_default()
        };

        let title = create(
            w!("STATIC"),
            w!("ASCII Live Wallpaper"),
            WINDOW_STYLE(0),
            20,
            16,
            400,
            26,
            0,
        );
        set_font(title, state.font_title);

        let sub = create(
            w!("STATIC"),
            w!("Select a video to convert and auto-apply behind your desktop icons."),
            WINDOW_STYLE(0),
            20,
            44,
            400,
            20,
            0,
        );
        set_font(sub, state.font_body);

        let preset_lbl = create(
            w!("STATIC"),
            w!("Quality:"),
            WINDOW_STYLE(0),
            20,
            82,
            70,
            22,
            0,
        );
        set_font(preset_lbl, state.font_body);

        state.preset_combo = create(
            w!("COMBOBOX"),
            w!(""),
            WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP,
            95,
            78,
            325,
            210,
            ID_PRESET,
        );
        set_font(state.preset_combo, state.font_body);
        for (label, _, _, _) in PRESETS {
            let wlabel = to_wide(label);
            SendMessageW(
                state.preset_combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wlabel.as_ptr() as isize)),
            );
        }
        SendMessageW(state.preset_combo, CB_SETCURSEL, Some(WPARAM(0)), Some(LPARAM(0)));

        let color_lbl = create(
            w!("STATIC"),
            w!("Color:"),
            WINDOW_STYLE(0),
            20,
            118,
            70,
            22,
            0,
        );
        set_font(color_lbl, state.font_body);

        state.color_combo = create(
            w!("COMBOBOX"),
            w!(""),
            WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP,
            95,
            114,
            325,
            140,
            ID_COLOR,
        );
        set_font(state.color_combo, state.font_body);
        for (label, _) in COLORS {
            let wlabel = to_wide(label);
            SendMessageW(
                state.color_combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wlabel.as_ptr() as isize)),
            );
        }
        SendMessageW(state.color_combo, CB_SETCURSEL, Some(WPARAM(0)), Some(LPARAM(0)));

        state.select_btn = create(
            w!("BUTTON"),
            w!("Select Video && Apply..."),
            WINDOW_STYLE(BS_DEFPUSHBUTTON as u32) | WS_TABSTOP,
            20,
            160,
            245,
            36,
            ID_SELECT_BTN,
        );
        set_font(state.select_btn, state.font_body);

        state.stop_btn = create(
            w!("BUTTON"),
            w!("Stop Wallpaper"),
            WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP | WS_DISABLED,
            275,
            160,
            145,
            36,
            ID_STOP_BTN,
        );
        set_font(state.stop_btn, state.font_body);

        state.status_lbl = create(
            w!("STATIC"),
            w!("Ready. Click \"Select Video & Apply...\" to choose a video (.mp4, .mkv, .gif, .asc)."),
            WINDOW_STYLE(0),
            20,
            212,
            400,
            56,
            ID_STATUS,
        );
        set_font(state.status_lbl, state.font_body);

        return LRESULT(0);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *state_ptr;

    match msg {
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut _);
            let _ = SetBkMode(hdc, TRANSPARENT);
            LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as isize;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match id {
                ID_SELECT_BTN => on_select_video(state),
                ID_STOP_BTN => stop_wallpaper(state),
                ID_COLOR if code == CBN_SELCHANGE => {
                    if let (Some(asc), Some(name)) =
                        (state.active_asc.clone(), state.active_name.clone())
                    {
                        apply_asc(state, &asc, &name);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_PACK_DONE => {
            let res = Box::from_raw(lparam.0 as *mut PackResult);
            state.converting = false;
            let _ = EnableWindow(state.select_btn, true);
            match res.outcome {
                Ok((asc_path, name)) => apply_asc(state, &asc_path, &name),
                Err(err) => set_status(state, &format!("Conversion failed: {err}")),
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if state.player.is_some() {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
                return LRESULT(0);
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            stop_wallpaper(state);
            if !state.font_title.is_invalid() {
                let _ = DeleteObject(state.font_title.into());
            }
            if !state.font_body.is_invalid() {
                let _ = DeleteObject(state.font_body.into());
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(state_ptr));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn run_popup() -> Result<(), Error> {
    unsafe {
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
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: w!("asciiwall_popup"),
            ..Default::default()
        };
        RegisterClassW(&class);

        let dpi = GetDpiForSystem() as i32;
        let width = 456 * dpi / 96;
        let height = 315 * dpi / 96;
        let x = (GetSystemMetrics(SM_CXSCREEN) - width) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - height) / 2;

        let state = Box::new(AppState {
            hwnd: HWND::default(),
            preset_combo: HWND::default(),
            color_combo: HWND::default(),
            select_btn: HWND::default(),
            stop_btn: HWND::default(),
            status_lbl: HWND::default(),
            font_title: HFONT::default(),
            font_body: HFONT::default(),
            converting: false,
            active_asc: None,
            active_name: None,
            player: None,
        });
        let state_ptr = Box::into_raw(state);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("asciiwall_popup"),
            w!("ASCII Wallpaper"),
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

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}
