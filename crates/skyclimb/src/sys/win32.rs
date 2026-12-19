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
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, MONITORINFOF_PRIMARY, PostMessageW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    WM_CLOSE, WS_EX_TOOLWINDOW, WindowFromPhysicalPoint,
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
    /// Roughly what Alt+Tab shows: visible, not cloaked, unowned, not a tool window. Never one of
    /// skyclimb's own interface windows (`is_own_ui`).
    pub fn is_app_window(&self) -> bool {
        self.visible && !self.cloaked && !self.owned && !self.tool && !self.own_ui()
    }

    /// One of skyclimb's own interface windows: listed, read and acted on never.
    pub fn own_ui(&self) -> bool {
        is_own_ui(&self.class, &self.process)
    }
}

/// Window classes of skyclimb's own interface: the voice pop-up and everything it shows (bar,
/// approval card, menus, tray), the settings window (`skyclimb_ui::window::CLASS`), the overlay, and
/// the shared UI crate.
pub const OWN_UI_CLASS_PREFIXES: &[&str] = &["SkyclimbVoice", "SkyclimbOverlay", "SkyclimbUi", "SkyclimbSettings"];

/// Programs whose every window is skyclimb's own interface.
pub const OWN_UI_PROCESSES: &[&str] = &["skyclimb-voice.exe", "skyclimb-ui.exe"];

/// The fence (UI spec 13.2): a window of one of these classes, or of one of these programs, is
/// never listed, read, pointed at or acted on, whatever its styles say. The engine's test windows
/// (`SkyclimbTestDialog` in skyclimb.exe, `SkyclimbWinopsTest` in the e2e helper) are not in it.
pub fn is_own_ui(class: &str, process: &str) -> bool {
    let class = class.to_ascii_lowercase();
    let process = process.to_ascii_lowercase();
    OWN_UI_CLASS_PREFIXES.iter().any(|p| class.starts_with(&p.to_ascii_lowercase()))
        || OWN_UI_PROCESSES
            .iter()
            .any(|p| process == *p || process.ends_with(&format!("\\{p}")))
}

