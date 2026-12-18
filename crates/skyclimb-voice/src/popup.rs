//! The pop-up window: one layered, no-activate, topmost tool window that shows the pill and,
//! above or below it, the approval card, the menu, the microphone list or the help panel. Its
//! pixels come from `ui::layout` and `ui::paint`; this file only handles Windows messages,
//! placement on the monitor and input provenance.
//!
//! Input rules (UI spec 13.1): a control that loosens what the agent may do (Yes, No, Resume, act
//! mode, a microphone pick, mic on from off or asleep, quit, send) answers only to real mouse input
//! that goes down and up on that same control. Yes and No also need the question painted when the
//! button went down to still be the pending one, and both they and Resume are inert for 400 ms
//! after they were painted. Stop, sleep, mic off and hiding accept any input.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC, DeleteObject, ETO_OPAQUE,
    EnumDisplayMonitors, ExtTextOutW, FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD, GdiFlush, GetMonitorInfoW, GetTextExtentPoint32W, GetTextFaceW,
    HDC, HFONT, HGDIOBJ, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MONITORINFOEXW, MonitorFromPoint, NONANTIALIASED_QUALITY, OPAQUE,
    OUT_DEFAULT_PRECIS, SelectObject, SetBkColor, SetBkMode, SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, RegisterHotKey, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    UnregisterHotKey, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, HWND_TOPMOST, IDC_ARROW, KillTimer,
    LoadCursorW, MA_NOACTIVATE, MONITORINFOF_PRIMARY, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetTimer, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA,
    UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_CHAR, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_HOTKEY, WM_KEYDOWN,
    WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::app::{Ev, ListenCmd};
use crate::paint::TextMask;
use crate::settings::{self, BarPlace};
use crate::sys::{Credit, Hotkey, key_credit, real_input};
use crate::ui::{self, Frame, HAlign, Hit, Intent, Listen, MenuCmd, Panel, Settle, Theme, UiState, View};

const WM_REFRESH: u32 = WM_APP + 1;
/// WM_MOUSELEAVE (winuser.h), which the windows crate does not export.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// Open the settings window (a request waits in SettingsSlot).
const WM_SETTINGS: u32 = WM_APP + 2;
const HOTKEY_TOGGLE: i32 = 1;
const HOTKEY_CANCEL: i32 = 2;
const HOTKEY_TYPE: i32 = 3;
/// WM_CAPTURECHANGED (winuser.h).
const WM_CAPTURECHANGED: u32 = 0x0215;
const TIMER_ESC: usize = 1;
const TIMER_ANIM: usize = 2;
/// Hover intent: runs only while the pointer rests on, or has just left, the bar.
const TIMER_HOVER: usize = 3;
const HOVER_MS: u32 = 30;
const TIMER_CARD: usize = 4;
const TIMER_ARM: usize = 5;
const TIMER_TICK: usize = 6;
/// "Hide during full screen": how often the shell is asked whether something runs full screen.
const TIMER_FULL: usize = 7;
const ESC_WINDOW: Duration = Duration::from_millis(600);
/// Yes, No and Resume do nothing this long after they were painted.
pub const ARM: Duration = Duration::from_millis(400);
/// A menu or microphone list stays open this long after the pointer leaves it.
const PANEL_LEAVE: Duration = Duration::from_millis(1500);
/// Every window this program shows has a class name starting with this: the engine refuses
/// windows of these classes by name (UI spec 13.2).
pub const CLASS: PCWSTR = w!("SkyclimbVoicePopup");

/// A scripted view for `--ui-demo` (no real pointer is moved).
#[derive(Clone, Debug, Default)]
pub struct DemoView {
    pub inside: bool,
    pub hover: Option<Hit>,
    pub panel: Panel,
    pub place: Option<BarPlace>,
}

/// Send-able handle the core thread uses to update the pop-up.
#[derive(Clone)]
pub struct PopupHandle {
    hwnd: isize,
    state: Arc<Mutex<UiState>>,
    demo: Arc<Mutex<Option<DemoView>>>,
    settings: Arc<Mutex<SettingsSlot>>,
    /// What the settings window reads from the core (devices, voices, busy).
    pub host: crate::host::Shared,
}

/// The settings window as the core sees it.
#[derive(Default)]
pub struct SettingsSlot {
    /// An open request (with the section asked for) for the UI thread.
    want: Option<Option<String>>,
    handle: Option<skyclimb_ui::SettingsHandle>,
}

impl PopupHandle {
    /// A handle with no window, for the end-to-end check: the core fills the state as it would
    /// for the pop-up and the check reads it back (the painted question and its key).
    pub fn headless() -> PopupHandle {
        PopupHandle {
            hwnd: 0,
            state: Arc::new(Mutex::new(UiState::default())),
            demo: Arc::new(Mutex::new(None)),
            settings: Arc::default(),
            host: Arc::default(),
        }
    }

    /// Opens the settings window (or brings it to the front), at section when one is named.
    pub fn open_settings(&self, section: Option<String>) {
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).want = Some(section);
        self.post(WM_SETTINGS);
    }

    /// An open request is waiting for the UI thread (the end-to-end check has no window).
    pub fn settings_wanted(&self) -> Option<Option<String>> {
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).want.clone()
    }

    pub fn close_settings(&self) {
        if let Some(h) = self.settings_window() {
            h.close();
        }
    }

    /// The settings window, if it was opened (it may have been closed since).
    pub fn settings_window(&self) -> Option<skyclimb_ui::SettingsHandle> {
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).handle.clone()
    }

    /// What the pop-up would show now.
    pub fn snapshot(&self) -> UiState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn update(&self, f: impl FnOnce(&mut UiState)) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut s);
        }
        self.post(WM_REFRESH);
    }

    fn post(&self, msg: u32) {
        if self.hwnd == 0 {
            return;
        }
        // SAFETY: posting to a window handle is safe even if the window is gone; the call fails.
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut core::ffi::c_void)), msg, WPARAM(0), LPARAM(0));
        }
    }

    /// Demo only: shows the window as if the pointer were over it, a panel open, or the bar moved.
    pub fn demo(&self, d: Option<DemoView>) {
        *self.demo.lock().unwrap_or_else(|e| e.into_inner()) = d;
        self.post(WM_REFRESH);
    }

    /// Demo only: the window's position and size now, for the log.
    pub fn window_rect(&self) -> Option<[i32; 4]> {
        let mut r = RECT::default();
        // SAFETY: reads our own window's rectangle.
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(HWND(self.hwnd as *mut core::ffi::c_void), &mut r) }
            .ok()
            .map(|_| [r.left, r.top, r.right, r.bottom])
    }

    /// Demo only: the window's extended styles and capture exclusion, as read back from Windows.
    pub fn layered_info(&self) -> String {
        use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowDisplayAffinity, GetWindowLongW};
        let h = HWND(self.hwnd as *mut core::ffi::c_void);
        // SAFETY: reads our own window's style and display affinity.
        let (ex, aff) = unsafe {
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            let mut a = 0u32;
            let _ = GetWindowDisplayAffinity(h, &mut a);
            (ex, a)
        };
        format!(
            "layered {}, no-activate {}, topmost {}, tool window {}, excluded from capture {}",
            ex & WS_EX_LAYERED.0 != 0,
            ex & WS_EX_NOACTIVATE.0 != 0,
            ex & WS_EX_TOPMOST.0 != 0,
            ex & WS_EX_TOOLWINDOW.0 != 0,
            aff == WDA_EXCLUDEFROMCAPTURE.0
        )
    }

    pub fn close(&self) {
        self.post(windows::Win32::UI::WindowsAndMessaging::WM_CLOSE);
    }
}

pub struct PopupOpts {
    pub toggle: Hotkey,
    pub toggle_label: String,
    pub cancel: Option<Hotkey>,
    /// Switches the box to typing (and back).
    pub typing: Option<Hotkey>,
    /// Do not save the bar's position (demo runs).
    pub keep_place: bool,
    /// Start on this monitor (device name) instead of the remembered one, not saved.
    pub monitor: Option<String>,
    /// The `font` and `font_smoothing` settings.
    pub font: Option<String>,
    pub font_smoothing: Option<bool>,
    /// Register no global hotkeys at all (--no-hotkeys): voice and clicks only.
    pub no_hotkeys: bool,
    /// Show the notification area icon.
    pub tray: bool,
    /// The settings window's bar options.
    pub bar: BarPrefs,
}

/// Result of hotkey registration, reported to the user.
pub struct HotkeyReport {
    pub toggle_ok: bool,
    pub cancel_ok: bool,
}

struct Drag {
    cursor: (i32, i32),
    anchor: (f32, f32),
    moved: bool,
    start: BarPlace,
}

