//! The settings window: an ordinary top-level window (taskbar button, Alt+Tab, resizable),
//! per-monitor DPI aware, with a DWM title bar that follows the theme.
//!
//! - Painted by hand into a DIB (see [`crate::canvas`]); only the invalid part is drawn.
//! - Every mouse and key message is checked with [`real_input`] before it reaches the model.
//! - No child windows and no UI Automation providers: the window offers nothing an automation
//!   client could invoke, toggle or set.
//! - Excluded from screen capture (`WDA_EXCLUDEFROMCAPTURE`), so a snapshot never shows the
//!   confirm code.
//! - No timers. It repaints when the user acts, the theme changes, or the host pushes a value.
//!
//! One window per thread. [`open`] creates it on the calling thread, which must run a message
//! loop (the pop-up's UI thread already does). [`run`] opens it and runs the loop until it
//! closes.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO,
    MonitorFromPoint, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// From Win32_UI_Controls, which is not otherwise needed.
const WM_MOUSELEAVE: u32 = 0x02A3;

use crate::canvas::{Fonts, Rect, Surface};
use crate::host::Host;
use crate::hotkey;
use crate::settings::{Field, Settings};
use crate::theme::Palette;
use crate::ui::{Input, Kind, Out, Section, Ui};

/// The window class, for the engine's "never touch skyclimb's own windows" rule.
pub const CLASS: &str = "SkyclimbSettings";
const WM_INBOX: u32 = WM_APP + 0x51;
/// Logical size at 100%.
const SIZE: (i32, i32) = (860, 600);
const MIN: (i32, i32) = (640, 440);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    /// Shown and brought to the front (the user asked for it).
    Activate,
    /// Shown without taking the keyboard.
    NoActivate,
    /// Created but not shown (tests).
    Hidden,
}

/// Called after every change with the new settings and the fields that changed.
pub type OnChange = Box<dyn FnMut(&Settings, &[Field])>;

/// How to open the window.
pub struct OpenOpts {
    pub settings: Settings,
    /// Saved here after every change (atomic write). None: never saved by the window.
    pub path: Option<PathBuf>,
    /// Called after every change, after the save, with the fields that changed.
    pub on_change: OnChange,
    pub host: Box<dyn Host>,
    pub section: Section,
    /// Top left in screen pixels; None centres it on the monitor with the pointer.
    pub at: Option<(i32, i32)>,
    pub show: Show,
    /// End the thread's message loop when the window closes (for [`run`]).
    pub quit_on_close: bool,
    /// Keep the window out of screen captures (on by default, spec 13.2).
    pub exclude_from_capture: bool,
}

impl OpenOpts {
    pub fn new(settings: Settings, host: Box<dyn Host>) -> OpenOpts {
        OpenOpts {
            settings,
            path: None,
            on_change: Box::new(|_, _| {}),
            host,
            section: Section::Microphone,
            at: None,
            show: Show::Activate,
            quit_on_close: false,
            exclude_from_capture: true,
        }
    }
}

#[derive(Default)]
struct Inbox {
    level: Option<f32>,
    host_changed: bool,
    settings: Option<Settings>,
    spoken: Vec<String>,
    /// Text the user dictated (`type ...`) while this window was in front.
    typed: Vec<String>,
    go_to: Option<Section>,
    front: bool,
}

/// A `Send` handle for other threads (the pop-up's core thread). Every call posts a message;
/// none waits for the window.
#[derive(Clone)]
pub struct SettingsHandle {
    hwnd: isize,
    inbox: Arc<Mutex<Inbox>>,
}

