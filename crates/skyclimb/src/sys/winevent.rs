//! Out-of-context WinEvent hooks.
//!
//! `watch`: a wake-up signal for the guide. A hook on one process counts focus, show, hide, state,
//! value, selection, invoke, location and scroll events, so the guide reads the window as soon as
//! something changes (or scrolls) instead of on its next tick. Only the count is kept; nothing about
//! the events is stored.
//!
//! `Hooks`: what the marks follow. One thread holds a hook on the foreground change (all processes)
//! and, for each process that has a window with marks, hooks on that process's window events (move,
//! minimise, scroll, destroy, show, hide, reorder, focus, selection, state, location, name and value).
//! Each event goes to the marks tracker as an event id, a window and an object id; nothing else about
//! it is kept. The process hooks are added and removed as marks come and go, and all of them go
//! with the thread when the last mark does. Value and selection events in a window with picture
//! marks are checked through MSAA for an address bar or a page tab (a navigation or a tab switch).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{AccessibleObjectFromEvent, HWINEVENTHOOK, IAccessible, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP,
    WM_QUIT,
};

use crate::marks::bind;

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
/// selection, state, location and value changes) and its scroll events. None when the hook cannot be
/// set; the guide then polls.
pub fn watch(pid: u32) -> Option<Watch> {
    let (tx, rx) = channel::<Option<u32>>();
    thread::Builder::new()
        .name("skyclimb-winevent".into())
        .spawn(move || unsafe {
            let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            let h = SetWinEventHook(
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_INVOKED.max(EVENT_OBJECT_VALUECHANGE),
                None,
                Some(on_event),
                pid,
                0,
                flags,
            );
            if h.is_invalid() {
                let _ = tx.send(None);
                return;
            }
            // Scrolling: a guide's marks follow the content.
            let s = SetWinEventHook(
                bind::EVENT_SYSTEM_SCROLLINGSTART,
                bind::EVENT_SYSTEM_SCROLLINGEND,
                None,
                Some(on_event),
                pid,
                0,
                flags,
            );
            let _ = tx.send(Some(windows::Win32::System::Threading::GetCurrentThreadId()));
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnhookWinEvent(h);
            if !s.is_invalid() {
                let _ = UnhookWinEvent(s);
            }
        })
        .ok()?;
    let thread = rx.recv().ok()??;
    Some(Watch { thread })
}

/// The window (child or top-level) under a physical screen point, 0 when none (read only).
pub fn window_at(x: i32, y: i32) -> isize {
    unsafe { windows::Win32::UI::WindowsAndMessaging::WindowFromPhysicalPoint(windows::Win32::Foundation::POINT { x, y }).0 as isize }
}

/// Asks the live bind check's own test window to retitle itself (its "page change"): adds " (page
/// 2)" to its title, or takes it off. The window sets its own title, as a browser does on a new
/// page, so the name change event comes from its process. Never used on anyone else's window.
#[allow(dead_code)]
pub fn retitle_test_window(h: isize, page2: bool) -> bool {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW};
    let mut out = 0usize;
    unsafe {
        SendMessageTimeoutW(
            HWND(h as *mut core::ffi::c_void),
            crate::sys::testwin::WM_RETITLE,
            WPARAM(page2 as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut out),
        )
        .0 != 0
    }
}

/// One window event for the marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Raw {
    pub event: u32,
    pub hwnd: isize,
    pub obj: i32,
    /// The object is an address bar or a page tab (checked only in windows with picture marks).
    pub page: bool,
}

/// What the marks tracker waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Msg {
    Event(Raw),
    /// Marks were added or removed: subscriptions and deadlines change.
    Wake,
    /// The agent finished an action: read the marked elements again.
    Acted,
}

/// Asks the hook thread to bring its process hooks up to date.
const WM_SYNC: u32 = WM_APP + 0x51;

#[derive(Default)]
struct Want {
    pids: Vec<u32>,
    /// Windows whose value and selection events are checked for an address bar or a tab.
    page_roots: Vec<isize>,
    /// Processes whose hooks could not be set (the tracker polls their windows).
    failed: Vec<u32>,
    /// Processes hooked now.
    hooked: Vec<u32>,
    /// Page roots the callback checks now.
    roots_now: Vec<isize>,
}

