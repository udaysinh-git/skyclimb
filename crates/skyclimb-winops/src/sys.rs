use super::*;
use ::windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{Com::*, LibraryLoader::GetModuleHandleW, Registry::*, StationsAndDesktops::*, Threading::*},
        UI::{HiDpi::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, PCWSTR, PWSTR, w},
};
use std::{mem::size_of, time::Duration};
mod catalog;
#[cfg(test)]
pub(super) use catalog::activate_packaged;
pub(super) use catalog::{apps, launch, launch_program, shortcut_target};
mod helpers;
pub(super) use helpers::desktop;
pub use helpers::testwindow;

fn err(e: ::windows::core::Error) -> String {
    match e.code().0 as u32 {
        0 => "Windows returned failure without extended error information".into(),
        0x80070005 => format!("{e} (possible UIPI or desktop access restriction)"),
        _ => e.to_string(),
    }
}
fn last() -> String {
    err(::windows::core::Error::from_thread())
}
fn h(id: Hwnd) -> HWND {
    HWND(id as _)
}
fn rect(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}
fn raw(r: Rect) -> RECT {
    RECT {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}
struct Dpi(DPI_AWARENESS_CONTEXT);
impl Drop for Dpi {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}
pub fn aware<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let old = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if old.0.is_null() {
        return Err(last());
    }
    let _reset = Dpi(old);
    f()
}
fn monitor(m: HMONITOR) -> Result<MonitorInfo, String> {
    unsafe {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        GetMonitorInfoW(m, &mut info).ok().map_err(err)?;
        let (mut dpi, mut y) = (0, 0);
        GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dpi, &mut y).map_err(err)?;
        Ok(MonitorInfo {
            index: 0,
            bounds: rect(info.rcMonitor),
            work: rect(info.rcWork),
            dpi,
            primary: info.dwFlags & 1 != 0,
        })
    }
}
unsafe extern "system" fn collect_monitor(m: HMONITOR, _: HDC, _: *mut RECT, p: LPARAM) -> ::windows::core::BOOL {
    // EnumDisplayMonitors invokes this synchronously on the calling thread.
    unsafe { (*(p.0 as *mut Vec<HMONITOR>)).push(m) };
    true.into()
}
pub fn monitors() -> Result<Vec<MonitorInfo>, String> {
    aware(|| {
        let mut handles: Vec<HMONITOR> = vec![];
        unsafe {
            EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut handles as *mut _ as _))
                .ok()
                .map_err(err)?;
        }
        let mut all = handles.into_iter().map(monitor).collect::<Result<Vec<_>, _>>()?;
        if all.is_empty() {
            return Err("no displays".into());
        }
        all.sort_by_key(|m| (!m.primary, m.bounds.left, m.bounds.top));
        for (i, m) in all.iter_mut().enumerate() {
            m.index = i
        }
        Ok(all)
    })
}
fn nearest(id: Hwnd) -> Result<MonitorInfo, String> {
    monitor(unsafe { MonitorFromWindow(h(id), MONITOR_DEFAULTTONEAREST) })
}
pub fn current(id: Hwnd) -> Result<MonitorInfo, String> {
    let m = nearest(id)?;
    monitors()?
        .into_iter()
        .find(|a| a.bounds == m.bounds)
        .ok_or("display changed".into())
}
pub fn exists(id: Hwnd) -> bool {
    id != 0 && unsafe { IsWindow(Some(h(id))).as_bool() }
}
pub fn visible(id: Hwnd) -> bool {
    unsafe { IsWindowVisible(h(id)).as_bool() }
}
pub fn pid(id: Hwnd) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(h(id), Some(&mut pid));
    }
    pid
}
fn process(pid: u32) -> String {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0; 2048];
        let mut n = buf.len() as u32;
        let result = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(handle);
        if result.is_err() {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
            .rsplit('\\')
            .next()
            .unwrap_or_default()
            .to_owned()
    }
}
pub fn show(id: Hwnd) -> Show {
    unsafe {
        if IsIconic(h(id)).as_bool() {
            Show::Minimized
        } else if IsZoomed(h(id)).as_bool() {
            Show::Maximized
        } else {
            Show::Normal
        }
    }
}
pub fn frame(id: Hwnd) -> Result<Rect, String> {
    let mut r = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            h(id),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut r as *mut RECT).cast(),
            size_of::<RECT>() as _,
        )
        .map_err(err)?;
    }
    Ok(rect(r))
}
fn outer(id: Hwnd) -> Result<Rect, String> {
    let mut r = RECT::default();
    unsafe {
        GetWindowRect(h(id), &mut r).map_err(err)?;
    }
    Ok(rect(r))
}
pub fn foreground() -> Hwnd {
    unsafe { GetForegroundWindow().0 as _ }
}
unsafe extern "system" fn collect_window(w: HWND, p: LPARAM) -> ::windows::core::BOOL {
    unsafe { (*(p.0 as *mut Vec<Hwnd>)).push(w.0 as _) };
    true.into()
}
pub fn handles() -> Result<Vec<Hwnd>, String> {
    let mut v: Vec<Hwnd> = vec![];
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId()).map_err(err)?;
        SetLastError(ERROR_SUCCESS);
        // An empty desktop can return FALSE without a last error.
        if let Err(e) = EnumDesktopWindows(Some(desktop), Some(collect_window), LPARAM(&mut v as *mut _ as _))
            && e.code().0 != 0
        {
            return Err(format!("EnumDesktopWindows: {}", err(e)));
        }
    }
    Ok(v)
}
pub fn class(id: Hwnd) -> String {
    let mut buf = [0; 256];
    let n = unsafe { GetClassNameW(h(id), &mut buf) };
    String::from_utf16_lossy(&buf[..n as usize])
}
pub fn windows() -> Result<Vec<WindowInfo>, String> {
    aware(|| unsafe {
        let all = monitors()?;
        let fg = foreground();
        let mut out = vec![];
        for id in handles()? {
            let w = h(id);
            let ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
            if !IsWindowVisible(w).as_bool()
                || w == GetShellWindow()
                || ex & WS_EX_TOOLWINDOW.0 != 0
                || (ex & WS_EX_APPWINDOW.0 == 0 && GetWindow(w, GW_OWNER).is_ok())
                || matches!(
                    class(id).as_str(),
                    "WorkerW" | "Progman" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "SkyclimbOverlayPointer"
                )
            {
                continue;
            }
            let mut cloak = 0u32;
            if DwmGetWindowAttribute(w, DWMWA_CLOAKED, (&mut cloak as *mut u32).cast(), 4).is_err() || cloak != 0 {
                continue;
            }
            let mut buf = [0; 4096];
            let n = GetWindowTextW(w, &mut buf);
            let title = String::from_utf16_lossy(&buf[..n as usize]);
            let pid = pid(id);
            let Ok(m) = nearest(id) else { continue };
            let Some(index) = all.iter().position(|a| a.bounds == m.bounds) else {
                continue;
            };
            let Ok(frame) = frame(id) else { continue };
            out.push(WindowInfo {
                hwnd: id,
                pid,
                process: process(pid),
                title,
                monitor: index,
                state: show(id),
                frame,
                is_foreground: fg == id,
                score: 0,
            });
        }
        Ok(out)
    })
}
fn placement(id: Hwnd) -> Result<WINDOWPLACEMENT, String> {
    let mut p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as _,
        ..Default::default()
    };
    unsafe {
        GetWindowPlacement(h(id), &mut p).map_err(err)?;
    }
    Ok(p)
}
pub fn save(id: Hwnd, resize: bool) -> Result<Saved, String> {
    if !exists(id) {
        return Err("invalid window".into());
    }
    unsafe {
        if resize && GetWindowLongW(h(id), GWL_STYLE) as u32 & WS_THICKFRAME.0 == 0 {
            return Err("fixed-size window".into());
        }
        SetLastError(ERROR_SUCCESS);
        if SendMessageTimeoutW(h(id), WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, 100, None).0 == 0 {
            return Err(format!("unresponsive or blocked by UIPI: {}", last()));
        }
    }
    let p = placement(id)?;
    Ok(Saved {
        hwnd: id,
        pid: pid(id),
        flags: p.flags.0,
        show: p.showCmd,
        min: [p.ptMinPosition.x, p.ptMinPosition.y],
        max: [p.ptMaxPosition.x, p.ptMaxPosition.y],
        normal: rect(p.rcNormalPosition),
    })
}
pub fn restore(s: &Saved) -> Outcome {
    if pid(s.hwnd) != s.pid {
        return Err("window owner changed".into());
    }
    let point = |[x, y]: [i32; 2]| POINT { x, y };
    let mut p = placement(s.hwnd)?;
    p.flags = WINDOWPLACEMENT_FLAGS(s.flags);
    p.showCmd = s.show;
    p.ptMinPosition = point(s.min);
    p.ptMaxPosition = point(s.max);
    p.rcNormalPosition = raw(s.normal);
    // WM_DPICHANGED can replace the normal rect with its suggested size
    // during the first move. Reapply in the destination DPI context.
    for _ in 0..2 {
        // R5-5: a STOP ends the operation before each native change, retries included.
        crate::go()?;
        unsafe {
            SetWindowPlacement(h(s.hwnd), &p).map_err(err)?;
        }
        let actual = placement(s.hwnd)?;
        if actual.showCmd == p.showCmd && rect(actual.rcNormalPosition).near(s.normal) {
            return Ok(true);
        }
    }
    Err("placement rejected or constrained".into())
}
fn wait(ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    while !f() {
        if t.elapsed() >= Duration::from_millis(ms) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1))
    }
    true
}
pub fn state(id: Hwnd, state: State) -> Outcome {
    let now = show(id);
    let (cmd, want) = match state {
        State::ToggleMaximize if now == Show::Maximized => (SW_RESTORE, Show::Normal),
        State::ToggleMaximize | State::Maximize => (SW_MAXIMIZE, Show::Maximized),
        State::Minimize => (SW_MINIMIZE, Show::Minimized),
        State::Restore => (SW_RESTORE, Show::Normal),
    };
    if now == want {
        return Ok(false);
    }
    if want == Show::Maximized && unsafe { GetWindowLongW(h(id), GWL_STYLE) } as u32 & WS_MAXIMIZEBOX.0 == 0 {
        return Err("maximize disabled".into());
    }
    crate::go()?;
    unsafe {
        ShowWindowAsync(h(id), cmd).ok().map_err(err)?;
    }
    if !wait(250, || {
        exists(id) && (show(id) == want || (now == Show::Minimized && state == State::Restore && show(id) == Show::Maximized))
    }) {
        return Err("state change refused or timed out (possible UIPI)".into());
    }
    // Synchronize with the target after the asynchronous show request.
    save(id, false)?;
    Ok(true)
}
pub fn normal(id: Hwnd) -> Outcome {
    let changed = state(id, State::Restore)?;
    if show(id) == Show::Maximized {
        state(id, State::Restore)?;
    }
    Ok(changed)
}
pub fn place(id: Hwnd, dest: Rect, raise: bool) -> Outcome {
    let changed = normal(id)?;
    let mut visible = frame(id)?;
    if !raise && visible.near(dest) {
        return Ok(changed);
    }
    for _ in 0..3 {
        let r = dest.outer(outer(id)?, visible);
        let flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | if raise { SET_WINDOW_POS_FLAGS(0) } else { SWP_NOZORDER };
        crate::go()?;
        unsafe {
            SetWindowPos(h(id), Some(HWND_TOP), r.left, r.top, r.width(), r.height(), flags).map_err(err)?;
        }
        // A DPI transition may change both the border and the app's requested size.
        // Retry immediately once DWM has published the new frame. Waiting
        // for an exact match here wastes a timeout on every DPI change.
        wait(25, || frame(id).is_ok_and(|f| f != visible || f.near(dest)));
        visible = frame(id)?;
        if visible.near(dest) {
            return Ok(true);
        }
    }
    Err(format!("frame constrained or denied (possible UIPI): {visible:?}, wanted {dest:?}"))
}
pub const REFUSED: &str = "activation refused (foreground lock, desktop or UIPI)";