/// A mouse button that went down on a control.
struct Press {
    hit: Option<Hit>,
    real: bool,
    /// The question on screen at that moment.
    key: Option<(String, String)>,
    /// The control had been painted long enough to be armed.
    armed: bool,
    /// The stop generation Resume showed.
    generation: Option<u64>,
}

/// The settings window's options for the bar (UI spec, Bar).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarPrefs {
    /// Show on the monitor with the pointer.
    pub follow_cursor: bool,
    /// Out of the way while a program runs full screen (questions, stops and errors still show).
    pub hide_fullscreen: bool,
    /// The controls show when the pointer is over the bar.
    pub hover_expand: bool,
    /// Live words on the bar while the user speaks.
    pub show_transcript: bool,
}

impl BarPrefs {
    pub fn of(s: &skyclimb_ui::Settings) -> BarPrefs {
        BarPrefs {
            follow_cursor: s.bar_follow_cursor,
            hide_fullscreen: s.bar_hide_fullscreen,
            hover_expand: s.bar_hover_expand,
            show_transcript: s.bar_show_transcript,
        }
    }

    /// The demo and the pictures: the bar where it is placed, nothing depending on the screen.
    pub fn fixed() -> BarPrefs {
        BarPrefs {
            follow_cursor: false,
            hide_fullscreen: false,
            hover_expand: true,
            show_transcript: true,
        }
    }
}

/// A full-screen program or presentation is in front (the shell's own answer).
fn full_screen_now() -> bool {
    use windows::Win32::UI::Shell::{QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    // SAFETY: no arguments; returns a plain value.
    matches!(
        unsafe { SHQueryUserNotificationState() },
        Ok(q) if q == QUNS_BUSY || q == QUNS_RUNNING_D3D_FULL_SCREEN || q == QUNS_PRESENTATION_MODE
    )
}

struct WinState {
    hwnd: isize,
    bar: BarPrefs,
    /// Something runs full screen and `bar.hide_fullscreen` is on.
    full_screen: bool,
    /// The hotkeys registered now: talk, type, stop.
    keys: [Option<Hotkey>; 3],
    tx: Sender<Ev>,
    state: Arc<Mutex<UiState>>,
    demo: Arc<Mutex<Option<DemoView>>>,
    shown: bool,
    esc_down: bool,
    esc_last: Option<Instant>,
    view: View,
    frame: Frame,
    place: BarPlace,
    keep_place: bool,
    text: GdiText,
    theme: Theme,
    k: f32,
    /// The window that had the keyboard before typing started; it gets it back after.
    before_typing: isize,
    drag: Option<Drag>,
    /// Hover intent: whether the extra controls are out.
    intent: Intent,
    /// The held and easing geometry of the pill.
    settle: Settle,
    /// Place the bar from its settings on the next render even if the pointer is near (after a
    /// drop, a reset, a scale change).
    refit: bool,
    card_at: Option<Instant>,
    resume_at: Option<(u64, Instant)>,
    timers: u32,
    tracking: bool,
    /// The anchor point on screen of the last frame (physical pixels).
    anchor: (f32, f32),
    /// The window's top left on screen, and whether the last frame reached the screen.
    origin: (i32, i32),
    uploaded: bool,
    last_st: UiState,
    settings: Arc<Mutex<SettingsSlot>>,
    host: crate::host::Shared,
    tray: Option<crate::tray::Tray>,
    taskbar_created: u32,
}

thread_local! {
    static WIN: RefCell<Option<WinState>> = const { RefCell::new(None) };
    /// A key of the text being typed came from injected input: the text is not sent.
    static TYPED_INJECTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Real key presses not yet matched by a typed character: a character with none behind it was
    /// posted to us, not typed.
    static REAL_KEYS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// R5-8: a real Return key went down since typing began or the last submit was refused; the
    /// typed request is sent only on such a Return (or a real click on the send button).
    static REAL_RETURN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PRESSED: RefCell<Option<Press>> = const { RefCell::new(None) };
    /// The approval (id, nonce) shown when typing started (None: no question was shown).
    static TYPING_FOR: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
    /// The approval (id, nonce) whose card this thread last put on screen (R4-12). Clicks and typed
    /// answers count only while it equals the pending one, so a question replaced before the
    /// repaint gets nothing.
    static PAINTED: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// The pending approval and the one on screen are the same (both None counts as the same).
fn painted_current() -> bool {
    let pending = with_ui(|u| u.approval_key.clone()).flatten();
    PAINTED.with(|p| *p.borrow() == pending)
}

/// The approval drawn on screen, if it is still the pending one.
fn painted_key() -> Option<(String, String)> {
    if painted_current() {
        PAINTED.with(|p| p.borrow().clone())
    } else {
        None
    }
}

fn send(ev: Ev) {
    WIN.with(|w| {
        if let Ok(b) = w.try_borrow()
            && let Some(s) = b.as_ref()
        {
            let _ = s.tx.send(ev);
        }
    });
}

// Windows can call the window procedure again from inside a call made while the state is
// borrowed (UpdateLayeredWindow onto another monitor sends WM_DPICHANGED at once). The nested
// call then finds the state busy and does nothing: what it would do is posted for later.

fn with_ui<R>(f: impl FnOnce(&mut UiState) -> R) -> Option<R> {
    let st = WIN.with(|w| w.try_borrow().ok()?.as_ref().map(|s| Arc::clone(&s.state)))?;
    let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
    Some(f(&mut s))
}

fn with_win<R>(f: impl FnOnce(&mut WinState) -> R) -> Option<R> {
    WIN.with(|w| w.try_borrow_mut().ok()?.as_mut().map(f))
}

// ---------------------------------------------------------------- monitors and theme

#[derive(Clone, Debug)]
pub struct Mon {
    pub name: String,
    pub rect: [i32; 4],
    pub work: [i32; 4],
    pub dpi: u32,
    pub primary: bool,
}

unsafe extern "system" fn monitor_cb(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
    // SAFETY: lp is the address of a Vec<HMONITOR> owned by the caller for the enumeration.
    unsafe { (*(lp.0 as *mut Vec<HMONITOR>)).push(m) };
    BOOL(1)
}

fn mon_info(m: HMONITOR) -> Option<Mon> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: an EX struct with its size set, passed as the plain struct it starts with.
    let ok = unsafe { GetMonitorInfoW(m, &mut mi.monitorInfo as *mut MONITORINFO) }.as_bool();
    if !ok {
        return None;
    }
    let (mut x, mut y) = (96u32, 96u32);
    // SAFETY: plain query on a live monitor handle.
    let _ = unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y) };
    let r = |r: RECT| [r.left, r.top, r.right, r.bottom];
    let n = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
    Some(Mon {
        name: String::from_utf16_lossy(&mi.szDevice[..n]),
        rect: r(mi.monitorInfo.rcMonitor),
        work: r(mi.monitorInfo.rcWork),
        dpi: x.max(48),
        primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    })
}

pub fn monitors() -> Vec<Mon> {
    let mut v: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only pushes into `v`, which outlives the call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(monitor_cb), LPARAM(&mut v as *mut Vec<HMONITOR> as isize));
    }
    v.into_iter().filter_map(mon_info).collect()
}

fn mon_at(x: i32, y: i32) -> Option<Mon> {
    // SAFETY: plain query.
    mon_info(unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTOPRIMARY) })
}

/// The bar's monitor: the remembered one by name, else the primary one.
fn mon_for(name: &str) -> Option<Mon> {
    let all = monitors();
    all.iter()
        .find(|m| !name.is_empty() && m.name == name)
        .or_else(|| all.iter().find(|m| m.primary))
        .or(all.first())
        .cloned()
}

/// Margins of the bar from the work area edges, logical pixels.
const EDGE: f32 = 12.0;
const SIDE: f32 = 16.0;

/// Where the anchor point of a placed bar is on screen.
pub fn anchor_point(p: &BarPlace, m: &Mon) -> (f32, f32) {
    let k = m.dpi as f32 / 96.0;
    let [l, t, r, b] = m.work.map(|v| v as f32);
    let x = (l + p.fx * (r - l)).clamp(l + SIDE * k, r - SIDE * k);
    let y = (t + p.fy * (b - t)).clamp(t + EDGE * k, b - EDGE * k);
    (x, y)
}

/// The six snap spots of a monitor, as placements.
pub fn snap_spots(m: &Mon) -> Vec<BarPlace> {
    let mut v = Vec::new();
    for top in [false, true] {
        for (align, fx) in [(HAlign::Left, 0.0), (HAlign::Center, 0.5), (HAlign::Right, 1.0)] {
            v.push(BarPlace {
                align,
                top,
                fx,
                fy: if top { 0.0 } else { 1.0 },
                monitor: m.name.clone(),
            });
        }
    }
    v
}