thread_local! {
    /// The hook thread's sender and page roots, for the callback (out-of-context callbacks run on the
    /// thread that set the hook).
    static SINK: RefCell<Option<(Sender<Msg>, Vec<isize>)>> = const { RefCell::new(None) };
}

/// The marks' hooks. Dropping it unhooks everything and ends the thread.
pub struct Hooks {
    thread: u32,
    want: Arc<Mutex<Want>>,
}

impl Drop for Hooks {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, Default::default(), Default::default());
        }
    }
}

/// An address bar or a page tab, by its MSAA role and name.
fn is_page_object(hwnd: HWND, obj: i32, child: i32, event: u32) -> bool {
    const ROLE_SYSTEM_TEXT: i32 = 42;
    const ROLE_SYSTEM_PAGETAB: i32 = 37;
    let mut acc: Option<IAccessible> = None;
    let mut var = windows::Win32::System::Variant::VARIANT::default();
    unsafe {
        if AccessibleObjectFromEvent(hwnd, obj as u32, child as u32, &mut acc, &mut var).is_err() {
            return false;
        }
        let Some(acc) = acc else { return false };
        let role = match acc.get_accRole(&var) {
            Ok(v) => {
                let a = &v.Anonymous.Anonymous;
                if a.vt == windows::Win32::System::Variant::VT_I4 {
                    a.Anonymous.lVal
                } else {
                    0
                }
            }
            Err(_) => 0,
        };
        if event == bind::EVENT_OBJECT_SELECTION {
            return role == ROLE_SYSTEM_PAGETAB;
        }
        if role != ROLE_SYSTEM_TEXT {
            return false;
        }
        let name = acc
            .get_accName(&var)
            .map(|b| String::from_utf16_lossy(&b).to_lowercase())
            .unwrap_or_default();
        name.contains("address") || name.contains("url") || name.contains("location")
    }
}

extern "system" fn on_mark_event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, obj: i32, child: i32, _: u32, _: u32) {
    // Caret and pointer moves are most of the traffic and never matter here.
    if obj == bind::OBJID_CARET || obj == bind::OBJID_CURSOR {
        return;
    }
    let h = hwnd.0 as isize;
    SINK.with(|s| {
        let s = s.borrow();
        let Some((tx, roots)) = s.as_ref() else { return };
        let mut page = false;
        if (event == bind::EVENT_OBJECT_VALUECHANGE || event == bind::EVENT_OBJECT_SELECTION)
            && obj == bind::OBJID_CLIENT
            && h != 0
            && roots.contains(&crate::sys::win32::root_of(h))
        {
            page = is_page_object(hwnd, obj, child, event);
        }
        let _ = tx.send(Msg::Event(Raw { event, hwnd: h, obj, page }));
    });
}

/// Hooks for process `pid`: its system events from move/size end to minimise end, and its object
/// events from destroy to value change.
unsafe fn hook_pid(pid: u32) -> Option<[HWINEVENTHOOK; 2]> {
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    unsafe {
        let a = SetWinEventHook(
            bind::EVENT_SYSTEM_MOVESIZEEND,
            bind::EVENT_SYSTEM_MINIMIZEEND,
            None,
            Some(on_mark_event),
            pid,
            0,
            flags,
        );
        let b = SetWinEventHook(
            bind::EVENT_OBJECT_DESTROY,
            bind::EVENT_OBJECT_VALUECHANGE,
            None,
            Some(on_mark_event),
            pid,
            0,
            flags,
        );
        if a.is_invalid() || b.is_invalid() {
            for x in [a, b] {
                if !x.is_invalid() {
                    let _ = UnhookWinEvent(x);
                }
            }
            return None;
        }
        Some([a, b])
    }
}