/// Asks for the foreground and waits up to `ms` for GetForegroundWindow to be `id`. A refused
/// SetForegroundWindow returns at once.
fn ask_foreground(id: Hwnd, ms: u64) -> bool {
    let granted = unsafe { SetForegroundWindow(h(id)) }.as_bool();
    (granted || foreground() == id) && wait(ms, || foreground() == id)
}

/// Brings `id` to the foreground and says how (see `crate::Via`). In order, stopping at the first
/// that Windows grants and GetForegroundWindow confirms:
/// 1. plain SetForegroundWindow (granted when this process may set the foreground);
/// 2. `nudge`, which sends one benign input event through the caller's guarded injector (so this
///    process provided the last input, which the foreground rules accept), then the same call;
/// 3. AttachThreadInput to the foreground window's thread around BringWindowToTop and
///    SetForegroundWindow, detached again at once.
///
/// A nudge that is refused (the user is using the mouse or keyboard, the secure desktop, a stop)
/// ends it with that reason: nothing else is tried. No Alt taps, no change to the system's
/// foreground lock timeout, no minimise and restore.
pub fn activate(id: Hwnd, mut nudge: Option<&mut dyn FnMut() -> Result<(), String>>) -> Result<crate::Via, String> {
    if show(id) == Show::Minimized {
        state(id, State::Restore)?;
        if foreground() == id {
            return Ok(crate::Via::Plain);
        }
    } else if foreground() == id {
        return Ok(crate::Via::Already);
    }
    crate::go()?;
    if ask_foreground(id, 60) {
        return Ok(crate::Via::Plain);
    }
    if let Some(n) = nudge.as_mut() {
        crate::go()?;
        n()?;
        crate::go()?;
        if ask_foreground(id, 150) {
            return Ok(crate::Via::Input);
        }
    }
    crate::go()?;
    if attached(id) {
        return Ok(crate::Via::Attach);
    }
    Err(REFUSED.into())
}

/// Step 3 of `activate`.
fn attached(id: Hwnd) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        let ours = GetCurrentThreadId();
        let theirs = if fg.0.is_null() { 0 } else { GetWindowThreadProcessId(fg, None) };
        let attach = theirs != 0 && theirs != ours && AttachThreadInput(ours, theirs, true).as_bool();
        let _ = BringWindowToTop(h(id));
        let _ = SetForegroundWindow(h(id));
        if attach {
            let _ = AttachThreadInput(ours, theirs, false);
        }
    }
    wait(150, || foreground() == id)
}

pub fn focus(id: Hwnd) -> Outcome {
    activate(id, None).map(|v| v != crate::Via::Already)
}
pub fn close(id: Hwnd) -> Outcome {
    let owner = pid(id);
    crate::go()?;
    unsafe {
        PostMessageW(Some(h(id)), WM_CLOSE, WPARAM(0), LPARAM(0)).map_err(err)?;
    }
    Ok(wait(250, || !exists(id) || pid(id) != owner))
}