/// Where a bar dropped with its pill at `pill` (screen rect) belongs: the nearest snap spot when
/// one is close, else where it was left.
pub fn drop_place(pill: crate::paint::Rect, m: &Mon) -> BarPlace {
    let k = m.dpi as f32 / 96.0;
    let [l, t, r, b] = m.work.map(|v| v as f32);
    let (ww, wh) = ((r - l).max(1.0), (b - t).max(1.0));
    let top = pill.cy() < t + wh / 2.0;
    let third = (pill.cx() - l) / ww;
    let align = if third < 1.0 / 3.0 {
        HAlign::Left
    } else if third > 2.0 / 3.0 {
        HAlign::Right
    } else {
        HAlign::Center
    };
    let ax = match align {
        HAlign::Left => pill.x,
        HAlign::Center => pill.cx(),
        HAlign::Right => pill.right(),
    };
    let ay = if top { pill.y } else { pill.bottom() };
    for s in snap_spots(m) {
        if s.top != top || s.align != align {
            continue;
        }
        let (sx, sy) = anchor_point(&s, m);
        if (sx - ax).abs() <= 64.0 * k && (sy - ay).abs() <= 64.0 * k {
            return s;
        }
    }
    BarPlace {
        align,
        top,
        fx: ((ax - l) / ww).clamp(0.0, 1.0),
        fy: ((ay - t) / wh).clamp(0.0, 1.0),
        monitor: m.name.clone(),
    }
}

/// Dark or light, from the Windows app theme (`AppsUseLightTheme`).
pub fn system_theme() -> Theme {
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
    if ok && v == 1 { Theme::light() } else { Theme::dark() }
}

// ---------------------------------------------------------------- text

/// Text through GDI as a coverage mask: white on black with grayscale antialiasing, read back
/// and composited by [`paint::Canvas::text`] in linear light. ClearType is never used (its colour
/// fringes cannot go onto a per-pixel alpha window). Fonts are created at the real pixel height
/// for the monitor; masks are cached by string, size and weight.
pub struct GdiText {
    dc: HDC,
    fonts: HashMap<(i32, i32), HFONT>,
    cache: HashMap<(String, i32, i32), Rc<TextMask>>,
    face: Vec<u16>,
    selected: Option<(i32, i32)>,
    /// Grayscale antialiasing; off gives the crisp one-bit look of a classic bitmap face.
    smooth: bool,
    /// Light text on a dark fill: regular text is drawn at medium weight so it does not look thin.
    pub dark: bool,
}

/// Faces that are bitmaps or hinted for one-bit rendering: drawn without smoothing unless the
/// user turns it on.
const CRISP_FACES: &[&str] = &[
    "ms sans serif",
    "ms serif",
    "small fonts",
    "system",
    "fixedsys",
    "terminal",
    "courier",
];

impl GdiText {
    pub fn new() -> GdiText {
        Self::with(None, None)
    }

    /// The system face (Segoe UI Variable Text, else Segoe UI), or `font` when that family is
    /// installed. `smooth` overrides the default antialiasing choice for the face.
    pub fn with(font: Option<&str>, smooth: Option<bool>) -> GdiText {
        // SAFETY: a memory DC owned by this value, deleted on drop.
        let dc = unsafe { CreateCompatibleDC(None) };
        let mut t = GdiText {
            dc,
            fonts: HashMap::new(),
            cache: HashMap::new(),
            face: wide_z("Segoe UI"),
            selected: None,
            smooth: true,
            dark: true,
        };
        let wanted = font.map(str::trim).filter(|f| !f.is_empty());
        let mut chosen = None;
        for name in wanted.into_iter().chain(Some("Segoe UI Variable Text")) {
            if t.installed(name) {
                chosen = Some(name.to_string());
                break;
            }
        }
        if let Some(name) = &chosen {
            t.face = wide_z(name);
        }
        let crisp = chosen
            .as_deref()
            .is_some_and(|n| CRISP_FACES.contains(&n.to_ascii_lowercase().as_str()));
        t.smooth = smooth.unwrap_or(!crisp);
        t
    }

    /// The family is installed: GDI did not substitute another face for it.
    fn installed(&self, name: &str) -> bool {
        let face = wide_z(name);
        let f = self.create(&face, 16, FW_NORMAL.0 as i32);
        // SAFETY: the font is selected into our DC to read its face name, then deleted.
        unsafe {
            let old = SelectObject(self.dc, HGDIOBJ(f.0));
            let mut buf = [0u16; 64];
            let n = (GetTextFaceW(self.dc, Some(&mut buf)) as usize).min(buf.len());
            SelectObject(self.dc, old);
            let _ = DeleteObject(HGDIOBJ(f.0));
            String::from_utf16_lossy(&buf[..n])
                .trim_end_matches('\0')
                .eq_ignore_ascii_case(name)
        }
    }

    fn create(&self, face: &[u16], px: i32, weight: i32) -> HFONT {
        // SAFETY: CreateFontW with a NUL-terminated face name that outlives the call.
        unsafe {
            CreateFontW(
                -px.max(1),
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
                if self.smooth { ANTIALIASED_QUALITY } else { NONANTIALIASED_QUALITY },
                0,
                PCWSTR(face.as_ptr()),
            )
        }
    }

    fn weight(&self, bold: bool) -> i32 {
        match (bold, self.dark && self.smooth) {
            (true, _) => FW_SEMIBOLD.0 as i32,
            (false, true) => FW_MEDIUM.0 as i32,
            (false, false) => FW_NORMAL.0 as i32,
        }
    }

    fn select(&mut self, px: f32, bold: bool) {
        // Whole pixels: the font is made at the height it is drawn at, never scaled.
        let key = (px.round() as i32, self.weight(bold));
        if self.selected == Some(key) {
            return;
        }
        if !self.fonts.contains_key(&key) {
            let f = self.create(&self.face.clone(), key.0, key.1);
            self.fonts.insert(key, f);
        }
        // SAFETY: a font we own, selected into our DC.
        unsafe {
            SelectObject(self.dc, HGDIOBJ(self.fonts[&key].0));
        }
        self.selected = Some(key);
    }

    fn extent(&mut self, s: &str) -> (i32, i32) {
        let w: Vec<u16> = s.encode_utf16().collect();
        let mut sz = SIZE::default();
        // SAFETY: the DC has a font selected; the buffer outlives the call.
        let _ = unsafe { GetTextExtentPoint32W(self.dc, &w, &mut sz) };
        (sz.cx, sz.cy)
    }
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

impl Default for GdiText {
    fn default() -> Self {
        Self::new()
    }
}

impl ui::Text for GdiText {
    fn measure(&mut self, s: &str, px: f32, bold: bool) -> f32 {
        if s.is_empty() {
            return 0.0;
        }
        self.select(px, bold);
        self.extent(s).0 as f32
    }

    fn mask(&mut self, s: &str, px: f32, bold: bool) -> Option<Rc<TextMask>> {
        if s.is_empty() {
            return None;
        }
        let key = (s.to_string(), px.round() as i32, self.weight(bold));
        if let Some(m) = self.cache.get(&key) {
            return Some(m.clone());
        }
        self.select(px, bold);
        let (tw, th) = self.extent(s);
        let (w, h) = ((tw + 2).max(1) as usize, th.max(1) as usize);
        let wide: Vec<u16> = s.encode_utf16().collect();
        // SAFETY: a private top-down 32-bit DIB of w * h pixels, read while selected, then freed.
        let mask = unsafe {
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
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                return None;
            }
            let old = SelectObject(self.dc, HGDIOBJ(bmp.0));
            SetTextColor(self.dc, COLORREF(0x00ff_ffff));
            SetBkColor(self.dc, COLORREF(0));
            SetBkMode(self.dc, OPAQUE);
            let rc = RECT {
                left: 0,
                top: 0,
                right: w as i32,
                bottom: h as i32,
            };
            let _ = ExtTextOutW(self.dc, 1, 0, ETO_OPAQUE, Some(&rc), PCWSTR(wide.as_ptr()), wide.len() as u32, None);
            let _ = GdiFlush();
            let src = std::slice::from_raw_parts(bits as *const u32, w * h);
            let cov = src.iter().map(|p| ((p >> 8) & 0xff) as u8).collect();
            SelectObject(self.dc, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            TextMask { w, h, cov }
        };
        if self.cache.len() >= 200 {
            self.cache.clear();
        }
        let m = Rc::new(mask);
        self.cache.insert(key, m.clone());
        Some(m)
    }
}

impl Drop for GdiText {
    fn drop(&mut self) {
        // SAFETY: fonts and DC were created by this value; nothing else holds them.
        unsafe {
            for f in self.fonts.values() {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
            let _ = DeleteDC(self.dc);
        }
    }
}

// ---------------------------------------------------------------- the window

/// Creates the pop-up and runs the message loop on this thread until the window is destroyed.
/// `ready` is called once with a handle and the hotkey report, before the loop starts.
pub fn run_popup(opts: PopupOpts, tx: Sender<Ev>, ready: impl FnOnce(PopupHandle, HotkeyReport)) -> Result<(), String> {
    let state = Arc::new(Mutex::new(UiState {
        hint: opts.toggle_label.clone(),
        ..Default::default()
    }));
    let demo = Arc::new(Mutex::new(None));
    let slot: Arc<Mutex<SettingsSlot>> = Arc::default();
    let host: crate::host::Shared = Arc::default();
    let mut place = if opts.keep_place {
        BarPlace::default()
    } else {
        settings::load_bar()
    };
    if let Some(m) = &opts.monitor {
        place.monitor = m.clone();
    }
    // SAFETY: standard window creation on the calling thread; all pointers outlive the calls.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let view = View {
            align: place.align,
            top: place.top,
            ..Default::default()
        };
        WIN.with(|w| {
            *w.borrow_mut() = Some(WinState {
                hwnd: 0,
                bar: opts.bar,
                full_screen: false,
                keys: [None; 3],
                tx: tx.clone(),
                state: Arc::clone(&state),
                demo: Arc::clone(&demo),
                shown: false,
                esc_down: false,
                esc_last: None,
                view,
                frame: Frame::default(),
                place,
                keep_place: opts.keep_place || opts.monitor.is_some(),
                text: GdiText::with(opts.font.as_deref(), opts.font_smoothing),
                theme: system_theme(),
                k: 1.0,
                before_typing: 0,
                drag: None,
                intent: Intent::Out,
                settle: Settle::default(),
                refit: true,
                card_at: None,
                resume_at: None,
                timers: 0,
                tracking: false,
                anchor: (0.0, 0.0),
                origin: (0, 0),
                uploaded: false,
                last_st: UiState::default(),
                settings: Arc::clone(&slot),
                host: Arc::clone(&host),
                tray: None,
                taskbar_created: crate::tray::taskbar_created_msg(),
            })
        });
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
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
        // Kept out of screenshots, so `snapshot image` and recordings never show it (13.2).
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

