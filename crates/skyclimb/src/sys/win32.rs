//! Plain Win32: window enumeration, process names, launching, closing, memory.

use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    MonitorFromRect, MonitorFromWindow,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_PER_MONITOR_AWARE, DPI_AWARENESS_SYSTEM_AWARE,
    DPI_AWARENESS_UNAWARE, GetAwarenessFromDpiAwarenessContext, GetDpiForMonitor, GetThreadDpiAwarenessContext, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindow, IsWindowVisible,
    MONITORINFOF_PRIMARY, PostMessageW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WM_CLOSE,
    WS_EX_TOOLWINDOW, WindowFromPhysicalPoint,
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

/// Window handle passed around as an integer so it is `Send` and printable.
pub type Hwnd = isize;

fn hwnd(h: Hwnd) -> HWND {
    HWND(h as *mut core::ffi::c_void)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn collect_cb(h: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: lp is the address of a live Vec<Hwnd> owned by the caller for the duration of the enumeration.
    let v = unsafe { &mut *(lp.0 as *mut Vec<Hwnd>) };
    v.push(h.0 as isize);
    BOOL(1)
}

/// Every top-level window (visible or not). Used for before/after launch diffs.
pub fn top_level_windows() -> Vec<Hwnd> {
    let mut v: Vec<Hwnd> = Vec::with_capacity(512);
    unsafe {
        let _ = EnumWindows(Some(collect_cb), LPARAM(&mut v as *mut Vec<Hwnd> as isize));
    }
    v
}

pub fn child_windows(parent: Hwnd) -> Vec<Hwnd> {
    let mut v: Vec<Hwnd> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(Some(hwnd(parent)), Some(collect_cb), LPARAM(&mut v as *mut Vec<Hwnd> as isize));
    }
    v
}

#[derive(Debug, Clone)]
pub struct WinInfo {
    pub hwnd: Hwnd,
    pub pid: u32,
    pub process: String,
    pub class: String,
    pub title_len: i32,
    pub visible: bool,
    pub cloaked: bool,
    pub owned: bool,
    pub tool: bool,
}

impl WinInfo {
    /// Roughly what Alt+Tab shows: visible, not cloaked, unowned, not a tool window.
    pub fn is_app_window(&self) -> bool {
        self.visible && !self.cloaked && !self.owned && !self.tool
    }
}

pub fn window_pid(h: Hwnd) -> u32 {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd(h), Some(&mut pid));
    }
    pid
}

pub fn class_name(h: Hwnd) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd(h), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Base name of the process image, e.g. `notepad.exe`. Empty if access is denied.
pub fn process_name(pid: u32) -> String {
    unsafe {
        let Ok(hp) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(hp, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size).is_ok();
        let _ = CloseHandle(hp);
        if !ok {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        full.rsplit('\\').next().unwrap_or("").to_string()
    }
}

/// Process creation time as a FILETIME tick count, or 0 if the process cannot be opened.
/// Used with the pid to tell a live process from a later one that reused its pid.
pub fn process_start(pid: u32) -> u64 {
    unsafe {
        let Ok(hp) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return 0;
        };
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let ok = GetProcessTimes(hp, &mut c, &mut e, &mut k, &mut u).is_ok();
        let _ = CloseHandle(hp);
        if ok {
            ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64
        } else {
            0
        }
    }
}

/// The app's own process name. UWP windows are hosted by ApplicationFrameHost.exe; for those,
/// the name of the first child window owned by another process.
pub fn app_process(w: &WinInfo) -> String {
    if w.process.eq_ignore_ascii_case("applicationframehost.exe") {
        for c in child_windows(w.hwnd) {
            let pid = window_pid(c);
            if pid != w.pid {
                let n = process_name(pid);
                if !n.is_empty() {
                    return n;
                }
            }
        }
    }
    w.process.clone()
}

