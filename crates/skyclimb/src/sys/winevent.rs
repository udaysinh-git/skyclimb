//! A wake-up signal for the guide: an out-of-context WinEvent hook on one process counts focus, show,
//! hide, state, value, selection and invoke events, so the guide reads the window as soon as something
//! changes instead of on its next tick. Only the count is kept; nothing about the events is stored.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::thread;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_QUIT,
};

/// Events since start, across hooks (the guide compares before and after).
static COUNT: AtomicU64 = AtomicU64::new(0);

const EVENT_OBJECT_CREATE: u32 = 0x8000;
const EVENT_OBJECT_VALUECHANGE: u32 = 0x800E;
const EVENT_OBJECT_INVOKED: u32 = 0x8013;

extern "system" fn on_event(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    COUNT.fetch_add(1, Ordering::Relaxed);
}

pub fn count() -> u64 {
    COUNT.load(Ordering::Relaxed)
}

/// The hook's thread; dropping it removes the hook.
pub struct Watch {
    thread: u32,
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, Default::default(), Default::default());
        }
    }
}

/// Hooks object events of process `pid` (create through invoked, which covers show, hide, focus,
/// selection, state and value changes). None when the hook cannot be set; the guide then polls.
pub fn watch(pid: u32) -> Option<Watch> {
    let (tx, rx) = channel::<Option<u32>>();
    thread::Builder::new()
        .name("skyclimb-winevent".into())
        .spawn(move || unsafe {
            let h = SetWinEventHook(
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_INVOKED.max(EVENT_OBJECT_VALUECHANGE),
                None,
                Some(on_event),
                pid,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            if h.is_invalid() {
                let _ = tx.send(None);
                return;
            }
            let _ = tx.send(Some(windows::Win32::System::Threading::GetCurrentThreadId()));
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnhookWinEvent(h);
        })
        .ok()?;
    let thread = rx.recv().ok()??;
    Some(Watch { thread })
}
