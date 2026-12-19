//! Every `unsafe` call in the crate lives under this module. Functions here are thin: they take
//! and return plain Rust values and never panic on OS failure.

use crate::Hwnd;
use crate::event::InputEvent;
use crate::guard::{Snapshot, Target};
use crate::mouse::{MouseEnv, Point};
use std::mem::size_of;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, POINT, RECT};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
};
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW, WTSSessionInfoEx,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetThreadDesktop, GetUserObjectInformationW, HDESK,
    OpenInputDesktop, UOI_NAME,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, GetLastInputInfo, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    LASTINPUTINFO, MAPVK_VK_TO_VSC_EX, MOUSE_EVENT_FLAGS, MOUSEINPUT, MapVirtualKeyExW, SendInput, VIRTUAL_KEY, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GUITHREADINFO, GetAncestor, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindowRect,
    GetWindowThreadProcessId, IsWindow, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SetCursorPos, SetForegroundWindow, WindowFromPoint,
};

pub mod clip;
pub mod hotkey;
pub mod raw;
pub mod testwin;
pub mod timer;

pub(crate) fn hwnd(h: Hwnd) -> HWND {
    HWND(h as *mut _)
}

pub(crate) fn id(h: HWND) -> Hwnd {
    h.0 as Hwnd
}

fn last_error() -> String {
    windows::core::Error::from_thread().to_string()
}

/// Run `f` with this thread temporarily per-monitor DPI aware (v2), so coordinates are physical.
pub(crate) fn aware<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: the previous context is restored before returning.
    let old = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let r = f();
    if !old.0.is_null() {
        unsafe { SetThreadDpiAwarenessContext(old) };
    }
    r
}

/// Make the whole process per-monitor DPI aware (v2). Call once at startup of a binary; fails
/// harmlessly if the awareness was already set by a manifest or an earlier call.
pub fn set_process_dpi_aware() -> bool {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() }
}

fn to_input(e: &InputEvent) -> INPUT {
    match *e {
        InputEvent::Keyboard { vk, scan, flags, extra } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: extra,
                },
            },
        },
        InputEvent::Mouse {
            dx,
            dy,
            data,
            flags,
            extra,
        } => INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: MOUSE_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: extra,
                },
            },
        },
    }
}

/// SendInput. Returns events inserted and, when fewer than requested, the thread's last error
/// (UIPI blocking reports no error at all, which is why callers compare counts).
pub fn send_input(events: &[InputEvent]) -> (usize, Option<String>) {
    if events.is_empty() {
        return (0, None);
    }
    let inputs: Vec<INPUT> = events.iter().map(to_input).collect();
    let n = aware(|| unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) }) as usize;
    if n < inputs.len() {
        let e = last_error();
        (
            n,
            Some(if e.is_empty() {
                "SendInput inserted fewer events than requested".into()
            } else {
                e
            }),
        )
    } else {
        (n, None)
    }
}

fn desktop_name(d: HDESK) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut need = 0u32;
    unsafe {
        GetUserObjectInformationW(
            HANDLE(d.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 2) as u32,
            Some(&mut need),
        )
        .ok()?;
    }
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// Whether this session is locked (WTSSessionInfoEx). None when the query fails. On Windows 11 the
/// input desktop can still be reported as "Default" while the lock screen is up, so this is
/// checked separately.
pub fn session_locked() -> Option<bool> {
    unsafe {
        let mut buf = windows::core::PWSTR::null();
        let mut len = 0u32;
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf,
            &mut len,
        )
        .ok()?;
        if buf.is_null() {
            return None;
        }
        let r = if len as usize >= size_of::<WTSINFOEXW>() {
            let info = &*(buf.0 as *const WTSINFOEXW);
            if info.Level == 1 {
                // WTS_SESSIONSTATE_LOCK = 0, WTS_SESSIONSTATE_UNLOCK = 1, UNKNOWN = -1
                match info.Data.WTSInfoExLevel1.SessionFlags {
                    0 => Some(true),
                    1 => Some(false),
                    _ => None,
                }
            } else {
                None
            }
        } else {
            None
        };
        WTSFreeMemory(buf.0.cast());
        r
    }
}

