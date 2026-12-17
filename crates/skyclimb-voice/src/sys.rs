//! Every `unsafe` call in the crate lives here: the pop-up window (plain Win32 + GDI), global
//! hotkeys through RegisterHotKey, the Esc double-press poll and the job object that takes the
//! Claude Code child down with this process. No keyboard hooks are installed. Also the console
//! key reader and the memory and CPU-time queries used by `bench`.

use std::cell::RefCell;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HANDLE, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW,
    Ellipse, EndPaint, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, FillRect, FrameRect, GetStockObject, GetTextExtentPoint32W, HDC, HFONT,
    HGDIOBJ, InvalidateRect, NULL_PEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_TOPMOST, IDC_ARROW,
    KillTimer, LoadCursorW, MA_NOACTIVATE, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SPI_GETWORKAREA, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetTimer, SetWindowPos, ShowWindow, SystemParametersInfoW, TranslateMessage,
    WM_APP, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_HOTKEY, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_PAINT, WM_RBUTTONUP, WM_TIMER,
    WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::app::Ev;

const WM_REFRESH: u32 = WM_APP + 1;
const HOTKEY_TOGGLE: i32 = 1;
const HOTKEY_CANCEL: i32 = 2;
const TIMER_ESC: usize = 1;
const ESC_WINDOW: Duration = Duration::from_millis(600);

// Plain palette: dark panel, light text, one accent for the listening dot.
const BG: u32 = rgb(0x1f, 0x1f, 0x1f);
const BORDER: u32 = rgb(0x3a, 0x3a, 0x3a);
const TEXT: u32 = rgb(0xf2, 0xf2, 0xf2);
const MUTED: u32 = rgb(0x9a, 0x9a, 0x9a);
const LIVE: u32 = rgb(0xe5, 0x48, 0x4d);
const IDLE: u32 = rgb(0x6b, 0x6b, 0x6b);
const BUSY: u32 = rgb(0xd0, 0xa0, 0x40);

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | ((g as u32) << 8) | ((b as u32) << 16)
}

/// What the pop-up shows. Written by the core thread, read by the UI thread.
#[derive(Default, Clone, Debug)]
pub struct UiState {
    pub visible: bool,
    pub listening: bool,
    pub busy: bool,
    pub partial: String,
    pub status: String,
    pub hint: String,
}

/// Send-able handle the core thread uses to update the pop-up.
#[derive(Clone)]
pub struct PopupHandle {
    hwnd: isize,
    state: Arc<Mutex<UiState>>,
}

impl PopupHandle {
    pub fn update(&self, f: impl FnOnce(&mut UiState)) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut s);
        }
        // SAFETY: posting to a window handle is safe even if the window is gone; the call fails.
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut core::ffi::c_void)), WM_REFRESH, WPARAM(0), LPARAM(0));
        }
    }

    pub fn close(&self) {
        // SAFETY: as above.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as *mut core::ffi::c_void)),
                windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Hotkey {
    pub mods: u32,
    pub vk: u32,
}

pub struct PopupOpts {
    pub toggle: Hotkey,
    pub toggle_label: String,
    pub cancel: Option<Hotkey>,
}

/// Result of hotkey registration, reported to the user.
pub struct HotkeyReport {
    pub toggle_ok: bool,
    pub cancel_ok: bool,
}

struct Fonts {
    title: HFONT,
    body: HFONT,
    small: HFONT,
}

struct WinState {
    tx: Sender<Ev>,
    state: Arc<Mutex<UiState>>,
    shown: bool,
    esc_down: bool,
    esc_last: Option<Instant>,
    timer_on: bool,
    fonts: Option<Fonts>,
    scale: f32,
}

thread_local! {
    static WIN: RefCell<Option<WinState>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// DrawTextW that skips empty strings (an empty slice is not a valid buffer for it).
unsafe fn draw(dc: HDC, text: &str, r: &mut RECT, fmt: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT) {
    if text.is_empty() {
        return;
    }
    let mut t = wide(text);
    // SAFETY: t is a live buffer of the given length; r is a valid RECT.
    unsafe {
        DrawTextW(dc, &mut t, r, fmt);
    }
}

/// Reads a user-level environment variable (HKCU\\Environment) as the shell would see it in a
/// new session. Used for keys set after this process started; the value is never logged.
pub fn user_env(name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
    let sub: Vec<u16> = "Environment".encode_utf16().chain(Some(0)).collect();
    let val: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut len: u32 = 0;
    // SAFETY: first call asks for the size only; second call writes at most `len` bytes into a
    // buffer of that size.
    unsafe {
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
        if RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            flags,
            None,
            None,
            Some(&mut len),
        )
        .is_err()
            || len < 2
        {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        if RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            flags,
            None,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut len),
        )
        .is_err()
        {
            return None;
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]);
        if s.trim().is_empty() { None } else { Some(s) }
    }
}

