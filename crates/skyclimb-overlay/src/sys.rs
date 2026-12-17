//! The only place in the crate that calls Win32. Everything outside this module is safe Rust.
//!
//! Nothing here sends input, reads other windows, or activates a window. The overlay windows are
//! layered, click-through, topmost tool windows that are shown with `SW_SHOWNA`.

use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, CloseHandle, FILETIME, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC, DeleteObject, ETO_OPAQUE,
    EnumDisplayMonitors, ExtTextOutW, FW_SEMIBOLD, GdiFlush, GetMonitorInfoW, GetTextExtentPoint32W, HBITMAP, HDC, HGDIOBJ, HMONITOR,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, OPAQUE, OUT_DEFAULT_PRECIS, SelectObject, SetBkColor, SetBkMode, SetTextColor,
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
    GetWindowThreadProcessId, HTTRANSPARENT, HWND_TOPMOST, MA_NOACTIVATE, MONITORINFOF_PRIMARY, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostMessageW, QS_ALLINPUT, RegisterClassExW, SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow,
    WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP, WM_DPICHANGED, WM_MOUSEACTIVATE, WM_NCHITTEST, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::Rect;
use crate::raster::TextMask;

const CLASS: PCWSTR = w!("SkyclimbOverlayPointer");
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
}

impl Surface {
    pub fn new() -> Result<Surface, String> {
        if !register_class() {
            return Err("RegisterClassExW failed".into());
        }
        unsafe {
            let module = GetModuleHandleW(PCWSTR::null()).map_err(|e| format!("GetModuleHandleW: {e}"))?;
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                CLASS,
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
            .map_err(|e| format!("CreateWindowExW: {e}"))?;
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
            })
        }
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    /// Keep this window out of screenshots and screen recordings (`WDA_EXCLUDEFROMCAPTURE`), or allow it.
    pub fn set_capture_excluded(&self, on: bool) -> bool {
        unsafe { SetWindowDisplayAffinity(self.hwnd, if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE }).is_ok() }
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
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            self.shown = true;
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