/// True when this thread's desktop is the one receiving input and the session is not locked
/// (false on the secure desktop: UAC consent, the lock screen, ctrl+alt+del, or a different
/// desktop switched in by another tool).
pub fn input_desktop_ok() -> bool {
    if session_locked() == Some(true) {
        return false;
    }
    unsafe {
        let Ok(input) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS.0)) else {
            return false;
        };
        let input_name = desktop_name(input);
        let _ = CloseDesktop(input);
        let ours = GetThreadDesktop(GetCurrentThreadId()).ok().and_then(desktop_name);
        input_name.is_some() && input_name == ours
    }
}

/// Name of the input desktop if this process can open it, else the error text.
pub fn input_desktop_name() -> Result<String, String> {
    unsafe {
        let d =
            OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS.0)).map_err(|e| e.to_string())?;
        let n = desktop_name(d);
        let _ = CloseDesktop(d);
        n.ok_or_else(last_error)
    }
}

pub fn foreground() -> Option<Hwnd> {
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(fg, GA_ROOT) };
    Some(id(if root.0.is_null() { fg } else { root }))
}

pub fn window_thread_pid(h: Hwnd) -> (u32, u32) {
    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(hwnd(h), Some(&mut pid)) };
    (tid, pid)
}

/// Keyboard focus and active window of the thread that owns `window`.
pub fn gui_focus(window: Hwnd) -> Option<Hwnd> {
    let (tid, _) = window_thread_pid(window);
    if tid == 0 {
        return None;
    }
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(tid, &mut info).ok()? };
    (!info.hwndFocus.0.is_null()).then(|| id(info.hwndFocus))
}

fn token_integrity(token: HANDLE) -> Option<u32> {
    unsafe {
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        GetTokenInformation(token, TokenIntegrityLevel, Some(buf.as_mut_ptr().cast()), len, &mut len).ok()?;
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        let count = GetSidSubAuthorityCount(sid);
        if count.is_null() || *count == 0 {
            return None;
        }
        let rid = GetSidSubAuthority(sid, (*count - 1) as u32);
        (!rid.is_null()).then(|| *rid)
    }
}

/// Mandatory integrity RID of a process (0x1000 low, 0x2000 medium, 0x3000 high, 0x4000 system).
/// None when the process cannot be opened or its token cannot be queried, which from a medium
/// integrity caller usually means the process is elevated or protected.
pub fn process_integrity(pid: u32) -> Option<u32> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut tok = HANDLE::default();
        let ok = OpenProcessToken(p, TOKEN_QUERY, &mut tok).is_ok();
        let _ = CloseHandle(p);
        if !ok {
            return None;
        }
        let r = token_integrity(tok);
        let _ = CloseHandle(tok);
        r
    }
}

pub fn own_integrity() -> u32 {
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return 0x2000;
        }
        let r = token_integrity(tok).unwrap_or(0x2000);
        let _ = CloseHandle(tok);
        r
    }
}

pub fn key_down(vk: u16) -> bool {
    (unsafe { GetAsyncKeyState(vk as i32) } as u16) & 0x8000 != 0
}

/// Every virtual key (1..=254) whose async state reports down, skipping mouse buttons.
pub fn keys_down() -> Vec<u16> {
    (1u16..=254)
        .filter(|vk| !matches!(vk, 0x01 | 0x02 | 0x04 | 0x05 | 0x06) && key_down(*vk))
        .collect()
}

/// Mouse buttons (VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1/2) reported down.
pub fn buttons_down() -> Vec<u16> {
    [0x01u16, 0x02, 0x04, 0x05, 0x06].into_iter().filter(|vk| key_down(*vk)).collect()
}

const MODIFIER_VKS: [u16; 10] = [0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4];

