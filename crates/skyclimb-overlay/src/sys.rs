//! The only place in the crate that calls Win32. Everything outside this module is safe Rust.
//!
//! Nothing here sends input, reads other windows, or activates a window. The overlay windows are
//! layered, click-through, topmost tool windows that are shown with `SW_SHOWNA`. The one exception to
//! click-through is the small close buttons (`Surface::new_button`): they take clicks but never
//! activate (`WS_EX_NOACTIVATE`, `MA_NOACTIVATE`), and they act only on real device input. The
//! pointer is followed for them by an observe-only low-level mouse hook on a thread of its own
//! ([`PointerWatch`]), which never blocks or changes any input.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, CloseHandle, FILETIME, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CLIP_DEFAULT_PRECIS, CombineRgn,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateRectRgn, CreateSolidBrush, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, ETO_OPAQUE, EnumDisplayMonitors, ExtTextOutW, FW_NORMAL, FW_SEMIBOLD, GdiFlush, GetMonitorInfoW, GetTextExtentPoint32W,
    HBITMAP, HDC, HFONT, HGDIOBJ, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, OPAQUE, OUT_DEFAULT_PRECIS, RGN_DIFF,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateWaitableTimerExW, GetCurrentProcess, GetProcessTimes, INFINITE,
    SetWaitableTimer, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetForegroundWindow, GetWindowDisplayAffinity,
    GetWindowThreadProcessId, HTTRANSPARENT, HWND_TOPMOST, LWA_ALPHA, MA_NOACTIVATE, MONITORINFOF_PRIMARY, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostMessageW, QS_ALLINPUT, RegisterClassExW, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage,
    ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP, WM_DPICHANGED, WM_MOUSEACTIVATE, WM_NCHITTEST, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::Rect;
use crate::raster::TextMask;

const CLASS: PCWSTR = w!("SkyclimbOverlayPointer");
/// Solid translucent panels (the spotlight scrim), painted by the class brush.
const SCRIM_CLASS: PCWSTR = w!("SkyclimbOverlayScrim");
/// Posted to the pointer window to wake the overlay thread when a command is queued.
const WM_WAKE: u32 = WM_APP + 1;

// ---------------------------------------------------------------- DPI and monitors

/// Make windows created on the calling thread per-monitor DPI aware (v2), so every coordinate is physical.
/// Thread scoped on purpose: a host process that links the library keeps its own awareness.
pub fn set_thread_per_monitor_v2() {
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Process-wide per-monitor v2 awareness, for the standalone binary. False if it was already set.
pub fn set_process_per_monitor_v2() -> bool {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() }
}

fn monitor_dpi(m: HMONITOR) -> u32 {
    let (mut x, mut y) = (96u32, 96u32);
    unsafe {
        if GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_err() {
            return 96;
        }
    }
    x
}

/// Effective DPI of the monitor nearest to a physical screen point.
pub fn dpi_at(x: i32, y: i32) -> u32 {
    unsafe { monitor_dpi(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST)) }
}

#[derive(Debug, Clone, Copy)]
pub struct MonitorInfo {
    pub rect: Rect,
    pub work: Rect,
    pub dpi: u32,
    pub primary: bool,
}

fn rect(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

unsafe extern "system" fn monitor_cb(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
    // SAFETY: lp is the address of a Vec owned by `monitors` for the duration of the enumeration.
    let v = unsafe { &mut *(lp.0 as *mut Vec<HMONITOR>) };
    v.push(m);
    BOOL(1)
}

/// Every attached display, in physical pixels (valid when the calling thread is per-monitor aware).
pub fn monitors() -> Vec<MonitorInfo> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(monitor_cb), LPARAM(&mut handles as *mut Vec<HMONITOR> as isize));
    }
    handles
        .into_iter()
        .filter_map(|m| {
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            unsafe { GetMonitorInfoW(m, &mut mi) }.as_bool().then(|| MonitorInfo {
                rect: rect(mi.rcMonitor),
                work: rect(mi.rcWork),
                dpi: monitor_dpi(m),
                primary: mi.dwFlags & MONITORINFOF_PRIMARY != 0,
            })
        })
        .collect()
}

