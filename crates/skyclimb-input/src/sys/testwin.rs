//! A private test window: a multiline EDIT, a button and a drag source and drop target. Live
//! tests inject only while this window is the foreground window with focus in its edit control.

use super::{gui_focus, hwnd, id, try_set_foreground, window_rect};
use crate::Hwnd;
use crate::mouse::Point;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_BTNSHADOW, COLOR_WINDOW, GetSysColorBrush, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, HMENU, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, SMTO_ABORTIFHUNG, SW_SHOW, SendMessageTimeoutW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_CAPTURECHANGED, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_GETTEXT, WM_GETTEXTLENGTH, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_SETTEXT, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_TOPMOST, WS_MINIMIZEBOX, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
    WindowFromPoint,
};
use windows::core::{HSTRING, w};

const ID_EDIT: usize = 101;
const ID_BUTTON: usize = 102;
const ID_SOURCE: usize = 103;
const ID_TARGET: usize = 104;
const WM_APP_FOCUS: u32 = WM_APP + 1;
const EM_GETSEL: u32 = 0xB0;
const EM_SETSEL: u32 = 0xB1;
const EM_SETLIMITTEXT: u32 = 0xC5;

static CLICKS: AtomicU32 = AtomicU32::new(0);
static DROPS: AtomicU32 = AtomicU32::new(0);
static DRAG_MOVES: AtomicU32 = AtomicU32::new(0);
static DRAGGING: AtomicBool = AtomicBool::new(false);
static SOURCE: AtomicIsize = AtomicIsize::new(0);
static TARGET: AtomicIsize = AtomicIsize::new(0);
static EDIT: AtomicIsize = AtomicIsize::new(0);

pub struct TestWindow {
    pub hwnd: Hwnd,
    pub edit: Hwnd,
    pub button: Hwnd,
    pub source: Hwnd,
    pub target: Hwnd,
    join: Option<JoinHandle<()>>,
}

unsafe extern "system" fn main_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND if (w.0 & 0xFFFF) == ID_BUTTON && (w.0 >> 16) & 0xFFFF == 0 => {
            CLICKS.fetch_add(1, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_APP_FOCUS => {
            let _ = unsafe { SetFocus(Some(hwnd(EDIT.load(Ordering::SeqCst)))) };
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(h) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, msg, w, l) },
    }
}

unsafe extern "system" fn pad_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let is_source = id(h) == SOURCE.load(Ordering::SeqCst);
    match msg {
        WM_LBUTTONDOWN if is_source => {
            DRAG_MOVES.store(0, Ordering::SeqCst);
            DRAGGING.store(true, Ordering::SeqCst);
            unsafe { SetCapture(h) };
            LRESULT(0)
        }
        WM_MOUSEMOVE if DRAGGING.load(Ordering::SeqCst) => {
            DRAG_MOVES.fetch_add(1, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_LBUTTONUP if DRAGGING.swap(false, Ordering::SeqCst) => {
            let mut p = POINT::default();
            unsafe {
                let _ = ReleaseCapture();
                if GetCursorPos(&mut p).is_ok() && id(WindowFromPoint(p)) == TARGET.load(Ordering::SeqCst) {
                    DROPS.fetch_add(1, Ordering::SeqCst);
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            DRAGGING.store(false, Ordering::SeqCst);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, msg, w, l) },
    }
}

fn child(
    parent: HWND,
    inst: HINSTANCE,
    class: &HSTRING,
    text: &str,
    style: u32,
    rect: (i32, i32, i32, i32),
    cid: usize,
) -> Result<HWND, String> {
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            &HSTRING::from(text),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            Some(parent),
            Some(HMENU(cid as *mut _)),
            Some(inst),
            None,
        )
        .map_err(|e| e.to_string())
    }
}

fn send_timeout(h: Hwnd, msg: u32, w: usize, l: isize) -> Option<usize> {
    let mut out = 0usize;
    let r = unsafe { SendMessageTimeoutW(hwnd(h), msg, WPARAM(w), LPARAM(l), SMTO_ABORTIFHUNG, 2000, Some(&mut out)) };
    (r.0 != 0).then_some(out)
}