pub fn info(h: Hwnd) -> WinInfo {
    let w = hwnd(h);
    unsafe {
        let pid = window_pid(h);
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(w, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
        let owned = GetWindow(w, GW_OWNER).map(|o| !o.0.is_null()).unwrap_or(false);
        let ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
        WinInfo {
            hwnd: h,
            pid,
            process: process_name(pid),
            class: class_name(h),
            title_len: GetWindowTextLengthW(w),
            visible: IsWindowVisible(w).as_bool(),
            cloaked: cloaked != 0,
            owned,
            tool: ex & WS_EX_TOOLWINDOW.0 != 0,
        }
    }
}

/// Title text. Read for `windows --titles` and for MCP `windows`/`snapshot` output; never logged.
pub fn title(h: Hwnd) -> String {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetWindowTextW(hwnd(h), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn is_window(h: Hwnd) -> bool {
    unsafe { IsWindow(Some(hwnd(h))).as_bool() }
}

pub fn foreground() -> Hwnd {
    unsafe { GetForegroundWindow().0 as isize }
}

/// Polite close: the same message the title-bar X sends.
pub fn post_close(h: Hwnd) -> bool {
    unsafe { PostMessageW(Some(hwnd(h)), WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok() }
}

/// ShellExecuteEx with SW_SHOWNOACTIVATE so the new window does not take focus where the app honours it.
pub fn launch(file: &str, params: &str) -> Result<(), String> {
    let file_w = wide(file);
    let params_w = wide(params);
    unsafe {
        let mut sei: SHELLEXECUTEINFOW = std::mem::zeroed();
        sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC;
        sei.lpVerb = w!("open");
        sei.lpFile = PCWSTR(file_w.as_ptr());
        sei.lpParameters = if params.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(params_w.as_ptr())
        };
        sei.nShow = SW_SHOWNOACTIVATE.0;
        ShellExecuteExW(&mut sei).map_err(|e| format!("ShellExecuteExW({file}): {e}"))?;
        if !sei.hProcess.is_invalid() {
            let _ = CloseHandle(sei.hProcess);
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub struct Memory {
    pub working_set: usize,
    pub peak_working_set: usize,
    pub private_bytes: usize,
}

pub fn memory() -> Option<Memory> {
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb).ok()?;
        Some(Memory {
            working_set: c.WorkingSetSize,
            peak_working_set: c.PeakWorkingSetSize,
            private_bytes: c.PrivateUsage,
        })
    }
}

/// Makes the whole process per-monitor DPI aware (v2), so window rects, UIA rects and cursor positions are
/// physical pixels. Must run before any window or COM work. False if Windows refused (already set, or old OS).
pub fn set_process_per_monitor_v2() -> bool {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() }
}

/// The calling thread's DPI awareness: "unaware", "system", "per-monitor", "per-monitor-v2" or "other".
pub fn thread_dpi_awareness() -> &'static str {
    unsafe {
        let ctx = GetThreadDpiAwarenessContext();
        if AreDpiAwarenessContextsEqual(ctx, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool() {
            return "per-monitor-v2";
        }
        match GetAwarenessFromDpiAwarenessContext(ctx) {
            DPI_AWARENESS_UNAWARE => "unaware",
            DPI_AWARENESS_SYSTEM_AWARE => "system",
            DPI_AWARENESS_PER_MONITOR_AWARE => "per-monitor",
            _ => "other",
        }
    }
}

/// left, top, right, bottom.
pub type Rect4 = [i32; 4];

fn rect4(r: RECT) -> Rect4 {
    [r.left, r.top, r.right, r.bottom]
}

/// GetWindowRect, in the caller's coordinate space (virtualized when the caller is not DPI aware).
pub fn window_rect(h: Hwnd) -> Option<Rect4> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd(h), &mut r).ok().map(|_| rect4(r)) }
}

/// DWM extended frame bounds: always physical pixels, whatever the caller's DPI awareness.
pub fn frame_bounds(h: Hwnd) -> Option<Rect4> {
    let mut r = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            hwnd(h),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .ok()
        .map(|_| rect4(r))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Monitor {
    pub rect: Rect4,
    pub dpi: u32,
    pub primary: bool,
}

fn monitor(m: HMONITOR) -> Option<Monitor> {
    if m.is_invalid() {
        return None;
    }
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if !GetMonitorInfoW(m, &mut mi).as_bool() {
            return None;
        }
        let (mut x, mut y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        Some(Monitor {
            rect: rect4(mi.rcMonitor),
            dpi: x,
            primary: mi.dwFlags & MONITORINFOF_PRIMARY != 0,
        })
    }
}

/// The monitor a window is mostly on.
pub fn monitor_of_window(h: Hwnd) -> Option<Monitor> {
    monitor(unsafe { MonitorFromWindow(hwnd(h), MONITOR_DEFAULTTONEAREST) })
}

/// True when the rect overlaps some monitor.
pub fn rect_on_screen(r: Rect4) -> bool {
    let rc = RECT {
        left: r[0],
        top: r[1],
        right: r[2],
        bottom: r[3],
    };
    unsafe { !MonitorFromRect(&rc, MONITOR_DEFAULTTONULL).is_invalid() }
}

/// The primary monitor, as seen by the caller.
pub fn primary_monitor() -> Option<Monitor> {
    monitor(unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) })
}

/// The top-level window under a physical screen point (read only).
pub fn root_window_at_physical(x: i32, y: i32) -> Hwnd {
    unsafe {
        let w = WindowFromPhysicalPoint(POINT { x, y });
        GetAncestor(w, GA_ROOT).0 as isize
    }
}

/// Moves a window without activating, resizing or reordering it. Used only on a window this process launched.
pub fn move_window_no_activate(h: Hwnd, x: i32, y: i32) -> bool {
    unsafe { SetWindowPos(hwnd(h), None, x, y, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER).is_ok() }
}

/// The real pointer position (read only).
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok().map(|_| (p.x, p.y)) }
}

/// Local time as `YYYYMMDD-HHMMSS`.
pub fn local_timestamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}
