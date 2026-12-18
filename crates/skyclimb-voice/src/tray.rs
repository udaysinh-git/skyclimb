//! The notification area icon (UI spec 10). It lives on the pop-up's window and thread.
//!
//! - The icon shows the microphone state: listening, asleep, mic off, working, needs you,
//!   stopped (the Say-point tray icons in `assets/icon/tray`, dark or light by taskbar theme).
//! - Left click shows or hides the bar. Double click opens Settings. Right click shows the bar
//!   with its menu open: that menu is hand-painted, so Resume and the other guarded items keep
//!   their real-input and arming rules. Approve and deny are never offered here.
//! - The icon is added again when Explorer restarts (`TaskbarCreated`).

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, DestroyIcon, HICON, LR_DEFAULTCOLOR};

use crate::ui::{Listen, UiState};

/// The callback message the shell sends for the icon.
pub const WM_TRAY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 3;
const ID: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayState {
    Listening,
    Asleep,
    MicOff,
    Working,
    NeedsYou,
    Stopped,
}

impl TrayState {
    pub fn of(st: &UiState) -> TrayState {
        if st.stopped.is_some() {
            TrayState::Stopped
        } else if st.approval.is_some() || st.error.is_some() {
            TrayState::NeedsYou
        } else if st.listen == Listen::MicOff {
            TrayState::MicOff
        } else if st.busy {
            TrayState::Working
        } else if st.listen == Listen::Asleep {
            TrayState::Asleep
        } else {
            TrayState::Listening
        }
    }

    fn word(self) -> &'static str {
        match self {
            TrayState::Listening => "Listening",
            TrayState::Asleep => "Asleep",
            TrayState::MicOff => "Mic off",
            TrayState::Working => "Working",
            TrayState::NeedsYou => "Needs you",
            TrayState::Stopped => "Stopped",
        }
    }

    fn icon(self, light: bool) -> &'static [u8] {
        macro_rules! ico {
            ($n:literal) => {
                include_bytes!(concat!("../../../assets/icon/tray/tray-", $n, ".ico")).as_slice()
            };
        }
        match (self, light) {
            (TrayState::Listening, false) => ico!("listening-dark"),
            (TrayState::Listening, true) => ico!("listening-light"),
            (TrayState::Asleep, false) => ico!("asleep-dark"),
            (TrayState::Asleep, true) => ico!("asleep-light"),
            (TrayState::MicOff, false) => ico!("mic-off-dark"),
            (TrayState::MicOff, true) => ico!("mic-off-light"),
            (TrayState::Working, false) => ico!("working-dark"),
            (TrayState::Working, true) => ico!("working-light"),
            (TrayState::NeedsYou, false) => ico!("needs-you-dark"),
            (TrayState::NeedsYou, true) => ico!("needs-you-light"),
            (TrayState::Stopped, false) => ico!("stopped-dark"),
            (TrayState::Stopped, true) => ico!("stopped-light"),
        }
    }
}

/// The tooltip: "skyclimb: Listening (Headset Mic) \u{b7} Act".
pub fn tooltip(st: &UiState) -> String {
    let mut t = format!("skyclimb: {}", TrayState::of(st).word());
    if !st.mic_name.is_empty() && st.listen != Listen::MicOff {
        t.push_str(&format!(" ({})", st.mic_name));
    }
    t.push_str(if st.guide { " \u{b7} Guide" } else { " \u{b7} Act" });
    t
}

/// One frame of an .ico file as an icon of `px` pixels (the nearest frame at least that big).
fn load(ico: &[u8], px: i32) -> Option<HICON> {
    let u16_at = |i: usize| ico.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |i: usize| ico.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let count = u16_at(4)? as usize;
    let mut best: Option<(i32, usize, usize)> = None;
    for n in 0..count {
        let e = 6 + n * 16;
        let w = match *ico.get(e)? {
            0 => 256,
            w => w as i32,
        };
        let (size, at) = (u32_at(e + 8)? as usize, u32_at(e + 12)? as usize);
        let score = if w >= px { w - px } else { 1000 + px - w };
        if best.is_none_or(|(s, _, _)| score < s) {
            best = Some((score, at, size));
        }
    }
    let (_, at, size) = best?;
    let bytes = ico.get(at..at.checked_add(size)?)?;
    // SAFETY: the bytes are one icon image (PNG or DIB) from our own embedded file.
    unsafe { CreateIconFromResourceEx(bytes, true, 0x0003_0000, px, px, LR_DEFAULTCOLOR) }.ok()
}

/// The taskbar is light (SystemUsesLightTheme = 1).
fn light_taskbar() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut v: u32 = 0;
    let mut n = 4u32;
    // SAFETY: reads one DWORD into a local.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            windows::core::w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut v as *mut u32).cast()),
            Some(&mut n),
        )
    }
    .is_ok();
    ok && v == 1
}