/// `is_own_ui` for a window handle.
pub fn is_own_ui_window(h: Hwnd) -> bool {
    h != 0 && is_own_ui(&class_name(h), &process_name(window_pid(h)))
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

/// Full path of the process image, lower case. Empty if access is denied.
pub fn process_path(pid: u32) -> String {
    unsafe {
        let Ok(hp) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(hp, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size).is_ok();
        let _ = CloseHandle(hp);
        if ok {
            String::from_utf16_lossy(&buf[..size as usize]).to_lowercase()
        } else {
            String::new()
        }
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

/// The window's stored text, read without sending it a message. Unlike `title`, this also works for
/// another program's popups that have no caption (menus, drop-downs).
pub fn stored_title(h: Hwnd) -> String {
    let mut buf = vec![0u16; 512];
    let n = unsafe { windows::Win32::UI::WindowsAndMessaging::InternalGetWindowText(hwnd(h), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn is_window(h: Hwnd) -> bool {
    unsafe { IsWindow(Some(hwnd(h))).as_bool() }
}

/// The owner window (GW_OWNER), or 0.
pub fn owner(h: Hwnd) -> Hwnd {
    unsafe { GetWindow(hwnd(h), GW_OWNER).map(|o| o.0 as isize).unwrap_or(0) }
}

/// False while a modal dialog has disabled the window.
pub fn is_enabled(h: Hwnd) -> bool {
    unsafe { IsWindowEnabled(hwnd(h)).as_bool() }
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

/// Working set and private bytes of another process (read only).
pub fn process_memory(pid: u32) -> Option<Memory> {
    unsafe {
        let hp = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let ok = GetProcessMemoryInfo(hp, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb).is_ok();
        let _ = CloseHandle(hp);
        ok.then_some(Memory {
            working_set: c.WorkingSetSize,
            peak_working_set: c.PeakWorkingSetSize,
            private_bytes: c.PrivateUsage,
        })
    }
}

/// (pid, image name) of every live process whose parent is `parent`. Read only.
pub fn child_processes(parent: u32) -> Vec<(u32, String)> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            if e.th32ParentProcessID == parent {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                out.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// True while the process with this pid and start time is running.
pub fn process_alive(pid: u32, started: u64) -> bool {
    use windows::Win32::System::Threading::{GetExitCodeProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let Ok(hp) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let running = GetExitCodeProcess(hp, &mut code).is_ok() && code == 259; // STILL_ACTIVE
        let _ = CloseHandle(hp);
        running && process_start(pid) == started
    }
}

/// Ends a process this program started (mcp-check uses it to crash its own UIA worker).
/// Refused unless the image is this same executable.
pub fn kill_own_child(pid: u32) -> Result<(), String> {
    use windows::Win32::System::Threading::{PROCESS_TERMINATE, TerminateProcess};
    let me = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if process_path(pid) != me {
        return Err(format!("pid {pid} is not this program"));
    }
    unsafe {
        let hp = OpenProcess(PROCESS_TERMINATE, false, pid).map_err(|e| e.to_string())?;
        let r = TerminateProcess(hp, 1).map_err(|e| e.to_string());
        let _ = CloseHandle(hp);
        r
    }
}

/// The top-level window that holds `h`.
pub fn root_of(h: Hwnd) -> Hwnd {
    unsafe { GetAncestor(hwnd(h), GA_ROOT).0 as isize }
}

pub fn is_minimized(h: Hwnd) -> bool {
    unsafe { IsIconic(hwnd(h)).as_bool() }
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

/// True for a layered window that lets clicks through (an overlay such as skyclimb's own).
pub fn is_click_through(h: Hwnd) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{WS_EX_LAYERED, WS_EX_TRANSPARENT};
    let ex = unsafe { GetWindowLongW(hwnd(h), GWL_EXSTYLE) } as u32;
    ex & WS_EX_TRANSPARENT.0 != 0 && ex & WS_EX_LAYERED.0 != 0
}

/// A point in a window's client area as physical screen coordinates.
pub fn client_to_screen(h: Hwnd, x: i32, y: i32) -> Option<(i32, i32)> {
    let mut p = POINT { x, y };
    unsafe {
        windows::Win32::Graphics::Gdi::ClientToScreen(hwnd(h), &mut p)
            .as_bool()
            .then_some((p.x, p.y))
    }
}

/// The screen point of a window's client-area origin (read only).
#[allow(dead_code)]
pub fn client_origin(h: Hwnd) -> Option<(i32, i32)> {
    let mut p = POINT { x: 0, y: 0 };
    unsafe {
        windows::Win32::Graphics::Gdi::ClientToScreen(hwnd(h), &mut p)
            .as_bool()
            .then_some((p.x, p.y))
    }
}

/// The window under a screen point (read only).
pub fn window_from_point(x: i32, y: i32) -> Hwnd {
    unsafe { windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(POINT { x, y }).0 as isize }
}

/// The real pointer position (read only).
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok().map(|_| (p.x, p.y)) }
}

/// Random bytes from the system's preferred generator (BCryptGenRandom). Panics only if Windows
/// cannot give them, which would make every nonce guessable.
pub fn random_bytes(buf: &mut [u8]) {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let r = unsafe { BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(r.is_ok(), "BCryptGenRandom failed: {r:?}");
}

pub fn random_u64() -> u64 {
    let mut b = [0u8; 8];
    random_bytes(&mut b);
    u64::from_le_bytes(b)
}

/// 32 random bytes as hex (pairing secrets).
pub fn random_hex32() -> String {
    let mut b = [0u8; 32];
    random_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A named variable, removed from this process's environment so nothing it starts inherits it.
pub fn take_env(name: &str) -> Option<String> {
    let v = std::env::var(name).ok();
    // SAFETY: called at server start, before the threads that could read the environment run.
    unsafe { std::env::remove_var(name) };
    v
}

/// A counter shared by every process in the logon session that opens the same `name` (a
/// pagefile-backed section of 8 bytes, mapped for the rest of the process's life).
pub fn shared_counter(name: &str) -> Result<&'static std::sync::atomic::AtomicU64, String> {
    use windows::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE};
    use windows::core::HSTRING;
    let name = HSTRING::from(name);
    // SAFETY: the view is 8 bytes at the start of a page (so 8-byte aligned), never unmapped, and
    // only used through an AtomicU64.
    unsafe {
        let h = CreateFileMappingW(windows::Win32::Foundation::INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, 8, &name)
            .map_err(|e| e.to_string())?;
        let v = MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, 8);
        if v.Value.is_null() {
            return Err("cannot map the shared counter".into());
        }
        Ok(&*(v.Value as *const std::sync::atomic::AtomicU64))
    }
}

/// Holds the named mutex `name` for the rest of the process's life, on a thread of its own:
/// `acquired(waited)` is called once this process owns it (at once when no other process does, otherwise
/// when that one exits). Returns whether it was owned right away, or Err when the mutex cannot be
/// made at all.
pub fn hold_named_mutex(name: &str, acquired: impl FnOnce(bool) + Send + 'static) -> Result<bool, String> {
    use windows::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateMutexW, INFINITE, WaitForSingleObject};
    use windows::core::HSTRING;
    let (tx, rx) = std::sync::mpsc::channel::<Result<bool, String>>();
    let name = HSTRING::from(name);
    std::thread::Builder::new()
        .name("skyclimb-acting".into())
        .spawn(move || {
            // SAFETY: the handle stays open for the life of the process (this thread never ends
            // once it owns the mutex), so ownership is never released early.
            let h = match unsafe { CreateMutexW(None, false, &name) } {
                Ok(h) => h,
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    return;
                }
            };
            // SAFETY: a valid mutex handle.
            let now = unsafe { WaitForSingleObject(h, 0) };
            let owned = now == WAIT_OBJECT_0 || now == WAIT_ABANDONED;
            let _ = tx.send(Ok(owned));
            if !owned {
                // SAFETY: as above; blocks until the owner exits or lets go.
                let r = unsafe { WaitForSingleObject(h, INFINITE) };
                if r != WAIT_OBJECT_0 && r != WAIT_ABANDONED {
                    return;
                }
            }
            acquired(!owned);
            loop {
                std::thread::park();
            }
        })
        .map_err(|e| e.to_string())?;
    rx.recv().map_err(|e| e.to_string())?
}

/// The system drag threshold (SM_CXDRAG, SM_CYDRAG) in pixels: a press and release closer than
/// this is a click, not a drag. At least 4 each.
pub fn drag_threshold() -> (i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG, SM_CYDRAG};
    // SAFETY: plain metric queries.
    let (x, y) = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
    (x.max(4), y.max(4))
}

/// True when this session is locked (WTS session flags). UWP apps get no window content then.
pub fn session_locked() -> bool {
    use windows::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
        WTSSessionInfoEx,
    };
    unsafe {
        let mut buf = windows::core::PWSTR::null();
        let mut len = 0u32;
        if WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf,
            &mut len,
        )
        .is_err()
            || buf.is_null()
        {
            return false;
        }
        let locked = if len as usize >= std::mem::size_of::<WTSINFOEXW>() {
            // SAFETY: the buffer holds a WTSINFOEXW (checked size); Level 1 is the only level.
            let info = &*(buf.0 as *const WTSINFOEXW);
            info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK
        } else {
            false
        };
        WTSFreeMemory(buf.0 as *mut core::ffi::c_void);
        locked
    }
}