impl SettingsHandle {
    fn post(&self, f: impl FnOnce(&mut Inbox)) {
        f(&mut self.inbox.lock().unwrap_or_else(|e| e.into_inner()));
        // SAFETY: posting to a window handle that may be gone just fails.
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_INBOX, WPARAM(0), LPARAM(0));
        }
    }
    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut core::ffi::c_void)
    }
    /// Microphone level 0 to 1 for the meter. Push at most 15 times a second, only while
    /// [`Host::meter`] has a device.
    pub fn set_level(&self, level: f32) {
        self.post(|i| i.level = Some(level));
    }
    /// The host's lists (microphones, voices, busy state) changed: read them again.
    pub fn host_changed(&self) {
        self.post(|i| i.host_changed = true);
    }
    /// Settings changed elsewhere (a voice command, the tray); the window shows the new values.
    pub fn settings_changed(&self, s: Settings) {
        self.post(|i| i.settings = Some(s));
    }
    /// A phrase the user said while a confirm row is open ("confirm 4 7 2"). Only the pop-up's
    /// own recogniser may call this, never anything the agent controls.
    pub fn spoken(&self, phrase: impl Into<String>) {
        let p = phrase.into();
        self.post(|i| i.spoken.push(p));
    }
    /// The user's spoken `type ...` while this window is in front: goes into the focused text
    /// field (the wake phrase or a new word), nowhere else. The one case of skyclimb typing into
    /// its own window, limited to plain text.
    pub fn type_text(&self, text: impl Into<String>) {
        let t = text.into();
        self.post(|i| i.typed.push(t));
    }
    pub fn go_to(&self, s: Section) {
        self.post(|i| i.go_to = Some(s));
    }
    pub fn bring_to_front(&self) {
        self.post(|i| i.front = true);
    }
    pub fn close(&self) {
        // SAFETY: as in `post`.
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    /// The window is the foreground window (dictation goes to it only then).
    pub fn is_foreground(&self) -> bool {
        // SAFETY: a query with no arguments.
        unsafe { GetForegroundWindow() }.0 as isize == self.hwnd
    }
    pub fn is_open(&self) -> bool {
        // SAFETY: a query on a handle value.
        unsafe { IsWindow(Some(self.hwnd())).as_bool() }
    }
    /// The window handle, for the engine's exclusion list.
    pub fn raw_hwnd(&self) -> isize {
        self.hwnd
    }
}

struct Win {
    ui: Ui,
    fonts: Fonts,
    host: Box<dyn Host>,
    on_change: OnChange,
    path: Option<PathBuf>,
    inbox: Arc<Mutex<Inbox>>,
    handle: SettingsHandle,
    quit_on_close: bool,
    tracking: bool,
    meter: Option<Rect>,
}

thread_local! {
    static WIN: RefCell<Option<Win>> = const { RefCell::new(None) };
}

/// Runs `f` with the window state taken out, so a re-entrant message (a host callback that
/// sends a message) finds no state instead of a borrowed one.
fn with_win<R>(f: impl FnOnce(&mut Win) -> R) -> Option<R> {
    let mut w = WIN.with(|c| c.borrow_mut().take())?;
    let r = f(&mut w);
    WIN.with(|c| {
        let mut b = c.borrow_mut();
        if b.is_none() {
            *b = Some(w);
        }
    });
    Some(r)
}

/// The input message being handled came from a real device (keyboard, mouse, pen, touch), not
/// from SendInput, a posted or sent message, or skyclimb's own injected input (signature
/// 0x5C1B in the extra info). The same test as the pop-up's. Must be called while handling the
/// message.
pub fn real_input() -> bool {
    use windows::Win32::UI::Input::{GetCurrentInputMessageSource, IMO_HARDWARE, INPUT_MESSAGE_SOURCE};
    let mut src = INPUT_MESSAGE_SOURCE::default();
    // SAFETY: fills a plain struct about the message this thread is handling.
    let ok = unsafe { GetCurrentInputMessageSource(&mut src) }.is_ok();
    // SAFETY: reads this thread's last message's extra info.
    let extra = unsafe { GetMessageExtraInfo() }.0 as usize as u32;
    ok && src.originId == IMO_HARDWARE && (extra >> 16) != 0x5C1B
}

/// A key message the window may take as typing: it came through the input queue (a keyboard,
/// or a program that remaps keys, an IME or Windows voice typing, all of which inject), never a
/// message sent or posted straight to the window, and never skyclimb's own injected input.
/// Characters need a key press accepted this way behind each of them (the Ui's credits).
pub fn key_input_ok() -> bool {
    use windows::Win32::UI::Input::{GetCurrentInputMessageSource, IMO_UNAVAILABLE, INPUT_MESSAGE_SOURCE};
    let mut src = INPUT_MESSAGE_SOURCE::default();
    // SAFETY: fills a plain struct about the message this thread is handling.
    let ok = unsafe { GetCurrentInputMessageSource(&mut src) }.is_ok();
    // SAFETY: reads this thread's last message's extra info.
    let extra = unsafe { GetMessageExtraInfo() }.0 as usize as u32;
    ok && src.originId != IMO_UNAVAILABLE && (extra >> 16) != 0x5C1B
}

