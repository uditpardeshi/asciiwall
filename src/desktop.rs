//! Self-contained Windows desktop wallpaper attachment, window styling,
//! PerMonitorV2 coordinate mapping, Z-order enforcement, and self-healing recovery.
//!
//! Supports:
//! - Mode A (`Raised24H2`): Windows 11 24H2/25H2/26H2+ where `Progman` carries
//!   `WS_EX_NOREDIRECTIONBITMAP` (`0x0020_0000`) and hosts both `SHELLDLL_DefView`
//!   and `WorkerW` as direct siblings. The wallpaper is attached as a `WS_EX_LAYERED`
//!   `WS_CHILD` of `Progman` sandwiched strictly between `SHELLDLL_DefView` (above)
//!   and every `WorkerW` child (below).
//! - Mode B (`LegacyWorkerW`): Windows 10 / Windows 11 pre-24H2 where `WorkerW` is a
//!   top-level sibling following the window containing `SHELLDLL_DefView`.
//! - Mode C (`ShellBackdrop`): Generic compatibility path when native desktop icons
//!   are hidden and a non-topmost full-monitor third-party shell backdrop sits above `Progman`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::core::{w, BOOL};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETSTATE, ABM_GETTASKBARPOS,
    ABS_AUTOHIDE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::play::log_line;

const WM_SPAWN_WORKER: u32 = 0x052C;
const WS_EX_NOREDIRECTIONBITMAP_VAL: u32 = 0x0020_0000;
const WM_DPICHANGED_MSG: u32 = 0x02E0;

static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
static REATTACH_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn ensure_taskbar_created_msg() -> u32 {
    let cur = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    if cur != 0 {
        return cur;
    }
    let msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED_MSG.store(msg, Ordering::Relaxed);
    msg
}

pub fn take_reattach_requested() -> bool {
    REATTACH_REQUESTED.swap(false, Ordering::AcqRel)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DesktopMode {
    Raised24H2,
    LegacyWorkerW,
    ShellBackdrop,
}

impl DesktopMode {
    pub fn as_str(self) -> &'static str {
        match self {
            DesktopMode::Raised24H2 => "Raised24H2 (Progman child, WS_EX_LAYERED)",
            DesktopMode::LegacyWorkerW => "LegacyWorkerW (Win10/pre-24H2)",
            DesktopMode::ShellBackdrop => "ShellBackdrop (popup overlay)",
        }
    }
}

#[derive(Clone, Copy)]
pub struct DesktopHost {
    pub hwnd: HWND,
    pub parent: HWND,
    pub mode: DesktopMode,
    pub backdrop: Option<HWND>,
    pub progman: HWND,
    pub shell_def_view: HWND,
    pub workerw: HWND,
    pub monitor_rect: RECT,
    #[allow(dead_code)]
    pub client_rect: RECT,
}

impl DesktopHost {
    pub fn width(&self) -> i32 {
        (self.monitor_rect.right - self.monitor_rect.left).max(1)
    }

    pub fn height(&self) -> i32 {
        (self.monitor_rect.bottom - self.monitor_rect.top).max(1)
    }

    /// Reveals the wallpaper window only after frame 1 is presented so DWM never ghosts it.
    pub unsafe fn reveal(&self) {
        self.enforce_zorder();
        let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        let vis = IsWindowVisible(self.hwnd).as_bool();
        let mut cr = RECT::default();
        let _ = GetClientRect(self.hwnd, &mut cr);
        let cw = cr.right - cr.left;
        let ch = cr.bottom - cr.top;
        let mw = self.monitor_rect.right - self.monitor_rect.left;
        let mh = self.monitor_rect.bottom - self.monitor_rect.top;
        let parent_ok = match self.mode {
            DesktopMode::ShellBackdrop => true,
            _ => GetParent(self.hwnd) == Ok(self.parent),
        };
        log_line(&format!(
            "desktop reveal: hwnd={:?} mode={} visible={} parent_ok={} client={}x{} mon={}x{}",
            self.hwnd.0,
            self.mode.as_str(),
            vis,
            parent_ok,
            cw,
            ch,
            mw,
            mh
        ));
    }