// ---------------------------------------------------------------- read-only process and desktop state

/// Real mouse pointer position. Read only; the overlay never moves it.
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok().map(|_| (p.x, p.y)) }
}

pub fn foreground_window() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

/// Process that owns a window (0 if none). Only the id is read, never the window's contents.
pub fn window_pid(hwnd: isize) -> u32 {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
    }
    pid
}

/// (working set, private bytes) of this process.
pub fn process_memory() -> Option<(usize, usize)> {
    unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb).ok()?;
        Some((c.WorkingSetSize, c.PrivateUsage))
    }
}

/// Kernel plus user CPU time consumed by this process so far.
pub fn process_cpu() -> Duration {
    let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        if GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u).is_err() {
            return Duration::ZERO;
        }
    }
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    Duration::from_nanos((t(k) + t(u)) * 100)
}

// ---------------------------------------------------------------- appearance settings

/// `HIGHCONTRASTW`, declared here so the crate needs no accessibility bindings.
#[repr(C)]
struct HighContrast {
    cb_size: u32,
    flags: u32,
    scheme: *mut u16,
}

const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
const SPI_GETHIGHCONTRAST: u32 = 0x0042;
const HCF_HIGHCONTRASTON: u32 = 0x1;

/// Windows' "Show animations in Windows" setting. True when it cannot be read.
/// The Windows app theme is light (`AppsUseLightTheme` is 1). Dark when unset or unreadable.
pub fn light_theme() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut v: u32 = 0;
    let mut n: u32 = 4;
    // SAFETY: reads one DWORD into `v`, whose size is passed in `n`.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut core::ffi::c_void),
            Some(&mut n),
        )
    }
    .is_ok();
    ok && v == 1
}
pub fn client_area_animation() -> bool {
    let mut on = windows::core::BOOL(1);
    let ok = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_ACTION(SPI_GETCLIENTAREAANIMATION),
            0,
            Some(&mut on as *mut _ as *mut core::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || on.as_bool()
}

/// With high contrast on: (highlight, highlight text, window, window text) as `0xRRGGBB`.
pub fn high_contrast_colors() -> Option<(u32, u32, u32, u32)> {
    use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor};
    let mut hc = HighContrast {
        cb_size: std::mem::size_of::<HighContrast>() as u32,
        flags: 0,
        scheme: std::ptr::null_mut(),
    };
    let ok = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_ACTION(SPI_GETHIGHCONTRAST),
            hc.cb_size,
            Some(&mut hc as *mut _ as *mut core::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_err() || hc.flags & HCF_HIGHCONTRASTON == 0 {
        return None;
    }
    // GetSysColor answers 0x00BBGGRR.
    let rgb = |i| {
        let c = unsafe { GetSysColor(i) };
        ((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff)
    };
    Some((
        rgb(COLOR_HIGHLIGHT),
        rgb(COLOR_HIGHLIGHTTEXT),
        rgb(COLOR_WINDOW),
        rgb(COLOR_WINDOWTEXT),
    ))
}

// ---------------------------------------------------------------- frame pacing and the message loop

/// A high resolution waitable timer: armed once per frame while animating, cancelled when idle.
pub struct FrameTimer(HANDLE);

impl FrameTimer {
    pub fn new() -> Result<FrameTimer, String> {
        unsafe {
            CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
                .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))
                .map(FrameTimer)
                .map_err(|e| format!("CreateWaitableTimerExW: {e}"))
        }
    }

    pub fn arm(&self, after: Duration) {
        let due = -((after.as_nanos() / 100).max(1) as i64);
        unsafe {
            let _ = SetWaitableTimer(self.0, &due, 0, None, None, false);
        }
    }

    pub fn cancel(&self) {
        unsafe {
            let _ = CancelWaitableTimer(self.0);
        }
    }
}