/// The session-wide name that marks a global hotkey as held by a skyclimb process. The voice pop-up
/// uses the same name (modifier bits Alt 1, Ctrl 2, Shift 4, Win 8, and the virtual key).
fn hotkey_claim_name(mods: u32, vk: u32) -> Vec<u16> {
    wide(&format!("Local\\skyclimb-hotkey-{}-{vk:x}", mods & 0xF))
}

/// Marks the hotkey as held by this process until it exits (a named mutex, leaked on purpose).
pub fn claim_hotkey(mods: u32, vk: u32) {
    use windows::Win32::System::Threading::CreateMutexW;
    let name = hotkey_claim_name(mods, vk);
    // SAFETY: plain named mutex creation; the handle lives as long as the process.
    unsafe {
        let _ = CreateMutexW(None, false, PCWSTR(name.as_ptr()));
    }
}

/// True when another skyclimb process holds this hotkey (see `claim_hotkey`).
pub fn hotkey_claimed(mods: u32, vk: u32) -> bool {
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    let name = hotkey_claim_name(mods, vk);
    // SAFETY: opens and closes a named mutex handle; nothing waits on it.
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

/// Puts this process in a job that kills every process in it when the last handle closes, so the
/// children `skyclimb up` starts (and theirs) go down with it, Ctrl+C and a closed console included.
pub fn kill_children_on_exit() -> bool {
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: plain job object calls on our own process; the handle is leaked on purpose so the job
    // lives exactly as long as the process.
    unsafe {
        let Ok(job) = CreateJobObjectW(None, PCWSTR::null()) else {
            return false;
        };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .is_ok()
            && AssignProcessToJobObject(job, GetCurrentProcess()).is_ok()
    }
}

/// Local time as `YYYYMMDD-HHMMSS`.
/// Local time now: (hour, minute, second).
pub fn local_hms() -> (u16, u16, u16) {
    let t = unsafe { GetLocalTime() };
    (t.wHour, t.wMinute, t.wSecond)
}

pub fn local_timestamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn the_fence_covers_our_own_interface_and_not_test_windows() {
        // The pop-up and everything it shows, by class and by program.
        assert!(is_own_ui("SkyclimbVoicePopup", "skyclimb-voice.exe"));
        assert!(is_own_ui("SkyclimbVoiceSettings", "something.exe"));
        assert!(is_own_ui("SkyclimbSettings", "skyclimb-ui.exe"));
        assert!(
            is_own_ui("#32768", "skyclimb-voice.exe"),
            "a menu or any window of the pop-up's program"
        );
        assert!(is_own_ui("SkyclimbOverlayPointer", "skyclimb.exe"));
        assert!(is_own_ui("skyclimbvoicepopup", "SKYCLIMB-VOICE.EXE"));
        // Test windows the checks drive stay reachable.
        assert!(!is_own_ui("SkyclimbTestDialog", "skyclimb.exe"));
        assert!(!is_own_ui("SkyclimbWinopsTest", "skyclimb-e2e-helper.exe"));
        // Other programs, including ones with similar names.
        assert!(!is_own_ui("Notepad", "notepad.exe"));
        assert!(!is_own_ui("Chrome_WidgetWin_1", "skyclimb-voice-notes.exe"));
        let w = WinInfo {
            hwnd: 1,
            pid: 2,
            process: "skyclimb-voice.exe".into(),
            class: "SkyclimbVoicePopup".into(),
            title_len: 14,
            visible: true,
            cloaked: false,
            owned: false,
            // Not a tool window: the rule does not rest on the style.
            tool: false,
        };
        assert!(w.own_ui() && !w.is_app_window());
    }
    /// Prints the lock state; run with `--ignored --nocapture` on a live session.
    #[test]
    #[ignore]
    fn print_session_locked() {
        println!("session_locked = {}", super::session_locked());
    }
}