    pub unsafe fn apply_opacity(&self, alpha: u8) {
        let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
        if (ex & WS_EX_LAYERED.0) == 0 && (self.mode == DesktopMode::Raised24H2 || alpha < 255) {
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, (ex | WS_EX_LAYERED.0) as isize);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
        if (ex & WS_EX_LAYERED.0) != 0 || self.mode == DesktopMode::Raised24H2 || alpha < 255 {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
        }
    }

    /// Enforces strict Z-order without any Explorer IPC.
    /// Never reveals a hidden window before `reveal()` is called after frame 1.
    pub unsafe fn enforce_zorder(&self) {
        let show_flag = if IsWindowVisible(self.hwnd).as_bool() {
            SWP_SHOWWINDOW
        } else {
            SET_WINDOW_POS_FLAGS(0)
        };
        match self.mode {
            DesktopMode::Raised24H2 => {
                if self.shell_def_view.is_invalid() || self.progman.is_invalid() {
                    return;
                }
                let next_below_icons = GetWindow(self.shell_def_view, GW_HWNDNEXT).unwrap_or_default();
                if next_below_icons != self.hwnd {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(self.shell_def_view),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | show_flag,
                    );
                }
                // Keep every WorkerW child of Progman strictly below our live wallpaper layer
                // without swapping multiple WorkerW siblings against each other.
                let mut prev: Option<HWND> = None;
                let mut anchor = self.hwnd;
                for _ in 0..8 {
                    match FindWindowExW(Some(self.progman), prev, w!("WorkerW"), None) {
                        Ok(w) if !w.is_invalid() => {
                            if GetWindow(anchor, GW_HWNDNEXT).unwrap_or_default() != w {
                                let _ = SetWindowPos(
                                    w,
                                    Some(anchor),
                                    0,
                                    0,
                                    0,
                                    0,
                                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                                );
                            }
                            anchor = w;
                            prev = Some(w);
                        }
                        _ => break,
                    }
                }
            }
            DesktopMode::LegacyWorkerW => {
                if !self.workerw.is_invalid()
                    && GetWindow(self.workerw, GW_CHILD).unwrap_or_default() != self.hwnd
                {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_TOP),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | show_flag,
                    );
                }
            }
            DesktopMode::ShellBackdrop => {
                if let Some(b) = self.backdrop {
                    if IsWindow(Some(b)).as_bool() {
                        sync_backdrop_overlay(self.hwnd, b, self.monitor_rect);
                    }
                }
            }
        }
    }

    /// Lightweight watchdog check: returns `false` when full re-attachment is required.
    pub unsafe fn check_healthy(&self, last_icons_vis: &mut bool) -> bool {
        if take_reattach_requested() {
            log_line("desktop watchdog: reattach requested by shell/display event");
            return false;
        }
        if !IsWindow(Some(self.hwnd)).as_bool() {
            log_line("desktop watchdog: wallpaper hwnd destroyed");
            return false;
        }
        let cur_mon = primary_monitor_rect();
        if cur_mon != self.monitor_rect {
            log_line(&format!(
                "desktop watchdog: monitor rect changed ({},{},{},{}) -> ({},{},{},{})",
                self.monitor_rect.left, self.monitor_rect.top, self.monitor_rect.right, self.monitor_rect.bottom,
                cur_mon.left, cur_mon.top, cur_mon.right, cur_mon.bottom
            ));
            return false;
        }
        let icons_vis = desktop_icons_visible();
        if icons_vis != *last_icons_vis {
            *last_icons_vis = icons_vis;
            log_line(&format!("desktop watchdog: desktop icons visibility -> {icons_vis}"));
            return false;
        }
        match self.mode {
            DesktopMode::Raised24H2 | DesktopMode::LegacyWorkerW => {
                if !IsWindow(Some(self.parent)).as_bool() {
                    log_line("desktop watchdog: parent host window lost");
                    return false;
                }
                let actual_parent = GetParent(self.hwnd).unwrap_or_default();
                if actual_parent != self.parent {
                    log_line(&format!(
                        "desktop watchdog: reparented unexpectedly (expected={:?} actual={:?})",
                        self.parent.0, actual_parent.0
                    ));
                    return false;
                }
                if self.mode == DesktopMode::Raised24H2 && !IsWindow(Some(self.shell_def_view)).as_bool() {
                    log_line("desktop watchdog: SHELLDLL_DefView handle lost");
                    return false;
                }
                if self.mode == DesktopMode::LegacyWorkerW && has_shell_backdrop() {
                    return false;
                }
                if self.mode == DesktopMode::Raised24H2 && has_shell_backdrop() {
                    return false;
                }
                self.enforce_zorder();
                true
            }
            DesktopMode::ShellBackdrop => {
                self.backdrop.is_some_and(|b| IsWindow(Some(b)).as_bool())
            }
        }
    }
}