impl Drop for FrameTimer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Block until the timer fires or a message arrives, then dispatch pending messages. With the timer
/// cancelled this sleeps in the kernel, so an idle overlay costs no CPU.
pub fn wait_and_pump(timer: &FrameTimer) {
    unsafe {
        MsgWaitForMultipleObjectsEx(Some(&[timer.0]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Wake the overlay thread from any thread.
pub fn wake(hwnd: isize) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0));
    }
}

// ---------------------------------------------------------------- layered windows

/// Counts windows brought on screen: a window shown after the close buttons lands above them, so they
/// are lifted again when this changes.
static SHOWN: AtomicU64 = AtomicU64::new(0);

pub fn shown_count() -> u64 {
    SHOWN.load(Ordering::Relaxed)
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Belt and braces with WS_EX_TRANSPARENT: never be the target of a click or a hover.
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // The overlay positions itself in physical pixels and redraws at the new scale on its own.
        WM_DPICHANGED | WM_WAKE => LRESULT(0),
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

fn register_class() -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| unsafe {
        let Ok(module) = GetModuleHandleW(PCWSTR::null()) else {
            return false;
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    })
}

// ---------------------------------------------------------------- close buttons

/// Starts with `SkyclimbOverlay` on purpose: the engine's own-window fence matches that prefix.
const BUTTON_CLASS: PCWSTR = w!("SkyclimbOverlayButton");

thread_local! {
    /// Presses and releases on this thread's close buttons, from real input only, until the overlay
    /// loop takes them.
    static BUTTON_EVENTS: RefCell<Vec<crate::dismiss::ButtonEvent>> = const { RefCell::new(Vec::new()) };
}

/// The close button presses since the last call (overlay thread only).
pub fn take_button_events() -> Vec<crate::dismiss::ButtonEvent> {
    BUTTON_EVENTS.with(|e| std::mem::take(&mut *e.borrow_mut()))
}

fn push_button_event(e: crate::dismiss::ButtonEvent) {
    BUTTON_EVENTS.with(|v| v.borrow_mut().push(e));
}

/// The mouse message being handled came from a device, not from SendInput or a posted message, and
/// does not carry skyclimb's injection signature. Must be called while handling the message.
fn real_input() -> bool {
    use windows::Win32::UI::Input::{GetCurrentInputMessageSource, IMO_HARDWARE, INPUT_MESSAGE_SOURCE};
    use windows::Win32::UI::WindowsAndMessaging::GetMessageExtraInfo;
    let mut src = INPUT_MESSAGE_SOURCE::default();
    // SAFETY: fills a plain struct about the message this thread is handling.
    let ok = unsafe { GetCurrentInputMessageSource(&mut src) }.is_ok();
    // SAFETY: reads this thread's last input message's extra info.
    let extra = unsafe { GetMessageExtraInfo() }.0 as usize;
    crate::dismiss::real_click(ok && src.originId == IMO_HARDWARE, extra)
}