fn small_icon_px(hwnd: HWND) -> i32 {
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::SM_CXSMICON;
    // SAFETY: plain queries about our own window.
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96);
        GetSystemMetricsForDpi(SM_CXSMICON, dpi).max(16)
    }
}

pub struct Tray {
    hwnd: HWND,
    shown: Option<(TrayState, bool, String)>,
    icon: Option<HICON>,
    added: bool,
}

impl Tray {
    pub fn new(hwnd: HWND) -> Tray {
        Tray {
            hwnd,
            shown: None,
            icon: None,
            added: false,
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ID,
            ..Default::default()
        }
    }

    /// Shows `st` on the icon; adds the icon the first time (and after Explorer restarts).
    pub fn update(&mut self, st: &UiState) {
        let state = TrayState::of(st);
        let light = light_taskbar();
        let tip = tooltip(st);
        if self.added && self.shown.as_ref() == Some(&(state, light, tip.clone())) {
            return;
        }
        let Some(icon) = load(state.icon(light), small_icon_px(self.hwnd)) else {
            return;
        };
        let mut d = self.data();
        d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        d.uCallbackMessage = WM_TRAY;
        d.hIcon = icon;
        let wide: Vec<u16> = tip.encode_utf16().take(d.szTip.len() - 1).collect();
        d.szTip[..wide.len()].copy_from_slice(&wide);
        // SAFETY: the data names our own window and icon; the shell copies what it needs.
        let ok = unsafe {
            if self.added {
                Shell_NotifyIconW(NIM_MODIFY, &d).as_bool()
            } else {
                let ok = Shell_NotifyIconW(NIM_ADD, &d).as_bool();
                if ok {
                    d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                    let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
                }
                ok
            }
        };
        if let Some(old) = self.icon.replace(icon) {
            // SAFETY: an icon we created and no longer show.
            unsafe {
                let _ = DestroyIcon(old);
            }
        }
        self.added = ok;
        self.shown = ok.then_some((state, light, tip));
    }

    /// Explorer restarted: the icon is gone and is added again on the next update.
    pub fn taskbar_created(&mut self, st: &UiState) {
        self.added = false;
        self.shown = None;
        self.update(st);
    }

    pub fn remove(&mut self) {
        if self.added {
            let d = self.data();
            // SAFETY: removes our own icon.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &d);
            }
            self.added = false;
        }
        if let Some(i) = self.icon.take() {
            // SAFETY: an icon we created.
            unsafe {
                let _ = DestroyIcon(i);
            }
        }
    }
}

/// The `TaskbarCreated` message id.
pub fn taskbar_created_msg() -> u32 {
    // SAFETY: registers (or looks up) a named message.
    unsafe { windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(windows::core::w!("TaskbarCreated")) }
}

/// V-8: the pointer is on our icon now. A tray callback carries no input source (Explorer posts
/// it), so for anything beyond showing or hiding the bar the pointer must be where the icon is:
/// a message posted by another program with the pointer elsewhere does nothing.
pub fn pointer_on_icon(hwnd: HWND) -> bool {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect};
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let id = NOTIFYICONIDENTIFIER {
        cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: ID,
        ..Default::default()
    };
    let mut p = POINT::default();
    // SAFETY: plain structs that outlive the calls.
    let (Ok(r), true) = (unsafe { Shell_NotifyIconGetRect(&id) }, unsafe { GetCursorPos(&mut p) }.is_ok()) else {
        return false;
    };
    // A few pixels of slack: the click lands on the button around the icon.
    p.x >= r.left - 8 && p.x < r.right + 8 && p.y >= r.top - 8 && p.y < r.bottom + 8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_and_tooltip() {
        let mut st = UiState {
            listen: Listen::Listening,
            mic_name: "Headset Mic".into(),
            ..Default::default()
        };
        assert_eq!(TrayState::of(&st), TrayState::Listening);
        assert_eq!(tooltip(&st), "skyclimb: Listening (Headset Mic) \u{b7} Act");
        st.busy = true;
        assert_eq!(TrayState::of(&st), TrayState::Working);
        st.approval = Some("Send?".into());
        assert_eq!(TrayState::of(&st), TrayState::NeedsYou);
        st.stopped = Some(3);
        assert_eq!(TrayState::of(&st), TrayState::Stopped);
    }

    #[test]
    fn every_icon_has_frames() {
        for s in [
            TrayState::Listening,
            TrayState::Asleep,
            TrayState::MicOff,
            TrayState::Working,
            TrayState::NeedsYou,
            TrayState::Stopped,
        ] {
            for light in [false, true] {
                let ico = s.icon(light);
                assert_eq!(&ico[..4], &[0, 0, 1, 0]);
                assert!(u16::from_le_bytes([ico[4], ico[5]]) >= 1);
            }
        }
    }
}