impl TestWindow {
    /// Create the window on its own thread. It is shown (topmost) but not activated.
    pub fn open(title: &str) -> Result<TestWindow, String> {
        let title = title.to_owned();
        let (tx, rx) = mpsc::sync_channel::<Result<[Hwnd; 5], String>>(1);
        let join = std::thread::Builder::new()
            .name("skyclimb-testwin".into())
            .spawn(move || {
                let created = (|| unsafe {
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                    let inst = HINSTANCE(GetModuleHandleW(None).map_err(|e| e.to_string())?.0);
                    let main_cls = w!("SkyclimbInputTestWindow");
                    let pad_cls = w!("SkyclimbInputTestPad");
                    RegisterClassW(&WNDCLASSW {
                        lpfnWndProc: Some(main_proc),
                        hInstance: inst,
                        lpszClassName: main_cls,
                        hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                        ..Default::default()
                    });
                    RegisterClassW(&WNDCLASSW {
                        lpfnWndProc: Some(pad_proc),
                        hInstance: inst,
                        lpszClassName: pad_cls,
                        hbrBackground: HBRUSH(GetSysColorBrush(COLOR_BTNSHADOW).0),
                        ..Default::default()
                    });
                    let main = CreateWindowExW(
                        WS_EX_TOPMOST,
                        main_cls,
                        &HSTRING::from(title.as_str()),
                        WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
                        120,
                        120,
                        980,
                        640,
                        None,
                        None,
                        Some(inst),
                        None,
                    )
                    .map_err(|e| e.to_string())?;
                    // ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN
                    let edit = child(
                        main,
                        inst,
                        &HSTRING::from("EDIT"),
                        "",
                        WS_BORDER.0 | WS_VSCROLL.0 | 0x4 | 0x40 | 0x1000,
                        (10, 10, 620, 560),
                        ID_EDIT,
                    )?;
                    let button = child(
                        main,
                        inst,
                        &HSTRING::from("BUTTON"),
                        "Test button",
                        0,
                        (650, 10, 280, 44),
                        ID_BUTTON,
                    )?;
                    let source = child(
                        main,
                        inst,
                        &HSTRING::from("SkyclimbInputTestPad"),
                        "",
                        WS_BORDER.0,
                        (650, 80, 280, 160),
                        ID_SOURCE,
                    )?;
                    let target = child(
                        main,
                        inst,
                        &HSTRING::from("SkyclimbInputTestPad"),
                        "",
                        WS_BORDER.0,
                        (650, 300, 280, 160),
                        ID_TARGET,
                    )?;
                    SOURCE.store(id(source), Ordering::SeqCst);
                    TARGET.store(id(target), Ordering::SeqCst);
                    EDIT.store(id(edit), Ordering::SeqCst);
                    SendMessageTimeoutW(edit, EM_SETLIMITTEXT, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1000, None);
                    let _ = ShowWindow(main, SW_SHOW);
                    Ok([id(main), id(edit), id(button), id(source), id(target)])
                })();
                let ok = created.is_ok();
                let _ = tx.send(created);
                if !ok {
                    return;
                }
                let mut msg = MSG::default();
                unsafe {
                    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let ids = rx.recv().map_err(|_| "test window thread exited".to_string())??;
        Ok(TestWindow {
            hwnd: ids[0],
            edit: ids[1],
            button: ids[2],
            source: ids[3],
            target: ids[4],
            join: Some(join),
        })
    }

    /// Ask for foreground with a plain SetForegroundWindow (no input tricks) and put focus in the
    /// edit control. Returns whether both hold within the timeout.
    pub fn activate(&self, timeout: Duration) -> bool {
        let t0 = Instant::now();
        let _ = try_set_foreground(self.hwnd);
        self.focus_edit();
        while t0.elapsed() < timeout {
            if self.is_ready() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.is_ready()
    }

    pub fn focus_edit(&self) {
        unsafe {
            let _ = PostMessageW(Some(hwnd(self.hwnd)), WM_APP_FOCUS, WPARAM(0), LPARAM(0));
        }
        std::thread::sleep(Duration::from_millis(30));
    }

    /// Foreground is this window and keyboard focus is in its edit control.
    pub fn is_ready(&self) -> bool {
        super::foreground() == Some(self.hwnd) && gui_focus(self.hwnd) == Some(self.edit)
    }

    pub fn text(&self) -> Option<String> {
        let len = send_timeout(self.edit, WM_GETTEXTLENGTH, 0, 0)?;
        let mut buf = vec![0u16; len + 1];
        let got = send_timeout(self.edit, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize)?;
        Some(String::from_utf16_lossy(&buf[..got.min(len)]))
    }

    pub fn text_len(&self) -> Option<usize> {
        send_timeout(self.edit, WM_GETTEXTLENGTH, 0, 0)
    }

    pub fn set_text(&self, s: &str) -> bool {
        let wide: Vec<u16> = s.encode_utf16().chain([0]).collect();
        send_timeout(self.edit, WM_SETTEXT, 0, wide.as_ptr() as isize).is_some()
    }

    /// Selection as (start, end) in UTF-16 units.
    pub fn selection(&self) -> Option<(u32, u32)> {
        let (mut a, mut b) = (0u32, 0u32);
        send_timeout(self.edit, EM_GETSEL, &mut a as *mut u32 as usize, &mut b as *mut u32 as isize)?;
        Some((a, b))
    }

    pub fn set_selection(&self, start: i32, end: i32) -> bool {
        send_timeout(self.edit, EM_SETSEL, start as usize, end as isize).is_some()
    }

    pub fn clicks(&self) -> u32 {
        CLICKS.load(Ordering::SeqCst)
    }

    pub fn drops(&self) -> u32 {
        DROPS.load(Ordering::SeqCst)
    }

    pub fn drag_moves(&self) -> u32 {
        DRAG_MOVES.load(Ordering::SeqCst)
    }

    /// Centre of a child (or the window) in physical screen pixels.
    pub fn center(&self, h: Hwnd) -> Option<Point> {
        let (l, t, r, b) = window_rect(h)?;
        Some(Point::new((l + r) / 2, (t + b) / 2))
    }

    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(j) = self.join.take() {
            unsafe {
                let _ = PostMessageW(Some(hwnd(self.hwnd)), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            let _ = j.join();
        }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        self.shutdown();
    }
}