        if opts.tray {
            let mut t = crate::tray::Tray::new(hwnd);
            t.update(&state.lock().unwrap_or_else(|e| e.into_inner()).clone());
            with_win(|s| s.tray = Some(t));
        }
        // --no-hotkeys: nothing is registered, so nothing can conflict (voice and clicks only).
        let toggle_ok =
            opts.no_hotkeys || RegisterHotKey(Some(hwnd), HOTKEY_TOGGLE, HOT_KEY_MODIFIERS(opts.toggle.mods), opts.toggle.vk).is_ok();
        let cancel_ok = match opts.cancel {
            _ if opts.no_hotkeys => true,
            Some(h) => RegisterHotKey(Some(hwnd), HOTKEY_CANCEL, HOT_KEY_MODIFIERS(h.mods), h.vk).is_ok(),
            None => true,
        };
        let type_ok = match opts.typing.filter(|_| !opts.no_hotkeys) {
            Some(h) => RegisterHotKey(Some(hwnd), HOTKEY_TYPE, HOT_KEY_MODIFIERS(h.mods), h.vk).is_ok(),
            None => false,
        };
        with_win(|s| {
            s.hwnd = hwnd.0 as isize;
            s.keys = [
                (!opts.no_hotkeys && toggle_ok).then_some(opts.toggle),
                type_ok.then_some(opts.typing).flatten(),
                (!opts.no_hotkeys && cancel_ok).then_some(opts.cancel).flatten(),
            ];
        });
        if opts.bar.hide_fullscreen {
            timer(hwnd, TIMER_FULL, 1000, true);
        }
        ready(
            PopupHandle {
                hwnd: hwnd.0 as isize,
                state: Arc::clone(&state),
                demo,
                settings: slot,
                host,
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
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_TYPE);
    }
    WIN.with(|w| *w.borrow_mut() = None);
    Ok(())
}

fn timer(hwnd: HWND, id: usize, ms: u32, on: bool) {
    with_win(|s| {
        let bit = 1u32 << id;
        // SAFETY: timers on our own window.
        unsafe {
            if on && s.timers & bit == 0 {
                SetTimer(Some(hwnd), id, ms, None);
                s.timers |= bit;
            } else if !on && s.timers & bit != 0 {
                let _ = KillTimer(Some(hwnd), id);
                s.timers &= !bit;
            }
        }
    });
}

/// Where the pointer is against the bar: (on the pill or an open panel, within the padded area
/// around them). Both false while the window is not on screen.
fn pointer_near(s: &WinState) -> (bool, bool) {
    if !s.shown {
        return (false, false);
    }
    let mut p = POINT::default();
    // SAFETY: reads the pointer position.
    if unsafe { GetCursorPos(&mut p) }.is_err() {
        return (false, false);
    }
    let z = s.frame.zone().moved(s.origin.0 as f32, s.origin.1 as f32);
    let (x, y) = (p.x as f32, p.y as f32);
    (z.contains(x, y), z.outset(ui::NEAR * s.k).contains(x, y))
}

/// Steps the hover intent from where the pointer is now; runs its timer while it is not out.
fn hover_tick(hwnd: HWND) {
    let now = Instant::now();
    let r = with_win(|s| {
        let (on, near) = pointer_near(s);
        let leave = if s.view.panel == Panel::None { ui::LEAVE } else { PANEL_LEAVE };
        let can_open = s.bar.hover_expand || s.view.panel != Panel::None;
        let was = s.intent;
        s.intent = was.step(now, on, near, leave, can_open);
        if was.open() && !s.intent.open() {
            s.view.hover = None;
            if matches!(s.view.panel, Panel::Menu | Panel::Mics) {
                s.view.panel = Panel::None;
            }
        }
        (was.open() != s.intent.open(), s.intent != Intent::Out)
    });
    let Some((changed, active)) = r else { return };
    timer(hwnd, TIMER_HOVER, HOVER_MS, active);
    if changed {
        render(hwnd);
    }
}

/// Lays out, paints and uploads the window for the current state. A frame equal to the one on
/// screen is not painted again, so an idle bar costs nothing.
fn render(hwnd: HWND) {
    let Some(mut st) = with_ui(|u| u.clone()) else { return };
    let (bar, full) = with_win(|s| (s.bar, s.full_screen)).unwrap_or((BarPrefs::fixed(), false));
    if !bar.show_transcript {
        st.partial.clear();
    }
    // Full screen: only what needs the user shows (a question, a stop, an error, typing).
    if full && !(st.typing || st.card.is_some() || st.stopped.is_some() || st.error.is_some()) {
        st.visible = false;
    }
    let now = Instant::now();
    let demo = WIN.with(|w| {
        w.try_borrow()
            .ok()?
            .as_ref()
            .and_then(|s| s.demo.lock().ok().and_then(|d| d.clone()))
    });
    let shown = st.shown();
    let was_shown = with_win(|s| s.shown).unwrap_or(false);
    if !shown {
        if was_shown {
            // SAFETY: our own window.
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        PAINTED.with(|p| *p.borrow_mut() = None);
        with_win(|s| {
            s.shown = false;
            s.view.panel = Panel::None;
            s.intent = Intent::Out;
            s.settle.reset();
            s.uploaded = false;
            s.refit = true;
        });
        for t in [TIMER_ESC, TIMER_ANIM, TIMER_CARD, TIMER_TICK, TIMER_HOVER] {
            timer(hwnd, t, 0, false);
        }
        return;
    }
    // A control held down (painted pressed); any press at all holds the layout.
    let (pressing, pressed) = PRESSED.with(|p| {
        let p = p.borrow();
        let hit = p.as_ref().and_then(|p| p.hit).filter(|h| !matches!(h, Hit::Body | Hit::Panel));
        (p.is_some(), hit)
    });
    let result = with_win(|s| {
        if let Some(d) = &demo {
            s.view.hover = d.hover;
            s.view.panel = d.panel;
            if let Some(p) = &d.place
                && *p != s.place
            {
                s.place = p.clone();
                s.refit = true;
            }
        }
        s.view.align = s.place.align;
        s.view.top = s.place.top;
        if st.card.is_some() && matches!(s.view.panel, Panel::Menu | Panel::Mics) {
            s.view.panel = Panel::None;
        }
        if st.help && s.view.panel == Panel::None {
            s.view.panel = Panel::Help;
        } else if !st.help && s.view.panel == Panel::Help {
            s.view.panel = Panel::None;
        }
        // Held: the pointer is near the bar, the controls are out, or a button is down. Then
        // nothing moves: same monitor, same anchor, same geometry.
        let (_, near) = pointer_near(s);
        let held = s.shown && !s.refit && (near || s.intent != Intent::Out || pressing || s.drag.is_some());
        let placed = match &s.drag {
            Some(d) if d.moved => {
                let mut p = POINT::default();
                // SAFETY: reads the pointer position.
                let _ = unsafe { GetCursorPos(&mut p) };
                let a = (d.anchor.0 + (p.x - d.cursor.0) as f32, d.anchor.1 + (p.y - d.cursor.1) as f32);
                mon_at(a.0 as i32, a.1 as i32).map(|m| (m.dpi as f32 / 96.0, a))
            }
            _ if held => Some((s.k, s.anchor)),
            _ => {
                // "Follow the pointer": the monitor the pointer is on.
                let mon = if s.bar.follow_cursor {
                    let mut p = POINT::default();
                    // SAFETY: reads the pointer position.
                    let _ = unsafe { GetCursorPos(&mut p) };
                    mon_at(p.x, p.y).or_else(|| mon_for(&s.place.monitor))
                } else {
                    mon_for(&s.place.monitor)
                };
                mon.map(|m| (m.dpi as f32 / 96.0, anchor_point(&s.place, &m)))
            }
        };
        let (k, anchor) = placed?;
        s.refit = false;
        s.k = k;
        s.view.armed = s.card_at.is_some_and(|t| now >= t + ARM);
        s.view.resume_armed = s.resume_at.is_some_and(|(g, t)| st.stopped == Some(g) && now >= t + ARM);
        let open = match &demo {
            Some(d) => d.inside,
            None => s.intent.open() && s.bar.hover_expand,
        };
        s.view.inside = open;
        s.view.pressed = pressed;
        let want = ui::geom(&st, open || s.view.panel != Panel::None, s.k, &mut s.text, now);
        let (g, e, animating) = s.settle.step(want, held, now);
        s.view.geom = Some(g);
        s.view.expand = Some(e);
        let frame = ui::layout(&st, &s.view, s.k, &s.theme, &mut s.text, now);
        let x = (anchor.0 - frame.anchor.0).round() as i32;
        let y = (anchor.1 - frame.anchor.1).round() as i32;
        s.anchor = anchor;
        let same = s.uploaded && s.shown && (x, y) == s.origin && frame == s.frame;
        let ok = same || upload(hwnd, &ui::paint(&frame, &mut s.text), x, y);
        s.uploaded = ok;
        s.origin = (x, y);
        if ok && !s.shown {
            // SAFETY: shows our own window without activating it.
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            s.shown = true;
        }
        s.frame = frame;
        Some((ok, animating))
    })
    .flatten();
    let Some((ok, animating)) = result else { return };
    // The question is on screen now (R4-12), if the copy to the screen worked (R5-8: when it
    // failed, nothing counts as shown).
    let drawn = with_win(|s| s.frame.card_drawn).unwrap_or(false);
    let key = if ok && drawn { st.approval_key.clone() } else { None };
    let changed = PAINTED.with(|p| {
        let c = *p.borrow() != key;
        *p.borrow_mut() = key.clone();
        c
    });
    let resume = with_win(|s| s.frame.resume_drawn).unwrap_or(false) && ok;
    let mut arm = false;
    with_win(|s| {
        if changed {
            s.card_at = key.as_ref().map(|_| now);
            arm |= key.is_some();
        }
        match (resume, st.stopped) {
            (true, Some(g)) if s.resume_at.is_none_or(|(rg, _)| rg != g) => {
                s.resume_at = Some((g, now));
                arm = true;
            }
            (false, _) => s.resume_at = None,
            _ => {}
        }
    });
    if arm {
        // One repaint when the buttons become live.
        timer(hwnd, TIMER_ARM, ARM.as_millis() as u32 + 10, true);
    }
    timer(hwnd, TIMER_ANIM, 16, animating);
    timer(hwnd, TIMER_ESC, 25, st.busy || st.card.is_some());
    timer(hwnd, TIMER_CARD, 250, st.card.is_some());
    timer(hwnd, TIMER_TICK, 1000, st.busy && st.thinking_since.is_some() && st.step.is_empty());
    if !(st.busy || st.card.is_some()) {
        with_win(|s| s.esc_last = None);
    }
    with_win(|s| s.last_st = st);
}

/// Copies premultiplied pixels to the layered window at (x, y).
fn upload(hwnd: HWND, c: &crate::paint::Canvas, x: i32, y: i32) -> bool {
    if c.w == 0 || c.h == 0 {
        return false;
    }
    // SAFETY: a private top-down DIB of c.w * c.h pixels, filled, uploaded, then freed.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return false;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: c.w as i32,
                biHeight: -(c.h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return false;
        };
        let mut ok = false;
        if !bits.is_null() {
            std::slice::from_raw_parts_mut(bits as *mut u32, c.w * c.h).copy_from_slice(&c.px);
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            let _ = GdiFlush();
            let size = SIZE {
                cx: c.w as i32,
                cy: c.h as i32,
            };
            let src = POINT { x: 0, y: 0 };
            let dst = POINT { x, y };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            ok = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .is_ok();
            SelectObject(dc, old);
        }
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(dc);
        ok
    }
}

/// Typing starts: the pop-up takes the keyboard (only now, on the user's hotkey or click) and
/// gives it back to the window that had it when typing ends.
fn start_typing(hwnd: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};
    // SAFETY: plain window manager calls; the previous foreground handle is only stored.
    let prev = unsafe { GetForegroundWindow() };
    with_win(|s| {
        s.before_typing = prev.0 as isize;
        s.view.panel = Panel::None;
    });
    TYPED_INJECTED.with(|t| t.set(false));
    // Key credits from before typing began never pay for typed characters (R4-12).
    REAL_KEYS.with(|k| k.set(0));
    REAL_RETURN.with(|k| k.set(false));
    let shown = painted_key();
    TYPING_FOR.with(|t| *t.borrow_mut() = shown);
    with_ui(|u| {
        u.typing = true;
        u.typed.clear();
    });
    render(hwnd);
    // SAFETY: our own window.
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

fn stop_typing(hwnd: HWND, submit: bool) {
    use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    let text = with_ui(|u| {
        u.typing = false;
        std::mem::take(&mut u.typed)
    })
    .unwrap_or_default();
    let prev = with_win(|s| std::mem::take(&mut s.before_typing)).unwrap_or(0);
    // SAFETY: gives the keyboard back to the window that had it; fails harmlessly if it is gone.
    unsafe {
        if prev != 0 {
            let _ = SetForegroundWindow(HWND(prev as *mut core::ffi::c_void));
        }
    }
    render(hwnd);
    // Text that any injected key went into is dropped: only the user's own typing is a request.
    let injected = TYPED_INJECTED.with(|t| t.replace(false));
    if submit && injected {
        eprintln!("typed text dropped: part of it came from injected input");
    } else if submit && !text.trim().is_empty() {
        let bound = TYPING_FOR.with(|t| t.borrow_mut().take());
        send(Ev::Typed(text.trim().to_string(), Instant::now(), bound));
    }
}

fn point(lp: LPARAM) -> (f32, f32) {
    ((lp.0 & 0xffff) as i16 as f32, ((lp.0 >> 16) & 0xffff) as i16 as f32)
}

fn hit_at(lp: LPARAM) -> Option<Hit> {
    let (x, y) = point(lp);
    with_win(|s| s.frame.hit(x, y)).flatten()
}

/// Whether a control was armed (painted long enough ago) at this moment.
fn armed(h: Hit) -> bool {
    let now = Instant::now();
    with_win(|s| match h {
        Hit::Yes | Hit::No => s.card_at.is_some_and(|t| now >= t + ARM),
        Hit::Resume | Hit::Menu(MenuCmd::Resume) => s.resume_at.is_some_and(|(_, t)| now >= t + ARM) || matches!(h, Hit::Menu(_)),
        _ => true,
    })
    .unwrap_or(false)
}

fn set_panel(hwnd: HWND, p: Panel) {
    with_win(|s| s.view.panel = p);
    render(hwnd);
}

/// A click that went down and came up on the same control.
fn clicked(hwnd: HWND, h: Hit, press: &Press, real_up: bool) {
    let st = with_win(|s| s.last_st.clone()).unwrap_or_default();
    if h.guarded(st.listen, st.guide) && !(press.real && real_up) {
        eprintln!("ignored a click on {h:?}: it did not go down and up with a real mouse");
        return;
    }
    if matches!(h, Hit::Yes | Hit::No | Hit::Resume) && !press.armed {
        eprintln!("ignored a click on {h:?}: it came within 400 ms of the button appearing");
        return;
    }
    match h {
        Hit::Body | Hit::Panel => {
            if st.help {
                send(Ev::Help(false));
            } else if with_win(|s| s.view.panel).is_some_and(|p| p != Panel::None) && h == Hit::Body {
                set_panel(hwnd, Panel::None);
            }
        }
        Hit::Mic => send(Ev::Listen(if st.listen == Listen::Listening {
            ListenCmd::Sleep
        } else {
            ListenCmd::Wake
        })),
        Hit::MicArrow => {
            let open = with_win(|s| s.view.panel == Panel::Mics).unwrap_or(false);
            if !open {
                send(Ev::MicRefresh);
            }
            set_panel(hwnd, if open { Panel::None } else { Panel::Mics });
        }
        Hit::More => {
            let open = with_win(|s| s.view.panel == Panel::Menu).unwrap_or(false);
            set_panel(hwnd, if open { Panel::None } else { Panel::Menu });
        }
        Hit::Stop | Hit::Menu(MenuCmd::Stop) => {
            set_panel(hwnd, Panel::None);
            send(Ev::Cancel);
        }
        Hit::Resume | Hit::Menu(MenuCmd::Resume) => {
            set_panel(hwnd, Panel::None);
            match press.generation {
                Some(g) if g > 0 => send(Ev::Resume(g)),
                _ => eprintln!("ignored a resume click: no confirmed stop was on screen"),
            }
        }
        Hit::Type | Hit::Menu(MenuCmd::Type) => start_typing(hwnd),
        Hit::Send => {
            // A real click on send pays for the submit like a real Return.
            stop_typing(hwnd, true);
        }
        Hit::Mode => send(Ev::Mode(!st.guide)),
        Hit::Dismiss => send(Ev::Dismiss),
        Hit::Yes | Hit::No => {
            let yes = h == Hit::Yes;
            let asking = st.approval.is_some();
            // Only for the question that was shown when the button went down; a replaced
            // question gets nothing (the core checks the id and nonce too).
            match &press.key {
                Some((id, nonce)) if asking && Some((id.clone(), nonce.clone())) == painted_key() => send(Ev::Approve {
                    yes,
                    id: id.clone(),
                    nonce: nonce.clone(),
                }),
                _ => eprintln!("ignored an approval click: the question on screen was not the pending one"),
            }
        }
        Hit::MicRow(i) => {
            set_panel(hwnd, Panel::None);
            send(Ev::MicPick {
                generation: st.mics_gen,
                index: i,
            });
        }
        Hit::Menu(m) => {
            set_panel(hwnd, if m == MenuCmd::Microphone { Panel::Mics } else { Panel::None });
            match m {
                MenuCmd::Sleep => send(Ev::Listen(ListenCmd::Sleep)),
                MenuCmd::Wake | MenuCmd::MicOn => send(Ev::Listen(ListenCmd::Wake)),
                MenuCmd::MicOff => send(Ev::Listen(ListenCmd::MicOff)),
                MenuCmd::Microphone => send(Ev::MicRefresh),
                MenuCmd::Guide => send(Ev::Mode(true)),
                MenuCmd::Act => send(Ev::Mode(false)),
                MenuCmd::VoiceOn => send(Ev::Voice(true)),
                MenuCmd::VoiceOff => send(Ev::Voice(false)),
                MenuCmd::CuesOn => send(Ev::Cues(true)),
                MenuCmd::CuesOff => send(Ev::Cues(false)),
                MenuCmd::Hide => send(Ev::Hide(true)),
                MenuCmd::Help => send(Ev::Help(true)),
                MenuCmd::Stricter => send(Ev::Stricter),
                MenuCmd::UseSonnet => send(Ev::UseModel("sonnet")),
                MenuCmd::UseOpus => send(Ev::UseModel("opus")),
                // A real click: the window may take the keyboard.
                MenuCmd::Settings => open_settings_here(None),
                // SAFETY: our own window; WM_DESTROY tells the core to quit.
                MenuCmd::Quit => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                MenuCmd::Stop | MenuCmd::Resume | MenuCmd::Type => {}
            }
        }
    }
}

/// Opens the settings window on this thread (or brings it to the front and goes to `section`).
fn open_settings_here(section: Option<String>) {
    let Some((tx, slot, host)) = with_win(|s| (s.tx.clone(), Arc::clone(&s.settings), Arc::clone(&s.host))) else {
        return;
    };
    let section = section.as_deref().and_then(skyclimb_ui::Section::parse);
    let path = skyclimb_ui::settings::default_path();
    let (mut settings, _) = skyclimb_ui::Settings::load(&path);
    crate::startup::overlay(&mut settings);
    let mut o = skyclimb_ui::OpenOpts::new(settings, Box::new(crate::host::PopupHost::new(host, tx.clone())));
    o.path = Some(path);
    if let Some(s) = section {
        o.section = s;
    }
    o.show = skyclimb_ui::Show::Activate;
    o.on_change = Box::new(move |s, fields| {
        // This runs on the pop-up's thread: the bar and the hotkeys change here, now.
        apply_bar_settings(s, fields);
        let _ = tx.send(Ev::Settings(Box::new(s.clone()), fields.to_vec()));
    });
    match skyclimb_ui::open(o) {
        Ok(h) => {
            if let Some(s) = section {
                h.go_to(s);
            }
            slot.lock().unwrap_or_else(|e| e.into_inner()).handle = Some(h);
        }
        Err(e) => eprintln!("the settings window did not open: {e}"),
    }
}

/// The settings window changed bar or hotkey options: applied on the pop-up's thread.
fn apply_bar_settings(s: &skyclimb_ui::Settings, fields: &[skyclimb_ui::Field]) {
    use skyclimb_ui::Field as F;
    let Some(h) = with_win(|w| w.hwnd).filter(|h| *h != 0) else {
        return;
    };
    let hwnd = HWND(h as *mut core::ffi::c_void);
    let bar = BarPrefs::of(s);
    with_win(|w| {
        w.bar = bar;
        if !bar.hide_fullscreen {
            w.full_screen = false;
        }
    });
    timer(hwnd, TIMER_FULL, 1000, bar.hide_fullscreen);
    if fields.contains(&F::BarReset) {
        let place = BarPlace::default();
        settings::save_bar(&place);
        with_win(|w| {
            w.place = place;
            w.settle.reset();
            w.refit = true;
        });
    }
    if fields
        .iter()
        .any(|f| matches!(f, F::HotkeysOn | F::HotkeyTalk | F::HotkeyType | F::HotkeyStop))
    {
        set_hotkeys(hwnd, s);
    }
    render(hwnd);
}

/// Registers the hotkeys the settings name now. Turning hotkeys off frees Talk and Type; the
/// stop chord stays held until skyclimb restarts (the engine's own stop key was turned off when
/// the pop-up took it, and a stop must always have a key).
fn set_hotkeys(hwnd: HWND, s: &skyclimb_ui::Settings) {
    const MOD_NOREPEAT: u32 = 0x4000;
    let parse = |k: &str| {
        skyclimb_ui::hotkey::Hotkey::parse(k).ok().map(|h| Hotkey {
            mods: h.mods | MOD_NOREPEAT,
            vk: h.vk,
        })
    };
    let want = [
        parse(&s.hotkey_talk).filter(|_| s.hotkeys_on),
        parse(&s.hotkey_type).filter(|_| s.hotkeys_on),
        parse(&s.hotkey_stop),
    ];
    let have = with_win(|w| w.keys).unwrap_or([None; 3]);
    let mut now = have;
    for (i, id) in [HOTKEY_TOGGLE, HOTKEY_TYPE, HOTKEY_CANCEL].into_iter().enumerate() {
        // The stop chord is changed when one is named, never just dropped.
        if i == 2 && (!s.hotkeys_on || want[2].is_none()) {
            continue;
        }
        if want[i] == have[i] {
            continue;
        }
        // SAFETY: hotkeys of our own window.
        unsafe {
            if have[i].is_some() {
                let _ = UnregisterHotKey(Some(hwnd), id);
            }
            now[i] = want[i].filter(|k| RegisterHotKey(Some(hwnd), id, HOT_KEY_MODIFIERS(k.mods), k.vk).is_ok());
        }
    }
    with_win(|w| w.keys = now);
}

fn update_tray() {
    let Some(st) = with_ui(|u| u.clone()) else { return };
    with_win(|s| {
        if let Some(t) = s.tray.as_mut() {
            t.update(&st);
        }
    });
}

/// The shell's message for the tray icon (NOTIFYICON_VERSION_4: the event is the low word).
fn on_tray(hwnd: HWND, lp: LPARAM) {
    use windows::Win32::UI::WindowsAndMessaging::{WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP};
    const NIN_SELECT: u32 = 0x400;
    let event = (lp.0 as u32) & 0xFFFF;
    let hidden = with_ui(|u| u.hidden).unwrap_or(false);
    // V-8: anything beyond showing or hiding the bar needs the pointer on the icon (a callback
    // has no input source to check; see `tray::pointer_on_icon`).
    let beyond = matches!(event, WM_LBUTTONDBLCLK | WM_CONTEXTMENU | WM_RBUTTONUP);
    if beyond && !crate::tray::pointer_on_icon(hwnd) {
        return;
    }
    match event {
        NIN_SELECT | WM_LBUTTONUP => send(Ev::Hide(!hidden)),
        WM_LBUTTONDBLCLK => open_settings_here(None),
        WM_CONTEXTMENU | WM_RBUTTONUP => {
            // The bar's own menu: hand-painted, so its guarded items keep the real-input rules.
            if hidden {
                send(Ev::Hide(false));
            }
            set_panel(hwnd, Panel::Menu);
        }
        _ => {}
    }
}

fn finish_drag(hwnd: HWND, cancel: bool) {
    let Some(d) = with_win(|s| s.drag.take()).flatten() else { return };
    // SAFETY: releases the capture we took at mouse-down.
    unsafe {
        let _ = ReleaseCapture();
    }
    with_win(|s| s.view.dragging = false);
    if !d.moved {
        return;
    }
    if cancel {
        with_win(|s| {
            s.place = d.start;
            s.refit = true;
        });
        render(hwnd);
        return;
    }
    // Where the pill's core (the anchored part) is now on screen.
    let place = with_win(|s| {
        let mut p = POINT::default();
        // SAFETY: reads the pointer position.
        let _ = unsafe { GetCursorPos(&mut p) };
        let a = (d.anchor.0 + (p.x - d.cursor.0) as f32, d.anchor.1 + (p.y - d.cursor.1) as f32);
        let off = (a.0 - s.frame.anchor.0, a.1 - s.frame.anchor.1);
        let core = s.frame.core.moved(off.0, off.1);
        let m = mon_at(core.cx() as i32, core.cy() as i32)?;
        Some((drop_place(core, &m), s.keep_place))
    })
    .flatten();
    if let Some((p, keep)) = place {
        if !keep {
            settings::save_bar(&p);
        }
        with_win(|s| {
            s.place = p;
            s.settle.reset();
            s.refit = true;
        });
    }
    render(hwnd);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let typing = || with_ui(|u| u.typing).unwrap_or(false);
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_HOTKEY => {
            match wp.0 as i32 {
                HOTKEY_TOGGLE => send(Ev::Toggle),
                HOTKEY_CANCEL => send(Ev::Cancel),
                HOTKEY_TYPE if typing() => stop_typing(hwnd, false),
                HOTKEY_TYPE => start_typing(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CHAR if typing() => {
            let c = char::from_u32(wp.0 as u32).unwrap_or('\0');
            match c {
                '\r' => {
                    // R5-8: a submit needs a real Return behind it, used up by this one.
                    if REAL_RETURN.with(|k| k.replace(false)) {
                        stop_typing(hwnd, true);
                    } else {
                        TYPED_INJECTED.with(|t| t.set(true));
                    }
                    return LRESULT(0);
                }
                '\u{1b}' => {
                    stop_typing(hwnd, false);
                    return LRESULT(0);
                }
                '\u{8}' => {
                    with_ui(|u| u.typed.pop());
                }
                c if !c.is_control() => {
                    // Every character needs a real key press behind it.
                    let keys = REAL_KEYS.with(|k| k.get());
                    if keys == 0 {
                        // No real key press behind it: the character is rejected and the text
                        // is not sent.
                        TYPED_INJECTED.with(|t| t.set(true));
                        return LRESULT(0);
                    }
                    REAL_KEYS.with(|k| k.set(keys - 1));
                    with_ui(|u| {
                        if u.typed.chars().count() < 400 {
                            u.typed.push(c)
                        }
                    });
                }
                _ => {}
            }
            render(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN if typing() => {
            if real_input() {
                // R5-8: only keys that type a character earn a credit for one; Return earns the
                // submit; modifiers, arrows and function keys earn nothing.
                match key_credit(wp.0 as u16) {
                    Credit::Char => REAL_KEYS.with(|k| k.set(k.get().saturating_add(1).min(8))),
                    Credit::Return => REAL_RETURN.with(|k| k.set(true)),
                    Credit::None => {}
                }
            } else {
                TYPED_INJECTED.with(|t| t.set(true));
            }
            LRESULT(0)
        }
        WM_KILLFOCUS if typing() => {
            // Clicked elsewhere: typing ends, the text stays unsent.
            with_ui(|u| u.typing = false);
            with_win(|s| s.before_typing = 0);
            render(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !with_win(|s| s.tracking).unwrap_or(true) {
                let mut t = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: asks for one WM_MOUSELEAVE for our own window.
                let _ = unsafe { TrackMouseEvent(&mut t) };
                with_win(|s| s.tracking = true);
            }
            // A drag in progress moves the window; Esc puts it back.
            let dragging = with_win(|s| {
                let k = s.k;
                let d = s.drag.as_mut()?;
                let mut p = POINT::default();
                // SAFETY: reads the pointer position.
                let _ = unsafe { GetCursorPos(&mut p) };
                let (dx, dy) = ((p.x - d.cursor.0) as f32, (p.y - d.cursor.1) as f32);
                if !d.moved && (dx * dx + dy * dy).sqrt() > 4.0 * k {
                    d.moved = true;
                    s.view.dragging = true;
                    s.view.panel = Panel::None;
                }
                Some(d.moved)
            })
            .flatten();
            if let Some(moved) = dragging {
                // SAFETY: reads global key state.
                let esc = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } as u16 & 0x8000 != 0;
                if esc {
                    finish_drag(hwnd, true);
                } else if moved {
                    render(hwnd);
                }
                return LRESULT(0);
            }
            // The control under the pointer is lit; nothing else changes with it.
            let h = hit_at(lp).filter(|h| *h != Hit::Body);
            let changed = with_win(|s| std::mem::replace(&mut s.view.hover, h) != h).unwrap_or(false);
            if changed {
                render(hwnd);
            }
            hover_tick(hwnd);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let changed = with_win(|s| {
                s.tracking = false;
                s.view.hover.take().is_some()
            })
            .unwrap_or(false);
            if changed {
                render(hwnd);
            }
            hover_tick(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let real = real_input();
            let h = hit_at(lp);
            let generation = with_win(|s| s.resume_at.map(|(g, _)| g)).flatten();
            PRESSED.with(|p| {
                *p.borrow_mut() = Some(Press {
                    hit: h,
                    real,
                    // Only a question that is on screen now can be answered (R4-12).
                    key: painted_key(),
                    armed: h.is_some_and(armed),
                    generation,
                })
            });
            if h.is_some() {
                // The button-up comes to us wherever it happens, and counts only on this control.
                // SAFETY: captures the mouse for our own window.
                unsafe {
                    SetCapture(hwnd);
                }
            }
            // Only real mouse input moves the bar.
            if h == Some(Hit::Body) && real && !typing() {
                let mut p = POINT::default();
                // SAFETY: reads the pointer position.
                unsafe {
                    let _ = GetCursorPos(&mut p);
                }
                with_win(|s| {
                    s.drag = Some(Drag {
                        cursor: (p.x, p.y),
                        anchor: s.anchor,
                        moved: false,
                        start: s.place.clone(),
                    })
                });
            }
            render(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let real = real_input();
            // Taken before the capture is released (that clears any press left behind).
            let press = PRESSED.with(|p| p.borrow_mut().take());
            let was_drag = with_win(|s| s.drag.as_ref().map(|d| d.moved)).flatten();
            match was_drag {
                Some(true) => {
                    finish_drag(hwnd, false);
                    return LRESULT(0);
                }
                Some(false) => finish_drag(hwnd, false),
                // SAFETY: releases the capture taken at button-down (harmless without one).
                None => unsafe {
                    let _ = ReleaseCapture();
                },
            }
            // Hit-tested against the frame on screen now: the layout is held while a button is
            // down, so a repaint in between leaves the control where it was.
            let up = hit_at(lp);
            if let (Some(h), Some(press)) = (up, press.as_ref()) {
                if press.hit == Some(h) {
                    clicked(hwnd, h, press, real);
                } else if matches!(h, Hit::Yes | Hit::No) {
                    eprintln!("ignored an approval click that did not go down and up on the button");
                }
            }
            if !matches!(press.and_then(|p| p.hit), Some(Hit::Menu(MenuCmd::Quit))) {
                render(hwnd);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // Capture taken away (or released by us after the press was handled): no click.
            if lp.0 != hwnd.0 as isize {
                let had = PRESSED.with(|p| p.borrow_mut().take()).is_some();
                if with_win(|s| s.drag.is_some()).unwrap_or(false) {
                    finish_drag(hwnd, true);
                } else if had {
                    render(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let open = with_win(|s| s.view.panel == Panel::Menu).unwrap_or(false);
            set_panel(hwnd, if open { Panel::None } else { Panel::Menu });
            LRESULT(0)
        }
        WM_REFRESH => {
            render(hwnd);
            update_tray();
            LRESULT(0)
        }
        WM_SETTINGS => {
            let want = with_win(|s| s.settings.lock().unwrap_or_else(|e| e.into_inner()).want.take()).flatten();
            if let Some(section) = want {
                open_settings_here(section);
            }
            LRESULT(0)
        }
        crate::tray::WM_TRAY => {
            on_tray(hwnd, lp);
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_ESC => poll_esc(),
                TIMER_HOVER => hover_tick(hwnd),

                TIMER_ARM => {
                    timer(hwnd, TIMER_ARM, 0, false);
                    render(hwnd);
                }
                TIMER_ANIM | TIMER_CARD | TIMER_TICK => render(hwnd),
                TIMER_FULL => {
                    let now = full_screen_now();
                    if with_win(|s| std::mem::replace(&mut s.full_screen, now) != now).unwrap_or(false) {
                        render(hwnd);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            with_win(|s| {
                s.theme = system_theme();
                s.text.dark = s.theme.dark;
            });
            render(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            // Often sent from inside our own UpdateLayeredWindow: the new size is drawn on the
            // next turn of the message loop.
            with_win(|s| {
                s.settle.reset();
                s.refit = true;
            });
            // SAFETY: posting to our own window.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_REFRESH, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            with_win(|s| {
                if let Some(t) = s.tray.as_mut() {
                    t.remove();
                }
            });
            send(Ev::Quit);
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        m if m != 0 && with_win(|s| s.taskbar_created == m).unwrap_or(false) => {
            // Explorer restarted: the icon is added again.
            let st = with_ui(|u| u.clone()).unwrap_or_default();
            with_win(|s| {
                if let Some(t) = s.tray.as_mut() {
                    t.taskbar_created(&st);
                }
            });
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Esc pressed twice within 600 ms while anything runs cancels the agent task. Polled with
/// GetAsyncKeyState on a 25 ms timer that runs only then, so the key still reaches the focused
/// app as usual and nothing polls while idle.
fn poll_esc() {
    // SAFETY: reads global key state, no side effects.
    let down = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } as u16 & 0x8000 != 0;
    let fire = with_win(|s| {
        let pressed = down && !s.esc_down;
        s.esc_down = down;
        if !pressed {
            return false;
        }
        let now = Instant::now();
        let double = s.esc_last.is_some_and(|t| now.duration_since(t) <= ESC_WINDOW);
        s.esc_last = if double { None } else { Some(now) };
        double
    })
    .unwrap_or(false);
    if fire {
        send(Ev::Cancel);
    }
}

/// Renders [`ui::hover_sequence`] offscreen into `dir`: each frame on one backdrop the size of
/// the whole sequence, placed where the window would be on screen, so a button that holds still
/// sits on the same pixels in every file. A red ring marks the pointer; a contact sheet per set
/// stacks all frames with their names and two guide lines (mic left edge, menu right edge of the
/// first frame). Nothing is shown on screen. Returns the number of files.
#[cfg_attr(not(test), allow(dead_code))]
pub fn hover_shots(dir: &std::path::Path) -> Result<usize, String> {
    use crate::paint::{self, Canvas, Rgba};
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let write = |name: String, c: &Canvas, bg: Rgba| -> Result<(), String> {
        let path = dir.join(name);
        std::fs::write(&path, paint::png(c.w, c.h, &c.flatten_rgb(bg))).map_err(|e| format!("{}: {e}", path.display()))
    };
    let mut text = GdiText::new();
    let mut n = 0;
    let sets = [
        (Theme::dark(), "dark", 1.0f32, HAlign::Center, "center"),
        (Theme::light(), "light", 1.0, HAlign::Center, "center"),
        (Theme::dark(), "dark", 1.5, HAlign::Center, "center"),
        (Theme::dark(), "dark", 1.0, HAlign::Right, "right"),
    ];
    for (theme, tname, k, align, aname) in sets {
        text.dark = theme.dark;
        let bg = if theme.dark { Rgba::hex(0x30343C) } else { Rgba::hex(0xDCE0E6) };
        let seq = ui::hover_sequence(k, &theme, align, &mut text);
        let x0 = seq.iter().map(|s| s.origin.0).fold(f32::MAX, f32::min);
        let y0 = seq.iter().map(|s| s.origin.1).fold(f32::MAX, f32::min);
        let x1 = seq.iter().map(|s| s.origin.0 + s.frame.w).fold(f32::MIN, f32::max);
        let y1 = seq.iter().map(|s| s.origin.1 + s.frame.h).fold(f32::MIN, f32::max);
        let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let label_w = (200.0 * k) as usize;
        let mut sheet = Canvas::new(label_w + bw, bh * seq.len());
        let guides = seq.first().and_then(|s| {
            let mic = s.frame.rect_of(Hit::Mic)?;
            let more = s.frame.rect_of(Hit::More)?;
            Some([s.origin.0 + mic.x - x0, s.origin.0 + more.right() - x0])
        });
        let red = Rgba::hex(0xFF3B30);
        for (i, s) in seq.iter().enumerate() {
            let c = ui::paint(&s.frame, &mut text);
            let mut big = Canvas::new(bw, bh);
            let (ox, oy) = ((s.origin.0 - x0) as usize, (s.origin.1 - y0) as usize);
            for y in 0..c.h.min(bh.saturating_sub(oy)) {
                for x in 0..c.w.min(bw.saturating_sub(ox)) {
                    big.px[(y + oy) * bw + x + ox] = c.px[y * c.w + x];
                }
            }
            let p = (s.pointer.0 - x0, s.pointer.1 - y0);
            if p.0 >= 0.0 && p.1 >= 0.0 && p.0 < bw as f32 && p.1 < bh as f32 {
                big.ring(p, 6.0 * k, 1.5 * k, red);
                big.circle(p, 1.5 * k, red);
            }
            write(format!("{}-{tname}-{}-{aname}.png", s.name, (k * 100.0) as u32), &big, bg)?;
            n += 1;
            let top = i * bh;
            for y in 0..bh {
                for x in 0..bw {
                    sheet.px[(top + y) * sheet.w + label_w + x] = big.px[y * bw + x];
                }
            }
            if let Some(m) = ui::Text::mask(&mut text, s.name, 12.0 * k, false) {
                let col = if theme.dark { theme.text } else { theme.text2 };
                sheet.text(&m, 8.0 * k, top as f32 + (bh as f32 - m.h as f32) / 2.0, col, None);
            }
            sheet.fill(paint::Rect::new(0.0, top as f32, sheet.w as f32, 1.0), 0.0, theme.line.alpha(0.6));
        }
        if let Some(gx) = guides {
            for x in gx {
                sheet.fill(
                    paint::Rect::new(label_w as f32 + x, 0.0, 1.0, sheet.h as f32),
                    0.0,
                    theme.focus.alpha(0.5),
                );
            }
        }
        write(format!("sheet-{tname}-{}-{aname}.png", (k * 100.0) as u32), &sheet, bg)?;
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Offscreen only (GDI text into memory, PNG files); run with `--ignored`.
    #[test]
    #[ignore = "writes PNG files to E:\\tmp\\skyclimb-pill"]
    fn hover_shots_to_tmp() {
        let n = hover_shots(std::path::Path::new("E:\\tmp\\skyclimb-pill")).unwrap();
        assert!(n > 4);
    }

    fn mon() -> Mon {
        Mon {
            name: "\\\\.\\DISPLAY1".into(),
            rect: [0, 0, 2560, 1440],
            work: [0, 0, 2560, 1392],
            dpi: 144,
            primary: true,
        }
    }

    #[test]
    fn default_place_is_bottom_centre_above_the_taskbar() {
        let (x, y) = anchor_point(&BarPlace::default(), &mon());
        assert_eq!(x, 1280.0);
        assert_eq!(y, 1392.0 - 18.0);
    }

    #[test]
    fn drops_snap_to_near_spots_and_stay_where_left_otherwise() {
        let m = mon();
        // Near the top right corner.
        let p = drop_place(crate::paint::Rect::new(2200.0, 30.0, 300.0, 60.0), &m);
        assert_eq!((p.align, p.top, p.fx, p.fy), (HAlign::Right, true, 1.0, 0.0));
        // Bottom centre, a little off.
        let p = drop_place(crate::paint::Rect::new(1150.0, 1300.0, 300.0, 60.0), &m);
        assert_eq!((p.align, p.top, p.fx, p.fy), (HAlign::Center, false, 0.5, 1.0));
        // Middle left of the screen: left where it was.
        let p = drop_place(crate::paint::Rect::new(300.0, 500.0, 300.0, 60.0), &m);
        assert_eq!((p.align, p.top), (HAlign::Left, true));
        assert!(p.fx > 0.1 && p.fy > 0.3);
        let (x, y) = anchor_point(&p, &m);
        assert!((x - 300.0).abs() < 1.0 && (y - 500.0).abs() < 1.0);
    }

    #[test]
    fn anchors_stay_on_the_work_area() {
        let m = mon();
        for s in snap_spots(&m) {
            let (x, y) = anchor_point(&s, &m);
            assert!((0.0..=2560.0).contains(&x) && (0.0..=1392.0).contains(&y));
        }
    }
}