unsafe extern "system" fn button_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use crate::dismiss::ButtonEvent;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
    use windows::Win32::UI::WindowsAndMessaging::{
        IDC_HAND, LoadCursorW, SetCursor, WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR,
    };
    let id = h.0 as isize;
    match msg {
        // Never activate: the app the user is in keeps focus and stays in front.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            unsafe {
                if let Ok(c) = LoadCursorW(None, IDC_HAND) {
                    SetCursor(Some(c));
                }
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            // Injected presses (the agent's own clicks included) are swallowed and do nothing.
            if real_input() {
                push_button_event(ButtonEvent::Press(id));
                unsafe {
                    SetCapture(h);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            if real_input() {
                // Client coordinates, signed.
                let (x, y) = ((lp.0 & 0xffff) as u16 as i16 as i32, ((lp.0 >> 16) & 0xffff) as u16 as i16 as i32);
                let mut rc = RECT::default();
                let inside = unsafe { windows::Win32::UI::WindowsAndMessaging::GetClientRect(h, &mut rc) }.is_ok()
                    && x >= rc.left
                    && x < rc.right
                    && y >= rc.top
                    && y < rc.bottom;
                push_button_event(ButtonEvent::Release { hwnd: id, inside });
            }
            unsafe {
                if GetCapture() == h {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            push_button_event(ButtonEvent::Cancel(id));
            LRESULT(0)
        }
        WM_DPICHANGED | WM_WAKE => LRESULT(0),
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

fn register_button_class() -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| unsafe {
        let Ok(module) = GetModuleHandleW(PCWSTR::null()) else {
            return false;
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(button_proc),
            hInstance: module.into(),
            lpszClassName: BUTTON_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    })
}

// ---------------------------------------------------------------- following the pointer

/// Zones the pointer watch reports crossings of, and the window it wakes.
static WATCH: Mutex<Option<(crate::dismiss::Zones, isize)>> = Mutex::new(None);

/// An observe-only `WH_MOUSE_LL` hook on a thread of its own, installed while something can be
/// dismissed. It never blocks or changes input (it always calls the next hook). Real pointer moves
/// update the last position; the overlay thread is woken only when the pointer crosses into or out
/// of a zone (near a group, over a button), so a still or far pointer costs the overlay nothing.
/// Injected moves (`LLMHF_INJECTED`, skyclimb's signature) are ignored.
pub struct PointerWatch {
    tid: u32,
    join: Option<std::thread::JoinHandle<()>>,
}

unsafe extern "system" fn ll_mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, MSLLHOOKSTRUCT};
    if code >= 0 && lp.0 != 0 {
        // SAFETY: for HC_ACTION, lParam points to an MSLLHOOKSTRUCT for the duration of the call.
        let info = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        if !crate::dismiss::hook_injected(info.flags, info.dwExtraInfo)
            // Never wait here: a busy lock skips one sample.
            && let Ok(mut g) = WATCH.try_lock()
            && let Some((zones, wake_hwnd)) = g.as_mut()
            && zones.moved((info.pt.x, info.pt.y))
        {
            wake(*wake_hwnd);
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

impl PointerWatch {
    /// Install the hook; `wake_hwnd` is posted to when the pointer crosses a zone edge.
    pub fn start(wake_hwnd: isize) -> Option<PointerWatch> {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL};
        if let Ok(mut g) = WATCH.lock() {
            *g = Some((crate::dismiss::Zones::default(), wake_hwnd));
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let join = std::thread::Builder::new()
            .name("skyclimb-overlay-pointer".into())
            .spawn(move || unsafe {
                let module = GetModuleHandleW(PCWSTR::null()).ok();
                let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse), module.map(|m| m.into()), 0);
                let ok = hook.is_ok();
                let _ = tx.send(ok.then(|| GetCurrentThreadId()));
                let Ok(hook) = hook else { return };
                let mut msg = MSG::default();
                // WM_QUIT (from `Drop`) ends the loop.
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(hook);
            })
            .ok()?;
        match rx.recv() {
            Ok(Some(tid)) => Some(PointerWatch { tid, join: Some(join) }),
            _ => {
                let _ = join.join();
                None
            }
        }
    }

    /// Replace the zones; the pointer's place in them is worked out from its last position.
    pub fn set_zones(&self, zones: Vec<crate::draw::IRect>) {
        if let Ok(mut g) = WATCH.lock()
            && let Some((z, _)) = g.as_mut()
        {
            z.set(zones);
        }
    }

    /// The pointer's last real position, if it has moved since the watch started.
    pub fn pos(&self) -> Option<(i32, i32)> {
        WATCH.lock().ok().and_then(|g| g.as_ref().and_then(|(z, _)| z.pos))
    }
}

impl Drop for PointerWatch {
    fn drop(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
        use windows::Win32::UI::WindowsAndMessaging::WM_QUIT;
        unsafe {
            let _ = PostThreadMessageW(self.tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        if let Ok(mut g) = WATCH.lock() {
            *g = None;
        }
    }
}

struct Dib {
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
}

/// One layered window plus the DIB its pixels are uploaded from.
pub struct Surface {
    hwnd: HWND,
    dc: HDC,
    dib: Option<Dib>,
    w: usize,
    h: usize,
    shown: bool,
    /// Stack just below this window (the pointer) instead of at the top of the topmost band.
    below: Option<HWND>,
}

/// A layered, click-through, no-activate, topmost tool window of the given class.
fn overlay_window(class: PCWSTR) -> Result<HWND, String> {
    styled_window(
        class,
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
    )
}

fn styled_window(class: PCWSTR, ex: windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE) -> Result<HWND, String> {
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null()).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        CreateWindowExW(
            ex,
            class,
            w!("skyclimb overlay"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(module.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))
    }
}

fn set_affinity(hwnd: HWND, on: bool) -> bool {
    unsafe { SetWindowDisplayAffinity(hwnd, if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }).is_ok() }
}

/// Put a window just below `below` (which keeps it topmost), or at the top of the topmost band.
fn restack(hwnd: HWND, below: Option<HWND>) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(below.unwrap_or(HWND_TOPMOST)),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

impl Surface {
    pub fn new() -> Result<Surface, String> {
        Self::create(None)
    }

    /// A surface that always stacks just below `hwnd` (annotations sit under the pointer).
    pub fn new_below(hwnd: isize) -> Result<Surface, String> {
        Self::create(Some(HWND(hwnd as *mut _)))
    }

    /// A close button: layered, topmost, never activated, and not click-through, so a click on it
    /// stays with it instead of reaching the app below. Its fully transparent pixels still let clicks
    /// through. Stacks just below `below` (the pointer). Its class starts with `SkyclimbOverlay`, so
    /// the engine's fence treats it as skyclimb's own.
    pub fn new_button(below: isize) -> Result<Surface, String> {
        if !register_button_class() {
            return Err("RegisterClassExW (button) failed".into());
        }
        let hwnd = styled_window(BUTTON_CLASS, WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW)?;
        Self::wrap(hwnd, Some(HWND(below as *mut _)))
    }

    fn create(below: Option<HWND>) -> Result<Surface, String> {
        if !register_class() {
            return Err("RegisterClassExW failed".into());
        }
        let hwnd = overlay_window(CLASS)?;
        Self::wrap(hwnd, below)
    }

    fn wrap(hwnd: HWND, below: Option<HWND>) -> Result<Surface, String> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                let _ = DestroyWindow(hwnd);
                return Err("CreateCompatibleDC failed".into());
            }
            Ok(Surface {
                hwnd,
                dc,
                dib: None,
                w: 0,
                h: 0,
                shown: false,
                below,
            })
        }
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    /// Keep this window out of screenshots and screen recordings (`WDA_EXCLUDEFROMCAPTURE`), or allow it.
    pub fn set_capture_excluded(&self, on: bool) -> bool {
        set_affinity(self.hwnd, on)
    }

    /// What the window manager reports, for verification.
    pub fn capture_excluded(&self) -> Option<bool> {
        let mut v = 0u32;
        unsafe {
            GetWindowDisplayAffinity(self.hwnd, &mut v)
                .ok()
                .map(|_| v == WDA_EXCLUDEFROMCAPTURE.0)
        }
    }

    fn free_dib(&mut self) {
        if let Some(d) = self.dib.take() {
            unsafe {
                SelectObject(self.dc, d.old);
                let _ = DeleteObject(d.bmp.into());
            }
        }
        self.w = 0;
        self.h = 0;
    }

    fn alloc(&mut self, w: usize, h: usize) -> bool {
        self.free_dib();
        unsafe {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(self.dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                return false;
            };
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                return false;
            }
            let old = SelectObject(self.dc, bmp.into());
            self.dib = Some(Dib {
                bmp,
                old,
                bits: bits as *mut u32,
            });
        }
        self.w = w;
        self.h = h;
        true
    }

    fn blend(alpha: u8) -> BLENDFUNCTION {
        BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        }
    }

    fn ensure_shown(&mut self) {
        if !self.shown {
            SHOWN.fetch_add(1, Ordering::Relaxed);
            // One call shows without activating and sets the z-order.
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(self.below.unwrap_or(HWND_TOPMOST)),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            self.shown = true;
        }
    }

    /// Re-apply this surface's place in the z-order (after a spotlight panel was stacked below the pointer).
    pub fn restack(&self) {
        if self.shown {
            restack(self.hwnd, self.below);
        }
    }

    /// Upload new pixels (premultiplied `0xAARRGGBB`, `w * h` of them) and place the window at (x, y).
    pub fn present(&mut self, px: &[u32], w: usize, h: usize, x: i32, y: i32, alpha: u8) -> bool {
        if w == 0 || h == 0 || px.len() != w * h {
            return false;
        }
        if (self.w != w || self.h != h || self.dib.is_none()) && !self.alloc(w, h) {
            return false;
        }
        let Some(d) = &self.dib else { return false };
        unsafe {
            // SAFETY: the DIB was created as w * h 32-bit pixels, top-down, and is owned by self.
            std::slice::from_raw_parts_mut(d.bits, w * h).copy_from_slice(px);
            let _ = GdiFlush();
            let size = SIZE {
                cx: w as i32,
                cy: h as i32,
            };
            let src = POINT { x: 0, y: 0 };
            let dst = POINT { x, y };
            let blend = Self::blend(alpha);
            let ok = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(self.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .is_ok();
            if ok {
                self.ensure_shown();
            }
            ok
        }
    }

    /// Like [`Surface::present`], with `fill` writing the `w * h` pixels straight into the window's bitmap
    /// (which holds the previous frame), so no separate pixel buffer is needed.
    pub fn present_with(&mut self, w: usize, h: usize, x: i32, y: i32, alpha: u8, fill: impl FnOnce(&mut [u32])) -> bool {
        if w == 0 || h == 0 {
            return false;
        }
        if (self.w != w || self.h != h || self.dib.is_none()) && !self.alloc(w, h) {
            return false;
        }
        let Some(d) = &self.dib else { return false };
        unsafe {
            // SAFETY: the DIB was created as w * h 32-bit pixels, top-down, and is owned by self.
            fill(std::slice::from_raw_parts_mut(d.bits, w * h));
            let _ = GdiFlush();
            let size = SIZE {
                cx: w as i32,
                cy: h as i32,
            };
            let src = POINT { x: 0, y: 0 };
            let dst = POINT { x, y };
            let blend = Self::blend(alpha);
            let ok = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(self.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .is_ok();
            if ok {
                self.ensure_shown();
            }
            ok
        }
    }

    /// Move the window and change its overall opacity, keeping the pixels already uploaded.
    pub fn reposition(&mut self, x: i32, y: i32, alpha: u8) -> bool {
        if self.dib.is_none() {
            return false;
        }
        let dst = POINT { x, y };
        let blend = Self::blend(alpha);
        let ok =
            unsafe { UpdateLayeredWindow(self.hwnd, None, Some(&dst), None, None, None, COLORREF(0), Some(&blend), ULW_ALPHA).is_ok() };
        if ok {
            self.ensure_shown();
        }
        ok
    }

    pub fn hide(&mut self) {
        if self.shown {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.shown = false;
        }
    }

    /// Hide and give the pixel memory back.
    pub fn release(&mut self) {
        self.hide();
        self.free_dib();
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.free_dib();
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

// ---------------------------------------------------------------- text

/// Render one line of text with GDI grayscale antialiasing and return its coverage mask.
/// White on black into a private DIB; the green channel is the coverage.
pub fn text_mask(text: &str, px: i32) -> Option<TextMask> {
    if let Some(m) = crate::dwtext::line_mask(text, px as f32, true) {
        return Some(m);
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return None;
    }
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let font = CreateFontW(
            -px,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let old_font = SelectObject(dc, font.into());
        let mut sz = SIZE::default();
        let measured = GetTextExtentPoint32W(dc, &wide, &mut sz).as_bool();
        let (w, h) = ((sz.cx + 2).max(1) as usize, sz.cy.max(1) as usize);
        let mut out = None;
        if measured {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            if let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                && !bits.is_null()
            {
                let old_bmp = SelectObject(dc, bmp.into());
                SetTextColor(dc, COLORREF(0x00ff_ffff));
                SetBkColor(dc, COLORREF(0));
                SetBkMode(dc, OPAQUE);
                let rc = RECT {
                    left: 0,
                    top: 0,
                    right: w as i32,
                    bottom: h as i32,
                };
                let _ = ExtTextOutW(dc, 1, 0, ETO_OPAQUE, Some(&rc), PCWSTR(wide.as_ptr()), wide.len() as u32, None);
                let _ = GdiFlush();
                // SAFETY: the DIB holds w * h 32-bit pixels and stays selected until after this read.
                let src = std::slice::from_raw_parts(bits as *const u32, w * h);
                let cov = src.iter().map(|p| ((p >> 8) & 0xff) as u8).collect();
                out = Some(TextMask { w, h, cov });
                SelectObject(dc, old_bmp);
                let _ = DeleteObject(bmp.into());
            }
        }
        SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);
        out
    }
}

// ---------------------------------------------------------------- solid panels (spotlight scrim)

fn register_scrim_class(rgb: u32) -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| unsafe {
        let Ok(module) = GetModuleHandleW(PCWSTR::null()) else {
            return false;
        };
        // COLORREF is 0x00BBGGRR.
        let bgr = ((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: SCRIM_CLASS,
            // Lives as long as the process, like the class.
            hbrBackground: CreateSolidBrush(COLORREF(bgr)),
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
    })
}

/// A solid translucent window: one colour, one opacity, holes cut with a window region. Covers a whole
/// monitor without a full-size bitmap in this process, which is what keeps a spotlight cheap.
pub struct Panel {
    hwnd: HWND,
    below: Option<HWND>,
    shown: bool,
    area: Rect,
    holes: Vec<Rect>,
    alpha: Option<u8>,
}

impl Panel {
    /// `rgb` is fixed for the process (the class brush); `below` is the pointer window.
    pub fn new(rgb: u32, below: isize) -> Result<Panel, String> {
        if !register_scrim_class(rgb) {
            return Err("RegisterClassExW (scrim) failed".into());
        }
        Ok(Panel {
            hwnd: overlay_window(SCRIM_CLASS)?,
            below: Some(HWND(below as *mut _)),
            shown: false,
            area: Rect::default(),
            holes: Vec::new(),
            alpha: None,
        })
    }

    pub fn set_capture_excluded(&self, on: bool) -> bool {
        set_affinity(self.hwnd, on)
    }

    /// Cover `area` minus `holes` (screen rects) at opacity `alpha`, showing the panel if needed.
    pub fn set(&mut self, area: Rect, holes: &[Rect], alpha: u8) -> bool {
        unsafe {
            if self.alpha != Some(alpha) {
                if SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA).is_err() {
                    return false;
                }
                self.alpha = Some(alpha);
            }
            if area != self.area || holes != self.holes.as_slice() || !self.shown {
                let (w, h) = (area.width(), area.height());
                let rgn = CreateRectRgn(0, 0, w, h);
                for r in holes {
                    let hole = CreateRectRgn(r.left - area.left, r.top - area.top, r.right - area.left, r.bottom - area.top);
                    CombineRgn(Some(rgn), Some(rgn), Some(hole), RGN_DIFF);
                    let _ = DeleteObject(hole.into());
                }
                // The system owns the region from here on.
                SetWindowRgn(self.hwnd, Some(rgn), self.shown);
                let flags = SWP_NOACTIVATE | if self.shown { Default::default() } else { SWP_SHOWWINDOW };
                if SetWindowPos(self.hwnd, self.below, area.left, area.top, w, h, flags).is_err() {
                    return false;
                }
                self.area = area;
                self.holes = holes.to_vec();
                self.shown = true;
            }
        }
        true
    }

    /// Change only the opacity (fades).
    pub fn set_alpha(&mut self, alpha: u8) -> bool {
        if self.alpha == Some(alpha) {
            return true;
        }
        let ok = unsafe { SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA).is_ok() };
        if ok {
            self.alpha = Some(alpha);
        }
        ok
    }

    pub fn area(&self) -> Rect {
        self.area
    }

    pub fn hide(&mut self) {
        if self.shown {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.shown = false;
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

// ---------------------------------------------------------------- wrapped text

/// A GDI font selected into a private memory DC, for measuring and rendering annotation text.
pub struct Font {
    dc: HDC,
    font: HFONT,
    old: HGDIOBJ,
    line_h: i32,
}

impl Font {
    /// Segoe UI at `px` pixels (cell height), semibold when `bold`.
    pub fn new(px: i32, bold: bool) -> Option<Font> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let weight = if bold { FW_SEMIBOLD.0 } else { FW_NORMAL.0 };
            let font = CreateFontW(
                -px.max(1),
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Segoe UI"),
            );
            let old = SelectObject(dc, font.into());
            let mut f = Font { dc, font, old, line_h: 0 };
            f.line_h = f.extent("Ag").1.max(1);
            Some(f)
        }
    }

    fn extent(&self, s: &str) -> (i32, i32) {
        let wide: Vec<u16> = s.encode_utf16().collect();
        let mut sz = SIZE::default();
        unsafe {
            if !GetTextExtentPoint32W(self.dc, &wide, &mut sz).as_bool() {
                return (0, 0);
            }
        }
        (sz.cx, sz.cy)
    }

    /// Advance width of one line of text, in pixels.
    pub fn measure(&self, s: &str) -> i32 {
        self.extent(s).0
    }

    /// Lines drawn white on black with grayscale antialiasing; the coverage is returned as a mask.
    pub fn render(&self, lines: &[String]) -> Option<TextMask> {
        let w = (lines.iter().map(|l| self.measure(l)).max()? + 2).max(1) as usize;
        let h = (self.line_h as usize * lines.len()).max(1);
        unsafe {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(self.dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                return None;
            }
            let old_bmp = SelectObject(self.dc, bmp.into());
            SetTextColor(self.dc, COLORREF(0x00ff_ffff));
            SetBkColor(self.dc, COLORREF(0));
            SetBkMode(self.dc, OPAQUE);
            let rc = RECT {
                left: 0,
                top: 0,
                right: w as i32,
                bottom: h as i32,
            };
            let _ = ExtTextOutW(self.dc, 0, 0, ETO_OPAQUE, Some(&rc), PCWSTR::null(), 0, None);
            for (i, line) in lines.iter().enumerate() {
                let wide: Vec<u16> = line.encode_utf16().collect();
                let _ = ExtTextOutW(
                    self.dc,
                    1,
                    i as i32 * self.line_h,
                    Default::default(),
                    None,
                    PCWSTR(wide.as_ptr()),
                    wide.len() as u32,
                    None,
                );
            }
            let _ = GdiFlush();
            // SAFETY: the DIB holds w * h 32-bit pixels and stays selected until after this read.
            let src = std::slice::from_raw_parts(bits as *const u32, w * h);
            let cov = src.iter().map(|p| ((p >> 8) & 0xff) as u8).collect();
            SelectObject(self.dc, old_bmp);
            let _ = DeleteObject(bmp.into());
            Some(TextMask { w, h, cov })
        }
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.font.into());
            let _ = DeleteDC(self.dc);
        }
    }
}