pub fn snapshot(target: &Target, point: Option<Point>) -> Snapshot {
    let input_desktop = input_desktop_ok();
    let fg = foreground();
    let focus = match target {
        Target::Focus { window, .. } if Some(*window) == fg => gui_focus(*window),
        _ => fg.and_then(gui_focus),
    };
    let foreground_integrity = fg.and_then(|w| {
        let (_, pid) = window_thread_pid(w);
        if pid == std::process::id() {
            Some(own_integrity())
        } else {
            process_integrity(pid)
        }
    });
    let mut mods: Vec<u16> = MODIFIER_VKS.iter().copied().filter(|v| key_down(*v)).collect();
    if key_down(0xA5) {
        mods.push(0xA5);
    }
    Snapshot {
        input_desktop,
        foreground: fg,
        focus,
        foreground_integrity,
        own_integrity: own_integrity(),
        foreign_modifiers: mods,
        point_owner: point.and_then(root_at),
    }
}

/// Root window under a physical point.
pub fn root_at(p: Point) -> Option<Hwnd> {
    aware(|| unsafe {
        let w = WindowFromPoint(POINT { x: p.x, y: p.y });
        if w.0.is_null() {
            return None;
        }
        let r = GetAncestor(w, GA_ROOT);
        Some(id(if r.0.is_null() { w } else { r }))
    })
}

pub fn mouse_env() -> MouseEnv {
    aware(|| unsafe {
        MouseEnv {
            left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            swapped: GetSystemMetrics(SM_SWAPBUTTON) != 0,
        }
    })
}

pub fn cursor_pos() -> Option<Point> {
    aware(|| {
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p).ok()? };
        Some(Point::new(p.x, p.y))
    })
}

pub fn set_cursor_pos(p: Point) -> bool {
    aware(|| unsafe { SetCursorPos(p.x, p.y).is_ok() })
}

/// Window rectangle in physical pixels.
pub fn window_rect(h: Hwnd) -> Option<(i32, i32, i32, i32)> {
    aware(|| {
        let mut r = RECT::default();
        unsafe { GetWindowRect(hwnd(h), &mut r).ok()? };
        Some((r.left, r.top, r.right, r.bottom))
    })
}

pub fn is_window(h: Hwnd) -> bool {
    h != 0 && unsafe { IsWindow(Some(hwnd(h))).as_bool() }
}

/// Plain SetForegroundWindow, no input tricks. Windows may refuse; the result says whether the
/// window is foreground afterwards.
pub fn try_set_foreground(h: Hwnd) -> bool {
    unsafe {
        let _ = SetForegroundWindow(hwnd(h));
    }
    foreground() == Some(h)
}

/// Keyboard layout of the foreground window's thread (falls back to this thread's).
pub fn foreground_layout() -> isize {
    unsafe {
        let fg = GetForegroundWindow();
        let tid = if fg.0.is_null() { 0 } else { GetWindowThreadProcessId(fg, None) };
        GetKeyboardLayout(tid).0 as isize
    }
}

pub fn vk_key_scan(unit: u16, hkl: isize) -> Option<(u16, u8)> {
    let r = unsafe { VkKeyScanExW(unit, HKL(hkl as *mut _)) };
    if r == -1 {
        return None;
    }
    let r = r as u16;
    Some((r & 0xFF, (r >> 8) as u8))
}

pub fn scan_for_vk(vk: u16, hkl: isize) -> u16 {
    (unsafe { MapVirtualKeyExW(vk as u32, MAPVK_VK_TO_VSC_EX, Some(HKL(hkl as *mut _))) }) as u16
}

/// Milliseconds since the last input of any kind according to GetLastInputInfo. This includes
/// injected input (ours and other tools'), so it cannot tell the user apart from us.
pub fn system_idle_ms() -> Option<u32> {
    let mut li = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe {
        if !GetLastInputInfo(&mut li).as_bool() {
            return None;
        }
        Some(GetTickCount().wrapping_sub(li.dwTime))
    }
}

static ON_EXIT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

unsafe extern "system" fn on_console(_kind: u32) -> windows::core::BOOL {
    if let Some(f) = ON_EXIT.get() {
        f();
    }
    // Not handled here: the default handler still ends the process.
    windows::core::BOOL(0)
}

/// Runs `f` when the console is closed or interrupted (Ctrl+C, Ctrl+Break, close, log off, shutdown).
pub fn on_console_exit(f: fn()) {
    if ON_EXIT.set(f).is_ok() {
        unsafe {
            let _ = windows::Win32::System::Console::SetConsoleCtrlHandler(Some(on_console), true);
        }
    }
}