impl Hooks {
    /// The hook thread with the foreground hook. None when it cannot be set (the tracker then polls).
    pub fn start(tx: Sender<Msg>) -> Option<Hooks> {
        let want: Arc<Mutex<Want>> = Arc::default();
        let w2 = want.clone();
        let (ready_tx, ready_rx) = channel::<Option<u32>>();
        thread::Builder::new()
            .name("skyclimb-markhooks".into())
            .spawn(move || unsafe {
                // MSAA calls for the address bar check.
                let com = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED).is_ok();
                SINK.with(|s| *s.borrow_mut() = Some((tx, Vec::new())));
                let fg = SetWinEventHook(
                    bind::EVENT_SYSTEM_FOREGROUND,
                    bind::EVENT_SYSTEM_FOREGROUND,
                    None,
                    Some(on_mark_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                if fg.is_invalid() {
                    let _ = ready_tx.send(None);
                } else {
                    let _ = ready_tx.send(Some(windows::Win32::System::Threading::GetCurrentThreadId()));
                    let mut hooked: HashMap<u32, [HWINEVENTHOOK; 2]> = HashMap::new();
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        if msg.hwnd.0.is_null() && msg.message == WM_SYNC {
                            sync(&w2, &mut hooked);
                            continue;
                        }
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    for hs in hooked.into_values() {
                        for x in hs {
                            let _ = UnhookWinEvent(x);
                        }
                    }
                    let _ = UnhookWinEvent(fg);
                    if let Ok(mut w) = w2.lock() {
                        w.hooked.clear();
                    }
                }
                SINK.with(|s| *s.borrow_mut() = None);
                if com {
                    windows::Win32::System::Com::CoUninitialize();
                }
            })
            .ok()?;
        let thread = ready_rx.recv().ok()??;
        Some(Hooks { thread, want })
    }

    /// Hooks exactly these processes, and checks value and selection events in `page_roots`.
    pub fn set(&self, pids: Vec<u32>, page_roots: Vec<isize>) {
        if let Ok(mut w) = self.want.lock() {
            // Done already (asked again when a sync message was lost to a modal loop).
            let mut done: Vec<u32> = w.hooked.iter().chain(&w.failed).copied().collect();
            done.sort_unstable();
            if w.pids == pids && w.page_roots == page_roots && done == pids && w.roots_now == page_roots {
                return;
            }
            w.pids = pids;
            w.page_roots = page_roots;
        }
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_SYNC, Default::default(), Default::default());
        }
    }

    /// Processes whose hooks could not be set.
    pub fn failed(&self) -> Vec<u32> {
        self.want.lock().map(|w| w.failed.clone()).unwrap_or_default()
    }

    /// Processes hooked now.
    #[cfg(test)]
    pub fn hooked(&self) -> Vec<u32> {
        self.want.lock().map(|w| w.hooked.clone()).unwrap_or_default()
    }
}

/// On the hook thread: brings the process hooks to what is wanted.
fn sync(want: &Mutex<Want>, hooked: &mut HashMap<u32, [HWINEVENTHOOK; 2]>) {
    let Ok(mut w) = want.lock() else { return };
    let have: Vec<u32> = {
        let mut v: Vec<u32> = hooked.keys().copied().collect();
        v.sort_unstable();
        v
    };
    let (add, drop) = bind::diff(&have, &w.pids);
    for p in drop {
        if let Some(hs) = hooked.remove(&p) {
            for x in hs {
                unsafe {
                    let _ = UnhookWinEvent(x);
                }
            }
        }
    }
    let pids = w.pids.clone();
    w.failed.retain(|p| pids.contains(p));
    for p in add {
        match unsafe { hook_pid(p) } {
            Some(hs) => {
                hooked.insert(p, hs);
                w.failed.retain(|x| *x != p);
            }
            None if !w.failed.contains(&p) => w.failed.push(p),
            None => {}
        }
    }
    let mut now: Vec<u32> = hooked.keys().copied().collect();
    now.sort_unstable();
    w.hooked = now;
    let roots = w.page_roots.clone();
    w.roots_now = roots.clone();
    SINK.with(|s| {
        if let Some((_, r)) = s.borrow_mut().as_mut() {
            *r = roots;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for(h: &Hooks, want: &[u32]) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(2) {
            if h.hooked() == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// Hooks this test process only (its own events are skipped, so nothing arrives), then drops the
    /// subscription. No window is opened and nothing takes focus.
    #[test]
    fn hooks_follow_the_wanted_processes_and_go_with_the_last() {
        let (tx, _rx) = channel();
        let Some(h) = Hooks::start(tx) else {
            println!("no foreground hook in this session; skipped");
            return;
        };
        let me = std::process::id();
        h.set(vec![me], Vec::new());
        assert!(wait_for(&h, &[me]), "hooked {:?}", h.hooked());
        h.set(Vec::new(), Vec::new());
        assert!(wait_for(&h, &[]), "left {:?}", h.hooked());
        assert!(h.failed().is_empty());
        drop(h);
    }
}