/// Opens the window on this thread, or brings the open one to the front. The thread must pump
/// messages.
pub fn open(opts: OpenOpts) -> Result<SettingsHandle, String> {
    if let Some(h) = WIN.with(|c| c.borrow().as_ref().map(|w| w.handle.clone())) {
        h.bring_to_front();
        return Ok(h);
    }
    // SAFETY: standard window creation on this thread; pointers outlive the calls.
    unsafe {
        let old_ctx = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = w!("SkyclimbSettings");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("skyclimb settings"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            SIZE.0,
            SIZE.1,
            None,
            None,
            Some(hinst.into()),
            None,
        );
        if !old_ctx.is_invalid() {
            SetThreadDpiAwarenessContext(old_ctx);
        }
        let hwnd = hwnd.map_err(|e| format!("cannot create the settings window: {e}"))?;
        let palette = Palette::system();
        apply_frame(hwnd, &palette);
        if opts.exclude_from_capture {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }

        // Size and place for the monitor's DPI.
        let target = match opts.at {
            Some((x, y)) => POINT { x, y },
            None => {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                p
            }
        };
        let mon = MonitorFromPoint(target, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let work = mi.rcWork;
        let mdpi = monitor_dpi(mon);
        let k = mdpi as f32 / 96.0;
        let (cw, ch) = ((SIZE.0 as f32 * k) as i32, (SIZE.1 as f32 * k) as i32);
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: cw,
            bottom: ch,
        };
        let _ = windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi(&mut rc, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0), mdpi);
        let (ww, wh) = (
            (rc.right - rc.left).min(work.right - work.left),
            (rc.bottom - rc.top).min(work.bottom - work.top),
        );
        let (x, y) = match opts.at {
            Some((x, y)) => (x, y),
            None => (
                work.left + (work.right - work.left - ww) / 2,
                work.top + (work.bottom - work.top - wh) / 2,
            ),
        };
        let _ = SetWindowPos(hwnd, None, x, y, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);

        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
        let fonts = Fonts::new(scale).ok_or("cannot create fonts")?;
        let mut crc = RECT::default();
        let _ = GetClientRect(hwnd, &mut crc);
        let mut ui = Ui::new(
            opts.settings,
            palette,
            scale,
            (crc.right, crc.bottom),
            Box::new(crate::sys::random_u32),
        );
        ui.settings_path = opts.path.clone();
        let mut host = opts.host;
        ui.refresh(&mut *host);
        // The window starts on Microphone, which meters the chosen device.
        host.meter(Some(&ui.settings.mic));
        if opts.section != Section::Microphone {
            let _ = ui.go_to(opts.section, &mut *host);
        }
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let handle = SettingsHandle {
            hwnd: hwnd.0 as isize,
            inbox: Arc::clone(&inbox),
        };
        WIN.with(|c| {
            *c.borrow_mut() = Some(Win {
                ui,
                fonts,
                host,
                on_change: opts.on_change,
                path: opts.path,
                inbox,
                handle: handle.clone(),
                quit_on_close: opts.quit_on_close,
                tracking: false,
                meter: None,
            })
        });
        match opts.show {
            Show::Activate => {
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(hwnd);
            }
            Show::NoActivate => {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            Show::Hidden => {}
        }
        Ok(handle)
    }
}