/// Makes every child process die with this one (Claude Code and its MCP server included).
pub fn kill_children_on_exit() {
    // SAFETY: plain job object calls on our own process; the handle is leaked on purpose so the
    // job lives exactly as long as the process.
    unsafe {
        let Ok(job) = CreateJobObjectW(None, PCWSTR::null()) else { return };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok.is_ok() {
            let _ = AssignProcessToJobObject(job, GetCurrentProcess());
        }
        let _: HANDLE = job;
    }
}

/// Creates the pop-up and runs the message loop on this thread until the window is destroyed.
/// `ready` is called once with a handle and the hotkey report, before the loop starts.
pub fn run_popup(opts: PopupOpts, tx: Sender<Ev>, ready: impl FnOnce(PopupHandle, HotkeyReport)) -> Result<(), String> {
    let state = Arc::new(Mutex::new(UiState {
        hint: opts.toggle_label.clone(),
        ..Default::default()
    }));
    // SAFETY: standard window creation on the calling thread; all pointers outlive the calls.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = w!("SkyclimbVoicePopup");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        WIN.with(|w| {
            *w.borrow_mut() = Some(WinState {
                tx: tx.clone(),
                state: Arc::clone(&state),
                shown: false,
                esc_down: false,
                esc_last: None,
                timer_on: false,
                fonts: None,
                scale: 1.0,
            })
        });
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class,
            w!("skyclimb voice"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("cannot create the pop-up window: {e}"))?;
        let pref: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUNDSMALL;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const core::ffi::c_void,
            4,
        );
        set_scale(hwnd);

        let toggle_ok = RegisterHotKey(Some(hwnd), HOTKEY_TOGGLE, HOT_KEY_MODIFIERS(opts.toggle.mods), opts.toggle.vk).is_ok();
        let cancel_ok = match opts.cancel {
            Some(h) => RegisterHotKey(Some(hwnd), HOTKEY_CANCEL, HOT_KEY_MODIFIERS(h.mods), h.vk).is_ok(),
            None => true,
        };
        ready(
            PopupHandle {
                hwnd: hwnd.0 as isize,
                state: Arc::clone(&state),
            },
            HotkeyReport { toggle_ok, cancel_ok },
        );

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_TOGGLE);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CANCEL);
    }
    Ok(())
}

unsafe fn set_scale(hwnd: HWND) {
    // SAFETY: hwnd is our live window.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    WIN.with(|w| {
        if let Some(s) = w.borrow_mut().as_mut() {
            if let Some(f) = s.fonts.take() {
                // SAFETY: fonts were created by us and are not selected into any DC now.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(f.title.0));
                    let _ = DeleteObject(HGDIOBJ(f.body.0));
                    let _ = DeleteObject(HGDIOBJ(f.small.0));
                }
            }
            s.scale = scale;
            // SAFETY: CreateFontW with a static face name.
            unsafe {
                let mk = |px: f32, weight: i32| {
                    CreateFontW(
                        -((px * scale).round() as i32),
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
                };
                s.fonts = Some(Fonts {
                    title: mk(13.0, FW_SEMIBOLD.0 as i32),
                    body: mk(16.0, FW_NORMAL.0 as i32),
                    small: mk(12.5, FW_NORMAL.0 as i32),
                });
            }
        }
    });
}