unsafe extern "system" fn wallpaper_wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let tc = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    if tc != 0 && m == tc {
        REATTACH_REQUESTED.store(true, Ordering::Release);
        return LRESULT(0);
    }
    match m {
        WM_NCHITTEST => LRESULT(-1), // HTTRANSPARENT: pass clicks & taskbar edge hovers through
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_DISPLAYCHANGE | WM_DPICHANGED_MSG => {
            REATTACH_REQUESTED.store(true, Ordering::Release);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}

/// Forces Progman/WorkerW to repaint after destroying the wallpaper window so the last
/// frame never lingers on Win11 24H2+.
pub unsafe fn refresh_desktop_after_destroy(progman: HWND) {
    if !progman.is_invalid() && IsWindow(Some(progman)).as_bool() {
        let _ = RedrawWindow(
            Some(progman),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
    }
}

pub unsafe fn is_shell_class(cls: &str) -> bool {
    matches!(
        cls,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
    )
}

/// Returns the full physical `rcMonitor` bounds (never `rcWork`) for the primary monitor.
pub unsafe fn primary_monitor_rect() -> RECT {
    let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(mon, &mut mi).as_bool()
        && mi.rcMonitor.right > mi.rcMonitor.left
        && mi.rcMonitor.bottom > mi.rcMonitor.top
    {
        return mi.rcMonitor;
    }
    RECT {
        left: 0,
        top: 0,
        right: GetSystemMetrics(SM_CXSCREEN).max(640),
        bottom: GetSystemMetrics(SM_CYSCREEN).max(360),
    }
}

/// Converts a screen-space rectangle into `parent`'s client coordinate space.
/// Handles 125%/150% DPI scaling and multi-monitor layouts with negative origins.
pub unsafe fn screen_rect_to_parent(parent: HWND, rc: RECT) -> RECT {
    let mut pts = [
        POINT { x: rc.left, y: rc.top },
        POINT { x: rc.right, y: rc.bottom },
    ];
    MapWindowPoints(None, Some(parent), &mut pts);
    RECT {
        left: pts[0].x,
        top: pts[0].y,
        right: pts[1].x,
        bottom: pts[1].y,
    }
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
/// above `Progman` when native Windows desktop icons are hidden.
pub unsafe fn find_shell_backdrop() -> Option<HWND> {
    if desktop_icons_visible() {
        return None;
    }
    let progman = FindWindowW(w!("Progman"), None).ok()?;
    let mon = primary_monitor_rect();
    let sw = mon.right - mon.left;
    let sh = mon.bottom - mon.top;
    let my_pid = GetCurrentProcessId();
    let mut name = [0u16; 64];
    let mut cur = GetWindow(progman, GW_HWNDPREV).ok();
    for _ in 0..16 {
        let Some(h) = cur else { break };
        if h.is_invalid() {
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

/// Computes a safe overlay rect that avoids suppressing auto-hide taskbar hover reveals.
unsafe fn compute_safe_overlay_rect(backdrop: Option<HWND>, mon: RECT) -> RECT {
    let mut rc = mon;
    if let Some(b) = backdrop {
        let mut br = RECT::default();
        if GetWindowRect(b, &mut br).is_ok() && br.right > br.left && br.bottom > br.top {
            rc.left = br.left.max(mon.left);
            rc.top = br.top.max(mon.top);
            rc.right = br.right.min(mon.right);
            rc.bottom = br.bottom.min(mon.bottom);
        }
    }
    let mut abd = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    let state = SHAppBarMessage(ABM_GETSTATE, &mut abd);
    let margin = if (state & ABS_AUTOHIDE as usize) != 0 { 2 } else { 1 };
    let mut pos = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    if SHAppBarMessage(ABM_GETTASKBARPOS, &mut pos) != 0 {
        match pos.uEdge {
            ABE_LEFT => rc.left = rc.left.max(mon.left + margin),
            ABE_TOP => rc.top = rc.top.max(mon.top + margin),
            ABE_RIGHT => rc.right = rc.right.min(mon.right - margin),
            ABE_BOTTOM => rc.bottom = rc.bottom.min(mon.bottom - margin),
            _ => rc.bottom = rc.bottom.min(mon.bottom - margin),
        }
    }
    if rc.left <= mon.left && rc.top <= mon.top && rc.right >= mon.right && rc.bottom >= mon.bottom {
        rc.bottom = mon.bottom - 1;
    }
    rc
}

pub unsafe fn sync_backdrop_overlay(hwnd: HWND, backdrop: HWND, mon: RECT) {
    let want = compute_safe_overlay_rect(Some(backdrop), mon);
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

/// Caches `SHAppBarMessage` (synchronous Explorer IPC) so backdrop bounds refresh every 2s.
pub struct BackdropCache {
    want: RECT,
    rect_checked: Option<Instant>,
    z_checked: Option<Instant>,
    last_mon: RECT,
}

impl BackdropCache {
    pub fn new() -> Self {
        Self {
            want: RECT::default(),
            rect_checked: None,
            z_checked: None,
            last_mon: RECT::default(),
        }
    }

    pub unsafe fn sync(&mut self, hwnd: HWND, backdrop: HWND, mon: RECT) {
        let now = Instant::now();
        let need_rect = self.last_mon != mon
            || self
                .rect_checked
                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2));
        if need_rect {
            self.want = compute_safe_overlay_rect(Some(backdrop), mon);
            self.rect_checked = Some(now);
            self.last_mon = mon;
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

struct LegacyFind {
    def_view: HWND,
    workerw: HWND,
}

unsafe extern "system" fn enum_legacy_worker(top: HWND, out: LPARAM) -> BOOL {
    if let Ok(dv) = FindWindowExW(Some(top), None, w!("SHELLDLL_DefView"), None) {
        if !dv.is_invalid() {
            let res = &mut *(out.0 as *mut LegacyFind);
            res.def_view = dv;
            if let Ok(w) = FindWindowExW(None, Some(top), w!("WorkerW"), None) {
                res.workerw = w;
            }
            return false.into();
        }
    }
    true.into()
}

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

/// Reparents cleanly (handling windows-rs's null-previous-parent false error),
/// applies strict Task-View / Alt+Tab / Taskbar hiding styles, flushes frame changes,
/// and applies `WS_EX_LAYERED` + `LWA_ALPHA` before any DXGI swapchain is created.
unsafe fn apply_child_styles_and_parent(
    hwnd: HWND,
    parent: HWND,
    add_layered: bool,
    alpha: u8,
) -> Result<(), String> {
    let _ = ShowWindow(hwnd, SW_HIDE);

    // For a newly created top-level window, SetParent returns HWND(0) (previous parent)
    // even on success, which windows-rs wraps as Err(...). Clear last error, ignore the
    // return value, and verify with GetParent(hwnd) == Ok(parent) after style sync.
    SetLastError(WIN32_ERROR(0));
    let _ = SetParent(hwnd, Some(parent));

    let strip_style = WS_CAPTION.0
        | WS_THICKFRAME.0
        | WS_MINIMIZEBOX.0
        | WS_MAXIMIZEBOX.0
        | WS_SYSMENU.0
        | WS_POPUP.0
        | WS_OVERLAPPEDWINDOW.0;
    let cur_style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
    let new_style = (cur_style & !strip_style) | WS_CHILD.0 | WS_CLIPSIBLINGS.0;
    SetWindowLongPtrW(hwnd, GWL_STYLE, new_style as isize);

    let strip_ex = WS_EX_APPWINDOW.0
        | WS_EX_WINDOWEDGE.0
        | WS_EX_CLIENTEDGE.0
        | WS_EX_DLGMODALFRAME.0;
    let cur_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let mut new_ex = (cur_ex & !strip_ex) | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0;
    if add_layered {
        new_ex |= WS_EX_LAYERED.0;
    }
    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex as isize);

    let _ = SetWindowPos(
        hwnd,
        None,
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
    );

    let actual_res = GetParent(hwnd);
    if actual_res != Ok(parent) {
        let last_err = GetLastError();
        let actual_hwnd = actual_res.unwrap_or_default();
        return Err(format!(
            "SetParent verification failed (expected={:?}, actual={:?}, last_error={:?})",
            parent.0, actual_hwnd.0, last_err
        ));
    }

    if (new_ex & WS_EX_LAYERED.0) != 0 {
        SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA)
            .map_err(|e| format!("SetLayeredWindowAttributes failed: {e}"))?;
    }
    Ok(())
}

/// Creates a hidden wallpaper window, detects the active Windows desktop architecture
/// (Win11 24H2+ Raised Desktop, Legacy WorkerW, or Shell Backdrop), strips taskbar/Alt+Tab/Task View
/// styles, attaches strictly behind desktop icons, and logs full diagnostic info.
///
/// Never leaves a visible orphan top-level window if attachment fails.
pub unsafe fn attach_desktop_window(alpha: u8) -> Result<DesktopHost, String> {
    ensure_taskbar_created_msg();
    let instance: HINSTANCE = GetModuleHandleW(None).map_err(|e| e.to_string())?.into();
    let class = WNDCLASSW {
        lpfnWndProc: Some(wallpaper_wndproc),
        hInstance: instance,
        lpszClassName: w!("asciiwall"),
        ..Default::default()
    };
    RegisterClassW(&class);

    let mon = primary_monitor_rect();

    // Mode C: Third-party desktop backdrop shell (only when native desktop icons are hidden).
    if let Some(backdrop) = find_shell_backdrop() {
        let rc = compute_safe_overlay_rect(Some(backdrop), mon);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            w!("asciiwall"),
            w!("asciiwall"),
            WS_POPUP, // Created hidden; revealed via host.reveal() after frame 1
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            None,
            None,
            Some(instance),
            None,
        )
        .map_err(|e| format!("CreateWindowExW (backdrop) failed: {e}"))?;
        if let Err(e) = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA) {
            let _ = DestroyWindow(hwnd);
            return Err(format!("SetLayeredWindowAttributes (backdrop) failed: {e}"));
        }
        sync_backdrop_overlay(hwnd, backdrop, mon);
        let host = DesktopHost {
            hwnd,
            parent: HWND::default(),
            mode: DesktopMode::ShellBackdrop,
            backdrop: Some(backdrop),
            progman: HWND::default(),
            shell_def_view: HWND::default(),
            workerw: HWND::default(),
            monitor_rect: mon,
            client_rect: rc,
        };
        log_line(&format!(
            "desktop attach mode={} hwnd={:?} backdrop={:?} mon=({},{},{},{}) rect=({},{},{},{}) alpha={}",
            host.mode.as_str(),
            hwnd.0,
            backdrop.0,
            mon.left, mon.top, mon.right, mon.bottom,
            rc.left, rc.top, rc.right, rc.bottom,
            alpha
        ));
        return Ok(host);
    }

    let progman = FindWindowW(w!("Progman"), None)
        .map_err(|e| format!("Progman window not found: {e}"))?;

    // Ask Progman to spawn its WorkerW helper once, then retry detection cleanly
    // for slower laptops / post-Explorer-restart startup timing (~640ms budget).
    let mut def_view = HWND::default();
    let mut child_worker = HWND::default();
    let mut legacy = LegacyFind {
        def_view: HWND::default(),
        workerw: HWND::default(),
    };
    let mut is_raised = false;

    let _ = SendMessageTimeoutW(
        progman,
        WM_SPAWN_WORKER,
        WPARAM(0xD),
        LPARAM(0x1),
        SMTO_NORMAL,
        1000,
        None,
    );

    for attempt in 0..8 {
        let prog_ex = GetWindowLongPtrW(progman, GWL_EXSTYLE) as u32;
        let dv = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None).unwrap_or_default();
        let cw = FindWindowExW(Some(progman), None, w!("WorkerW"), None).unwrap_or_default();

        if (prog_ex & WS_EX_NOREDIRECTIONBITMAP_VAL) != 0 && !dv.is_invalid() {
            is_raised = true;
            def_view = dv;
            child_worker = cw;
            if !cw.is_invalid() || attempt >= 5 {
                break;
            }
        } else {
            legacy = LegacyFind {
                def_view: HWND::default(),
                workerw: HWND::default(),
            };
            let _ = EnumWindows(
                Some(enum_legacy_worker),
                LPARAM(&mut legacy as *mut _ as isize),
            );
            if !legacy.workerw.is_invalid() {
                break;
            }
            if !dv.is_invalid() && !cw.is_invalid() {
                // Fallback for transitional Win11 builds where DefView + WorkerW are Progman children
                // even if WS_EX_NOREDIRECTIONBITMAP isn't reported.
                is_raised = true;
                def_view = dv;
                child_worker = cw;
                break;
            }
            if attempt == 2 {
                let _ = SendMessageTimeoutW(
                    progman,
                    WM_SPAWN_WORKER,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_NORMAL,
                    1000,
                    None,
                );
            }
        }
        std::thread::sleep(Duration::from_millis(80));
    }

    let (mode, parent, shell_dv, target_worker) = if is_raised {
        (DesktopMode::Raised24H2, progman, def_view, child_worker)
    } else if !legacy.workerw.is_invalid() {
        (
            DesktopMode::LegacyWorkerW,
            legacy.workerw,
            legacy.def_view,
            legacy.workerw,
        )
    } else {
        log_line(&format!(
            "desktop attach FAILED: progman={:?} ex=0x{:x} dv={:?} cw={:?} legacy_w={:?}",
            progman.0,
            GetWindowLongPtrW(progman, GWL_EXSTYLE) as u32,
            def_view.0,
            child_worker.0,
            legacy.workerw.0
        ));
        return Err("could not find Windows desktop layer (Progman/WorkerW)".into());
    };

    // Create strictly hidden as an unowned tool window before modifying styles and reparenting.
    let hwnd = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        w!("asciiwall"),
        w!("asciiwall"),
        WS_POPUP,
        mon.left,
        mon.top,
        mon.right - mon.left,
        mon.bottom - mon.top,
        None,
        None,
        Some(instance),
        None,
    )
    .map_err(|e| format!("CreateWindowExW (wallpaper) failed: {e}"))?;

    // Mode A (Win11 24H2+) requires WS_EX_LAYERED + SetLayeredWindowAttributes(..., 255, LWA_ALPHA)
    // so Progman composites the child window cleanly above WorkerW.
    let need_layered = mode == DesktopMode::Raised24H2 || alpha < 255;
    if let Err(e) = apply_child_styles_and_parent(hwnd, parent, need_layered, alpha) {
        let _ = DestroyWindow(hwnd);
        log_line(&format!("desktop attach error: {e}"));
        return Err(e);
    }

    let client_rc = screen_rect_to_parent(parent, mon);
    let cw = client_rc.right - client_rc.left;
    let ch = client_rc.bottom - client_rc.top;
    if cw <= 0 || ch <= 0 {
        let _ = DestroyWindow(hwnd);
        let msg = format!(
            "desktop attach error: invalid mapped client rect ({},{},{},{}) for mon ({},{},{},{})",
            client_rc.left, client_rc.top, client_rc.right, client_rc.bottom,
            mon.left, mon.top, mon.right, mon.bottom
        );
        log_line(&msg);
        return Err(msg);
    }
    let insert_after = if mode == DesktopMode::Raised24H2 && !shell_dv.is_invalid() {
        shell_dv
    } else {
        HWND_TOP
    };
    let _ = SetWindowPos(
        hwnd,
        Some(insert_after),
        client_rc.left,
        client_rc.top,
        cw,
        ch,
        SWP_NOACTIVATE | SWP_FRAMECHANGED,
    );

    let host = DesktopHost {
        hwnd,
        parent,
        mode,
        backdrop: None,
        progman,
        shell_def_view: shell_dv,
        workerw: target_worker,
        monitor_rect: mon,
        client_rect: client_rc,
    };
    host.enforce_zorder();

    let prog_ex = GetWindowLongPtrW(progman, GWL_EXSTYLE) as u32;
    log_line(&format!(
        "desktop attach mode={} progman={:?}(ex=0x{:x}) icons={:?} workerw={:?} parent={:?} hwnd={:?} mon=({},{},{},{}) client=({},{},{},{}) layered={} alpha={}",
        host.mode.as_str(),
        progman.0,
        prog_ex,
        shell_dv.0,
        target_worker.0,
        parent.0,
        hwnd.0,
        mon.left, mon.top, mon.right, mon.bottom,
        client_rc.left, client_rc.top, client_rc.right, client_rc.bottom,
        need_layered,
        alpha
    ));
    if mode == DesktopMode::Raised24H2 {
        log_progman_children(progman, hwnd);
    }
    Ok(host)
}