/// Opens the window and runs this thread's message loop until it closes.
pub fn run(mut opts: OpenOpts) -> Result<(), String> {
    opts.quit_on_close = true;
    open(opts)?;
    // SAFETY: a plain message loop on this thread.
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

/// Runs this thread's message loop until the window behind `h` is closed (the loop also serves
/// any other window on the thread meanwhile).
pub fn pump_until_closed(h: &SettingsHandle) {
    // SAFETY: a plain message loop on this thread.
    unsafe {
        let mut msg = MSG::default();
        while h.is_open() && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn monitor_dpi(mon: windows::Win32::Graphics::Gdi::HMONITOR) -> u32 {
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    let (mut x, mut y) = (96u32, 96u32);
    // SAFETY: two local out-parameters.
    let _ = unsafe { GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut x, &mut y) };
    x.max(96 / 2)
}

/// Is there a monitor whose area contains (x, y)?
pub fn monitor_at(x: i32, y: i32) -> bool {
    // SAFETY: a query with a point.
    !unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) }.is_invalid()
}

/// Dark title bar, caption and border colours from the palette.
unsafe fn apply_frame(hwnd: HWND, p: &Palette) {
    use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
    let set = |attr, v: u32| {
        // SAFETY: a 4-byte attribute value that outlives the call.
        unsafe {
            let _ = DwmSetWindowAttribute(hwnd, attr, &v as *const u32 as *const core::ffi::c_void, 4);
        }
    };
    let bgr = |c: u32| ((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff);
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, p.dark as u32);
    if !p.high_contrast {
        set(DWMWA_CAPTION_COLOR, bgr(p.surface2));
        set(DWMWA_TEXT_COLOR, bgr(p.text));
        set(DWMWA_BORDER_COLOR, bgr(p.line));
    }
}

fn mods() -> u32 {
    // SAFETY: keyboard state queries for this thread.
    let down = |vk: u16| unsafe { GetKeyState(vk as i32) } < 0;
    let mut m = 0;
    if down(VK_CONTROL.0) {
        m |= hotkey::MOD_CONTROL;
    }
    if down(VK_MENU.0) {
        m |= hotkey::MOD_ALT;
    }
    if down(VK_SHIFT.0) {
        m |= hotkey::MOD_SHIFT;
    }
    if down(VK_LWIN.0) || down(VK_RWIN.0) {
        m |= hotkey::MOD_WIN;
    }
    m
}

fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32)
}