fn scale() -> f32 {
    WIN.with(|w| w.borrow().as_ref().map_or(1.0, |s| s.scale))
}

unsafe fn place(hwnd: HWND) {
    let k = scale();
    let (w, h) = ((560.0 * k) as i32, (92.0 * k) as i32);
    let mut work = RECT::default();
    // SAFETY: SPI_GETWORKAREA writes a RECT for the primary monitor.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut RECT as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let x = work.left + ((work.right - work.left) - w) / 2;
        let y = work.bottom - h - (28.0 * k) as i32;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
    }
}

fn send(ev: Ev) {
    WIN.with(|w| {
        if let Some(s) = w.borrow().as_ref() {
            let _ = s.tx.send(ev);
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_HOTKEY => {
            match wp.0 as i32 {
                HOTKEY_TOGGLE => send(Ev::Toggle),
                HOTKEY_CANCEL => send(Ev::Cancel),
                _ => {}
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            send(Ev::Toggle);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            // SAFETY: our own window.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_REFRESH => {
            // SAFETY: our own window on its own thread.
            unsafe { refresh(hwnd) };
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_ESC => {
            poll_esc();
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // SAFETY: our own window.
            unsafe {
                set_scale(hwnd);
                place(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            // SAFETY: our own window inside WM_PAINT.
            unsafe { paint(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            send(Ev::Quit);
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Esc pressed twice within 600 ms while listening cancels the agent task. Polled with
/// GetAsyncKeyState on a 25 ms timer, so the key still reaches the focused app as usual.
fn poll_esc() {
    // SAFETY: reads global key state, no side effects.
    let down = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } as u16 & 0x8000 != 0;
    let fire = WIN.with(|w| {
        let mut b = w.borrow_mut();
        let Some(s) = b.as_mut() else { return false };
        let pressed = down && !s.esc_down;
        s.esc_down = down;
        if !pressed {
            return false;
        }
        let now = Instant::now();
        let double = s.esc_last.is_some_and(|t| now.duration_since(t) <= ESC_WINDOW);
        s.esc_last = if double { None } else { Some(now) };
        double
    });
    if fire {
        send(Ev::Cancel);
    }
}

unsafe fn refresh(hwnd: HWND) {
    let (st, shown, timer_on) = WIN.with(|w| {
        let b = w.borrow();
        let s = b.as_ref().expect("window state");
        (s.state.lock().unwrap_or_else(|e| e.into_inner()).clone(), s.shown, s.timer_on)
    });
    // SAFETY: our own window on its own thread.
    unsafe {
        if st.visible && !shown {
            place(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else if !st.visible && shown {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        if st.listening && !timer_on {
            SetTimer(Some(hwnd), TIMER_ESC, 25, None);
        } else if !st.listening && timer_on {
            let _ = KillTimer(Some(hwnd), TIMER_ESC);
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    WIN.with(|w| {
        if let Some(s) = w.borrow_mut().as_mut() {
            s.shown = st.visible;
            s.timer_on = st.listening;
            if !st.listening {
                s.esc_last = None;
            }
        }
    });
}

/// Keeps the end of `text` that fits in `max_w` pixels, prefixed with an ellipsis if cut.
unsafe fn tail_fit(dc: HDC, text: &str, max_w: i32) -> String {
    let width = |s: &str| {
        let w = wide(s);
        let mut sz = SIZE::default();
        // SAFETY: dc is a live DC with the body font selected.
        unsafe {
            let _ = GetTextExtentPoint32W(dc, &w, &mut sz);
        }
        sz.cx
    };
    if width(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0;
    while lo < chars.len() {
        let s: String = std::iter::once('\u{2026}').chain(chars[lo..].iter().copied()).collect();
        if width(&s) <= max_w {
            return s;
        }
        lo += 1;
    }
    String::new()
}

unsafe fn paint(hwnd: HWND) {
    let st = WIN
        .with(|w| {
            w.borrow()
                .as_ref()
                .map(|s| s.state.lock().unwrap_or_else(|e| e.into_inner()).clone())
        })
        .unwrap_or_default();
    let k = scale();
    let px = |v: f32| (v * k).round() as i32;
    let (title, body, small) = WIN.with(|w| {
        let b = w.borrow();
        let f = b.as_ref().and_then(|s| s.fonts.as_ref()).expect("fonts");
        (f.title, f.body, f.small)
    });
    // SAFETY: standard double-buffered GDI paint of our own window; every object created here is
    // deleted before returning and the original bitmap is restored before the DC is deleted.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
        let old_bmp = SelectObject(mem, HGDIOBJ(bmp.0));

        let bg = CreateSolidBrush(COLORREF(BG));
        FillRect(mem, &rc, bg);
        let border = CreateSolidBrush(COLORREF(BORDER));
        FrameRect(mem, &rc, border);
        SetBkMode(mem, TRANSPARENT);

        // Row 1: state dot, state word, hotkey hint on the right.
        let dot_color = if st.listening {
            LIVE
        } else if st.busy {
            BUSY
        } else {
            IDLE
        };
        let dot = CreateSolidBrush(COLORREF(dot_color));
        let old_brush = SelectObject(mem, HGDIOBJ(dot.0));
        let old_pen = SelectObject(mem, GetStockObject(NULL_PEN));
        let (dx, dy, d) = (px(16.0), px(15.0), px(10.0));
        let _ = Ellipse(mem, dx, dy, dx + d, dy + d);
        SelectObject(mem, old_pen);
        SelectObject(mem, old_brush);

        let old_font = SelectObject(mem, HGDIOBJ(title.0));
        SetTextColor(mem, COLORREF(TEXT));
        let label = if st.listening {
            "Listening"
        } else if st.busy {
            "Working"
        } else {
            "Not listening"
        };
        let mut r = RECT {
            left: px(34.0),
            top: px(8.0),
            right: rc.right - px(16.0),
            bottom: px(32.0),
        };
        draw(mem, label, &mut r, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        SelectObject(mem, HGDIOBJ(small.0));
        SetTextColor(mem, COLORREF(MUTED));
        draw(mem, &st.hint, &mut r, DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);

        // Row 2: live transcript, newest words kept when it is too long.
        SelectObject(mem, HGDIOBJ(body.0));
        let mut r = RECT {
            left: px(16.0),
            top: px(34.0),
            right: rc.right - px(16.0),
            bottom: px(60.0),
        };
        let (line, color) = if !st.partial.is_empty() {
            (st.partial.clone(), TEXT)
        } else if st.listening {
            ("Speak; each pause sends what you said".to_string(), MUTED)
        } else {
            (String::new(), MUTED)
        };
        let line = tail_fit(mem, &line, r.right - r.left);
        SetTextColor(mem, COLORREF(color));
        draw(mem, &line, &mut r, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);

        // Row 3: one line of agent status.
        SelectObject(mem, HGDIOBJ(small.0));
        SetTextColor(mem, COLORREF(MUTED));
        let mut r = RECT {
            left: px(16.0),
            top: px(62.0),
            right: rc.right - px(16.0),
            bottom: px(84.0),
        };
        draw(
            mem,
            &st.status,
            &mut r,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );

        SelectObject(mem, old_font);
        let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteObject(HGDIOBJ(bg.0));
        let _ = DeleteObject(HGDIOBJ(border.0));
        let _ = DeleteObject(HGDIOBJ(dot.0));
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}

/// Process memory in bytes: private commit now and at its peak, working set now and at its peak.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemInfo {
    pub private: usize,
    pub peak_private: usize,
    pub working_set: usize,
    pub peak_working_set: usize,
}

pub fn mem_info() -> Option<MemInfo> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the EX struct starts with the plain counters and `cb` gives its full size, which is
    // how the API is meant to be called for the extended counters.
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            c.cb,
        )
        .ok()?
    };
    Some(MemInfo {
        private: c.PrivateUsage,
        peak_private: c.PeakPagefileUsage,
        working_set: c.WorkingSetSize,
        peak_working_set: c.PeakWorkingSetSize,
    })
}

/// User plus kernel CPU time of this process.
pub fn cpu_time() -> Option<Duration> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetProcessTimes;
    let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: four owned FILETIME out-parameters; the pseudo handle needs no closing.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u).ok()? };
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) * 100;
    Some(Duration::from_nanos(t(k) + t(u)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    Esc,
    Char(char),
}

/// Console input without line buffering or echo, for single key presses. Restores the
/// previous mode when dropped.
pub struct RawConsole {
    handle: HANDLE,
    old: windows::Win32::System::Console::CONSOLE_MODE,
}

impl RawConsole {
    /// Fails when stdin is not a console (redirected or piped).
    pub fn new() -> Result<Self, String> {
        use windows::Win32::System::Console::{
            CONSOLE_MODE, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, FlushConsoleInputBuffer, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE,
            SetConsoleMode,
        };
        // SAFETY: plain console calls on this process's own stdin handle.
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE).map_err(|e| e.to_string())?;
            let mut old = CONSOLE_MODE::default();
            GetConsoleMode(handle, &mut old).map_err(|_| "stdin is not a console; run bench in a terminal window".to_string())?;
            SetConsoleMode(handle, CONSOLE_MODE(old.0 & !(ENABLE_LINE_INPUT.0 | ENABLE_ECHO_INPUT.0))).map_err(|e| e.to_string())?;
            let _ = FlushConsoleInputBuffer(handle);
            Ok(Self { handle, old })
        }
    }

    /// Next key press, waiting at most `timeout`.
    pub fn key(&self, timeout: Duration) -> Option<Key> {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Console::{GetNumberOfConsoleInputEvents, INPUT_RECORD, KEY_EVENT, ReadConsoleInputW};
        use windows::Win32::System::Threading::WaitForSingleObject;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            // SAFETY: waits on and reads from our own console input handle into a local buffer.
            unsafe {
                if WaitForSingleObject(self.handle, left.as_millis() as u32) != WAIT_OBJECT_0 {
                    return None;
                }
                let mut n = 0u32;
                if GetNumberOfConsoleInputEvents(self.handle, &mut n).is_err() || n == 0 {
                    if left.is_zero() {
                        return None;
                    }
                    continue;
                }
                let mut buf = [INPUT_RECORD::default(); 16];
                let mut read = 0u32;
                if ReadConsoleInputW(self.handle, &mut buf, &mut read).is_err() {
                    return None;
                }
                for r in &buf[..read as usize] {
                    if r.EventType as u32 != KEY_EVENT {
                        continue;
                    }
                    let k = r.Event.KeyEvent;
                    if !k.bKeyDown.as_bool() {
                        continue;
                    }
                    match (k.wVirtualKeyCode, k.uChar.UnicodeChar) {
                        (0x0D, _) => return Some(Key::Enter),
                        (0x1B, _) => return Some(Key::Esc),
                        (_, c) if c != 0 => {
                            if let Some(ch) = char::from_u32(c as u32) {
                                return Some(Key::Char(ch.to_ascii_lowercase()));
                            }
                        }
                        _ => {}
                    }
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
        }
    }
}

impl Drop for RawConsole {
    fn drop(&mut self) {
        use windows::Win32::System::Console::SetConsoleMode;
        // SAFETY: restores the mode read in `new` on the same handle.
        unsafe {
            let _ = SetConsoleMode(self.handle, self.old);
        }
    }
}