/// Saves and notifies after a change, then repaints.
fn finish(hwnd: HWND, w: &mut Win, out: Out) {
    if !out.changed.is_empty() {
        if let Some(p) = &w.path
            && let Err(e) = w.ui.settings.save(p)
        {
            eprintln!("skyclimb-ui: could not save {}: {e}", p.display());
        }
        (w.on_change)(&w.ui.settings, &out.changed);
    }
    if out.repaint {
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn feed(hwnd: HWND, ev: Input) {
    feed_as(hwnd, ev, real_input());
}

fn feed_as(hwnd: HWND, ev: Input, real: bool) {
    with_win(|w| {
        let out = w.ui.input(ev, real, &w.fonts, &mut *w.host);
        finish(hwnd, w, out);
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let has = WIN.with(|c| c.borrow().is_some());
    if !has {
        // SAFETY: default handling (creation, or a re-entrant message while busy).
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // SAFETY: our own window inside WM_PAINT.
            unsafe { paint(hwnd) };
            LRESULT(0)
        }
        WM_SIZE => {
            let (cw, ch) = xy(lp);
            with_win(|w| w.ui.size = (cw, ch));
            // SAFETY: our own window.
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            // SAFETY: lParam points at a MINMAXINFO for this message.
            unsafe {
                let dpi = GetDpiForWindow(hwnd).max(96);
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize.x = MIN.0 * dpi as i32 / 96;
                mmi.ptMinTrackSize.y = MIN.1 * dpi as i32 / 96;
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wp.0 & 0xffff) as u32;
            let scale = dpi as f32 / 96.0;
            with_win(|w| {
                if let Some(f) = Fonts::new(scale) {
                    w.fonts = f;
                    w.ui.scale = scale;
                }
            });
            // SAFETY: lParam points at the suggested RECT for this message.
            unsafe {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
            let p = Palette::system();
            let changed = with_win(|w| {
                let c = w.ui.palette != p;
                w.ui.palette = p;
                c
            })
            .unwrap_or(false);
            if changed {
                // SAFETY: our own window.
                unsafe {
                    apply_frame(hwnd, &p);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            // SAFETY: default handling as well.
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = xy(lp);
            // SAFETY: mouse capture for our own window while the button is down.
            unsafe {
                SetCapture(hwnd);
            }
            feed(hwnd, Input::Down { x, y });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = xy(lp);
            feed(hwnd, Input::Up { x, y });
            // SAFETY: releases our capture.
            unsafe {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let start = with_win(|w| !std::mem::replace(&mut w.tracking, true)).unwrap_or(false);
            if start {
                let mut t = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: a local struct describing our own window.
                unsafe {
                    let _ = TrackMouseEvent(&mut t);
                }
            }
            let (x, y) = xy(lp);
            feed(hwnd, Input::Move { x, y });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_win(|w| w.tracking = false);
            feed(hwnd, Input::Leave);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xffff) as i16 as i32;
            feed(hwnd, Input::Wheel { delta });
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u32;
            let m = mods();
            let capturing = with_win(|w| w.ui.capture.is_some() || w.ui.open.is_some()).unwrap_or(false);
            // Alt chords go to the window menu and Alt+F4 unless a hotkey is being captured or a
            // list is open (Alt+Down opens a list).
            let ours = msg == WM_KEYDOWN || capturing || (vk == 0x28 && m & hotkey::MOD_ALT != 0);
            if !ours || (vk == 0x73 && m & hotkey::MOD_ALT != 0 && !capturing) {
                // SAFETY: default handling.
                return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            }
            // Keys from the input queue count even when injected by another program (remappers,
            // IMEs, Windows voice typing): the hardware-only test turned away real typing.
            feed_as(hwnd, Input::Key { vk, mods: m }, key_input_ok());
            LRESULT(0)
        }
        WM_SYSCHAR => {
            let capturing = with_win(|w| w.ui.capture.is_some()).unwrap_or(false);
            if capturing {
                LRESULT(0)
            } else {
                // SAFETY: default handling.
                unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
            }
        }
        WM_CHAR => {
            if let Some(c) = char::from_u32(wp.0 as u32) {
                // TranslateMessage posts characters, so their own source says little: each one
                // spends a credit earned by an accepted key press (see `Ui::char`).
                // SAFETY: reads this thread's last message's extra info.
                let ours = (unsafe { GetMessageExtraInfo() }.0 as usize as u32 >> 16) == 0x5C1B;
                feed_as(hwnd, Input::Char(c), !ours);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            with_win(|w| {
                w.ui.capture = None;
                w.ui.open = None;
            });
            // SAFETY: our own window.
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let link = with_win(|w| {
                matches!(w.ui.hover, Some(crate::ui::Hit::Ctl(id, _))
                    if w.ui.layout(&w.fonts).widget(id).is_some_and(|x| matches!(x.kind, Kind::Link { .. })))
            })
            .unwrap_or(false);
            if link && (lp.0 & 0xffff) as u32 == HTCLIENT {
                // SAFETY: a shared system cursor.
                unsafe {
                    if let Ok(c) = LoadCursorW(None, IDC_HAND) {
                        SetCursor(Some(c));
                    }
                }
                return LRESULT(1);
            }
            // SAFETY: default handling.
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_INBOX => {
            inbox(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: our own window.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let w = WIN.with(|c| c.borrow_mut().take());
            if let Some(mut w) = w {
                w.host.meter(None);
                let quit = w.quit_on_close;
                drop(w);
                if quit {
                    // SAFETY: ends this thread's message loop.
                    unsafe { PostQuitMessage(0) };
                }
            }
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn inbox(hwnd: HWND) {
    with_win(|w| {
        let mut i = std::mem::take(&mut *w.inbox.lock().unwrap_or_else(|e| e.into_inner()));
        let mut out = Out::default();
        if let Some(l) = i.level.take()
            && w.ui.section == Section::Microphone
            && w.ui.level != Some(l)
        {
            w.ui.level = Some(l);
            // Only the meter is repainted.
            if let Some(r) = w.meter {
                let rc = RECT {
                    left: r.x,
                    top: r.y,
                    right: r.r(),
                    bottom: r.b(),
                };
                // SAFETY: our own window.
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), Some(&rc), false);
                }
            }
        }
        if i.host_changed {
            w.ui.refresh(&mut *w.host);
            out.repaint = true;
        }
        if let Some(s) = i.settings.take() {
            w.ui.replace_settings(s);
            out.repaint = true;
        }
        if let Some(s) = i.go_to.take() {
            let o = w.ui.go_to(s, &mut *w.host);
            out.repaint = true;
            out.changed.extend(o.changed);
        }
        for p in i.spoken.drain(..) {
            let o = w.ui.spoken(&p, &mut *w.host);
            out.repaint |= o.repaint;
            out.changed.extend(o.changed);
        }
        for t in i.typed.drain(..) {
            let o = w.ui.dictate(&t);
            out.repaint |= o.repaint;
            out.changed.extend(o.changed);
        }
        if i.front {
            // SAFETY: our own window.
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
        finish(hwnd, w, out);
    });
}

unsafe fn paint(hwnd: HWND) {
    // SAFETY: BeginPaint/EndPaint pair on our own window; the surface is freed before EndPaint.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let r = ps.rcPaint;
        let dirty = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
        with_win(|w| {
            let frame = w.ui.layout(&w.fonts);
            w.meter = frame.widget(crate::ui::Ctl::Level).map(|x| x.rect);
            if let Some(mut sf) = Surface::new(dirty) {
                w.ui.paint(&frame, &mut sf, &w.fonts);
                let _ = BitBlt(hdc, dirty.x, dirty.y, dirty.w, dirty.h, Some(sf.hdc()), 0, 0, SRCCOPY);
            }
        });
        let _ = EndPaint(hwnd, &ps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::FakeHost;
    use std::rc::Rc;

    fn pump() {
        // SAFETY: drains this thread's queue without blocking.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    /// A hidden window: sent and posted clicks, keys and characters change nothing, because
    /// none of them comes from a real device.
    #[test]
    fn synthetic_messages_are_rejected_by_the_real_window() {
        let changes: Rc<RefCell<Vec<Field>>> = Rc::default();
        let c2 = Rc::clone(&changes);
        let mut o = OpenOpts::new(Settings::default(), Box::new(FakeHost::default()));
        o.show = Show::Hidden;
        o.section = Section::Voice;
        o.exclude_from_capture = false;
        o.on_change = Box::new(move |_, f| c2.borrow_mut().extend_from_slice(f));
        let h = open(o).unwrap();
        let hwnd = h.hwnd();
        // Where the "Read back" toggle is.
        let (x, y) = with_win(|w| {
            let f = w.ui.layout(&w.fonts);
            let r = f.widget(crate::ui::Ctl::ReadBack).unwrap().rect;
            (r.x + r.w / 2, r.cy())
        })
        .unwrap();
        let lp = LPARAM(((y as isize) << 16) | (x as isize & 0xffff));
        // SAFETY: messages to our own hidden window on this thread.
        unsafe {
            for (m, wp) in [(WM_LBUTTONDOWN, 1usize), (WM_LBUTTONUP, 0)] {
                SendMessageW(hwnd, m, Some(WPARAM(wp)), Some(lp));
            }
            for (m, wp) in [(WM_LBUTTONDOWN, 1usize), (WM_LBUTTONUP, 0)] {
                let _ = PostMessageW(Some(hwnd), m, WPARAM(wp), lp);
            }
            pump();
            // Tab to the first control, Space to toggle, typed characters.
            for vk in [0x09usize, 0x09, 0x20, 0x0D, 0x27] {
                SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(vk)), Some(LPARAM(0)));
                let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(vk), LPARAM(0));
            }
            for ch in "123".chars() {
                SendMessageW(hwnd, WM_CHAR, Some(WPARAM(ch as usize)), Some(LPARAM(0)));
            }
            pump();
        }
        let (s, focus) = with_win(|w| (w.ui.settings.clone(), w.ui.focus)).unwrap();
        assert_eq!(s, Settings::default());
        assert_eq!(focus, None);
        assert!(changes.borrow().is_empty());
        // Outside a message handler nothing counts as real either.
        assert!(!real_input());
        // The spoken path still works for the pop-up's own recogniser (no confirm open: no-op).
        h.spoken("confirm 1 2 3");
        h.close();
        pump();
        assert!(!h.is_open());
    }
}
