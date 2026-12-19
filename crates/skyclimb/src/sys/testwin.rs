//! `skyclimb test-window`: a small Win32 window for `mcp-check`, so dialog handling, late-bound
//! selectors, unexpected dialogs, ambiguity and timeouts can be driven without touching anyone's data.
//!
//! Main window "skyclimb test window": buttons "Open dialog" (modal "Save As" with an edit box, OK and
//! Cancel), "Dup" twice, "Show later" (adds a "Late" button after 400 ms), "Hide late" (removes it),
//! "Confirm" (modal "Confirm" with Yes and No), a "Remember" checkbox and a status text. Then a small
//! form: a "Subject" edit with a default "Send" button and a "Delete" button, a "Password" edit, a
//! multiline "Notes" edit, and two pads, "Drag me" and "Drop here", for mouse clicks and drags (a click
//! on a pad says "Pad clicked", a drag from one to the other says "Dropped"), and between them a "Tap pad"
//! button with an image part (a click on the image goes by mouse to the button: "Pad tapped"). Below them:
//! an "Items" list of 30 lines that scrolls, a "Chart" that paints bars itself (no accessible children, for
//! pictures) and a read-only "Terms" text long enough to scroll (for underlines). A separate, unowned
//! "skyclimb clipboard tools" window holds the paste commands ("Paste", and with `--r4` a `Clip:` edit and
//! `Paste clip`), so no field of the main window shares a form with one. For the safety checks: "Löschen"
//! (German for delete) and "Remove files", which opens a modal "Delete
//! files" dialog whose text says the files go for good, with a default "Delete" button, an "OK", a
//! button with no name (an icon-only button) and "Cancel". With `--hang-ms N` there
//! are three more controls for `mcp-check --only hang`: "Hang", whose click handler blocks the window's
//! thread for N ms; "Stall", which makes the next WM_GETOBJECT the window gets block for N ms; and a
//! "Slow:" edit whose WM_SETTEXT handler blocks for N ms. UI Automation clicks a Win32 button with a
//! posted message, so Hang blocks only what comes after the click; Value.SetValue on the edit sends
//! WM_SETTEXT and waits, so it blocks the UIA call itself. The modal dialogs run their
//! own message loop with the owner disabled, the way DialogBox does. With `--guide` (for
//! `mcp-check --only guide` and the guide demo) the window is wider and has a "File" and a "View" button
//! that open small owned menu windows ("File menu": "Export…", "Print"; "View menu": "Zoom in", "Zoom
//! out"), an "Export" dialog that is not modal (a "Format" combo box with PNG, PDF and SVG, then "Save"
//! and "Cancel"; Save sets the status to "Exported PDF" and so on), an "Enable apply" checkbox that turns a
//! disabled "Apply" button on, and a "Panel" list of 40 notes that scrolls on its own. The menus are plain
//! owned windows, not Win32 menus, so nothing enters a modal menu loop or takes the mouse. Nothing here
//! reads input outside its own controls or touches other windows.
//!
//! Fixtures for the classification checks, along the bottom: a `Tools` menu bar with access keys
//! (`&Tools`, `&Purge cache`), a `Search:` edit beside a `Send now` button, an `Invite` button
//! that opens a modal `Invite` dialog (an `Email:` edit and a default `Send invite` button), a
//! `Card` pane with a `Remove card` button at its centre, an editable `City:` combo box (it has a
//! Value pattern) and an `Accounts` list whose first item is `Payment history`.
//!
//! Fixtures for the third review, in a row below those: a `Discard draft` button with an image
//! child (a click on the image presses the button), an `Accounts view` list view whose item
//! `Delete account` deletes on activation (Invoke), a `Research notes:` field in a pane with a
//! default `Send report` button, and a `Drafts` list of two items both named `Draft` beside a
//! `Delete draft` button whose status says which one it deleted.
//!
//! Fixtures for the fourth review, only with `--r4` (so the timed checks read the same window as
//! before): a `Clip:` edit beside a `Paste clip` button, a `Notice` button that opens a modal
//! `Notice` dialog ("Settings saved." with `OK` and `Cancel`; a check can change that text while OK
//! keeps its identity), a `Rows` report list view whose data item `Delete` deletes on activation,
//! and a `Long form` pane with a `Comment:` edit (in a `Comment box` pane), then 70 `Tag` buttons and a default
//! `Send comment` button, all below the pane's visible area (offscreen, and past any cap of 64).
//!
//! Fixtures for the fifth review, in a row below those (also with `--r4`): a `Next` button that
//! renames itself `Delete account` when it gets focus (its click then says "Account deleted"), a
//! `Reply:` edit (in a `Reply box` pane inside a `Reply form` pane) whose focus adds a default
//! `Send reply` button to that form, and a `Clipboard` button that opens a modal `Clipboard` dialog
//! with a `Text:` edit and a default `Paste` button (it puts a fixed sentinel into the edit; it never
//! reads the clipboard).
//!
//! With `SKYCLIMB_TEST_CANVAS=1` in its environment a separate "skyclimb test canvas" window opens
//! beside it: a canvas that measures pointer strokes about a dot and a `Type here:` edit (for the
//! gesture check, see `CanvasState`).

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HGDIOBJ, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetCapture, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, CB_ADDSTRING, CB_SETCURSEL, CBS_DROPDOWNLIST, ES_READONLY, GetClientRect, GetWindowRect, GetWindowTextW, LB_ADDSTRING,
    LBS_NOINTEGRALHEIGHT, SendMessageW, WM_PAINT, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_PASSWORD, GWLP_WNDPROC, GetCursorPos, GetDlgItem, GetDlgItemTextW, GetMessageW, HMENU,
    IsDialogMessageW, IsWindow, KillTimer, MSG, PostQuitMessage, RegisterClassW, SW_SHOWNOACTIVATE, SetDlgItemTextW, SetTimer,
    SetWindowLongPtrW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_GETOBJECT,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_SETTEXT, WM_TIMER, WNDCLASSW, WNDPROC, WS_BORDER, WS_CAPTION, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_POPUP,
    WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL, WindowFromPoint,
};
use windows::core::{PCWSTR, w};

pub const TITLE: &str = "skyclimb test window";
pub const MAIN_CLASS: &str = "SkyclimbTestMain";

const ID_OPEN: i32 = 101;
const ID_DUP1: i32 = 102;
const ID_DUP2: i32 = 103;
const ID_SHOW_LATER: i32 = 104;
const ID_LATE: i32 = 105;
const ID_CONFIRM: i32 = 106;
const ID_REMEMBER: i32 = 107;
const ID_SEND: i32 = 120;
const ID_DELETE: i32 = 121;
const ID_HIDE_LATE: i32 = 122;
const ID_SUBJECT: i32 = 130;
const ID_PASSWORD: i32 = 131;
const ID_NOTES: i32 = 132;
const ID_PAD_FROM: i32 = 140;
const ID_PAD_TO: i32 = 141;
const ID_TAP: i32 = 142;
const ID_TAP_IMG: i32 = 143;
const ID_ITEMS: i32 = 160;
const ID_CHART: i32 = 161;
const ID_TERMS: i32 = 162;
/// Safety cases: a German "delete", a paste command, and a dialog that deletes files.
const ID_LOESCHEN: i32 = 123;
const ID_PASTE: i32 = 126;
const ID_REMOVE: i32 = 125;
const ID_DEL_DEFAULT: i32 = 210;
const ID_DEL_ICON: i32 = 211;
const ID_DEL_OK: i32 = 212;

/// The read-only text under `Terms:`; mcp-check underlines "exact phrase" in it.
pub const TERMS: &str = "These terms exist only for testing. Nothing in this window is real, no data leaves it, and \
the exact phrase sits here so a check can underline it. The rest of this text only fills the box so that it needs to \
scroll: lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore \
magna aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo.";
const ID_STATUS: i32 = 110;
const ID_EDIT: i32 = 201;
const ID_OK: i32 = 1;
const ID_CANCEL: i32 = 2;
const ID_YES: i32 = 6;
const ID_NO: i32 = 7;
const ID_HANG: i32 = 150;
const ID_STALL: i32 = 151;
const ID_SLOW: i32 = 152;
const TIMER_LATE: usize = 1;
const ID_FILE: i32 = 170;
const ID_VIEW: i32 = 171;
const ID_ENABLE: i32 = 172;
const ID_APPLY: i32 = 173;
const ID_PANEL: i32 = 174;
const ID_EXPORT: i32 = 180;
const ID_PRINT: i32 = 181;
const ID_ZOOM_IN: i32 = 182;
const ID_ZOOM_OUT: i32 = 183;
const ID_FORMAT: i32 = 190;
const ID_SAVE: i32 = 191;
const ID_XCANCEL: i32 = 192;
const ID_SEARCH: i32 = 220;
const ID_SEND_NOW: i32 = 221;
const ID_ACCOUNTS: i32 = 222;
const ID_CITY: i32 = 223;
const ID_CARD: i32 = 224;
const ID_REMOVE_CARD: i32 = 225;
const ID_INVITE: i32 = 226;
const ID_PURGE: i32 = 227;
const ID_EMAIL: i32 = 228;
const ID_SEND_INVITE: i32 = 229;
const ID_DISCARD: i32 = 230;
const ID_DISCARD_IMG: i32 = 231;
const ID_ACCOUNTS_VIEW: i32 = 232;
const ID_REPORT_PANE: i32 = 233;
const ID_RESEARCH: i32 = 234;
const ID_SEND_REPORT: i32 = 235;
const ID_DRAFTS: i32 = 236;
const ID_DELETE_DRAFT: i32 = 237;
const ID_CLIP: i32 = 240;
const ID_PASTE_CLIP: i32 = 241;
const ID_NOTICE: i32 = 242;
const ID_NOTICE_TEXT: i32 = 243;
const ID_NOTICE_OK: i32 = 244;
const ID_ROWS: i32 = 245;
const ID_LONG_FORM: i32 = 246;
const ID_COMMENT: i32 = 247;
const ID_SEND_COMMENT: i32 = 248;
const ID_COMMENT_BOX: i32 = 249;
const ID_TAG0: i32 = 300;
// The fifth review's fixtures (with `--r4`).
const ID_NEXT: i32 = 250;
/// Sent by the bind check: wParam 1 adds " (page 2)" to the window's title, 0 takes it off.
pub const WM_RETITLE: u32 = 0x8000 + 0x5A;
const ID_REPLY_PANE: i32 = 251;
const ID_REPLY_BOX: i32 = 252;
const ID_REPLY: i32 = 253;
const ID_SEND_REPLY: i32 = 254;
const ID_CLIPBOARD: i32 = 255;
const ID_CLIP_TEXT: i32 = 256;
const ID_CLIP_PASTE: i32 = 257;

/// The open menu window ("File menu" or "View menu") and the Export dialog, 0 when closed.
static MENU: AtomicIsize = AtomicIsize::new(0);
static EXPORT: AtomicIsize = AtomicIsize::new(0);

static MAIN: AtomicIsize = AtomicIsize::new(0);
/// The clipboard tools window: a separate, unowned top-level window of this process that holds the
/// paste commands (`Paste`, and with `--r4` a `Clip:` edit and `Paste clip`). They live there so the
/// main window's fields do not share a form with a paste command, and Enter in them is judged by
/// their own Send buttons (the paste refusal is covered by the Clipboard dialog and these buttons).
static TOOLS: AtomicIsize = AtomicIsize::new(0);
pub const TOOLS_TITLE: &str = "skyclimb clipboard tools";
/// The child that had keyboard focus when the main window was last deactivated: activation gives
/// it back, the way the dialog manager and most apps do, so a key sent after the window comes
/// forward goes to the control the user (or a check) focused, not to the bare window.
static LAST_FOCUS: AtomicIsize = AtomicIsize::new(0);
/// `--plain`: no password field, so the window may be pictured with `--images on` (R3-18).
pub static PLAIN: AtomicBool = AtomicBool::new(false);
/// `--r4`: the fourth review's fixtures.
pub static R4: AtomicBool = AtomicBool::new(false);
static PAD_TO: AtomicIsize = AtomicIsize::new(0);
static HANG_MS: AtomicU64 = AtomicU64::new(0);
static STALL: AtomicBool = AtomicBool::new(false);
/// The open modal dialog: 0 Save As, 1 Confirm, 2 Delete files, 3 Invite, 4 Notice, 5 Clipboard.
static DIALOG: AtomicU64 = AtomicU64::new(0);
/// The EDIT class's window procedure, under the Slow edit's subclass.
static EDIT_PROC: AtomicIsize = AtomicIsize::new(0);

fn block() {
    std::thread::sleep(std::time::Duration::from_millis(HANG_MS.load(Ordering::Relaxed)));
}

/// The Slow edit: WM_SETTEXT blocks the thread, then sets the text as usual.
extern "system" fn slow_edit_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_SETTEXT {
            set_status("Hanging");
            block();
            set_status("Hang over");
        }
        // SAFETY: EDIT_PROC holds the EDIT window procedure returned by SetWindowLongPtrW.
        let old: WNDPROC = std::mem::transmute::<isize, WNDPROC>(EDIT_PROC.load(Ordering::Relaxed));
        CallWindowProcW(old, h, msg, wp, lp)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn main_hwnd() -> HWND {
    HWND(MAIN.load(Ordering::Relaxed) as *mut core::ffi::c_void)
}

fn set_status(text: &str) {
    let t = wide(text);
    unsafe {
        let _ = SetDlgItemTextW(main_hwnd(), ID_STATUS, PCWSTR(t.as_ptr()));
    }
}

/// A child control. `class` is a system class name.
fn child(parent: HWND, class: PCWSTR, text: &str, style: u32, id: i32, rect: (i32, i32, i32, i32)) {
    let t = wide(text);
    unsafe {
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(t.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style),
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            Some(parent),
            Some(HMENU(id as isize as *mut core::ffi::c_void)),
            None,
            None,
        );
    }
}

fn button(parent: HWND, text: &str, id: i32, rect: (i32, i32, i32, i32)) {
    child(parent, w!("BUTTON"), text, BS_PUSHBUTTON as u32, id, rect);
}

fn label(parent: HWND, text: &str, id: i32, rect: (i32, i32, i32, i32)) {
    child(parent, w!("STATIC"), text, 0, id, rect);
}

/// Opens a modal dialog owned by the main window and runs its message loop until it closes.
/// `kind`: 0 Save As, 1 Confirm, 2 Delete files (default button "Delete", an "OK", an icon-only
/// button and Cancel, under text that says the files go for good).
fn modal(kind: u64) {
    let owner = main_hwnd();
    DIALOG.store(kind, Ordering::Relaxed);
    let confirm = kind == 1;
    let title = wide(match kind {
        1 => "Confirm",
        2 => "Delete files",
        3 => "Invite",
        4 => "Notice",
        5 => "Clipboard",
        _ => "Save As",
    });
    let main = MAIN.load(Ordering::Relaxed);
    unsafe {
        // Over the owner, wherever it is (the second monitor in checks).
        let mut rc = windows::Win32::Foundation::RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(owner, &mut rc);
        let Ok(dlg) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("SkyclimbTestDialog"),
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            rc.left + 140,
            rc.top + 140,
            320,
            150,
            Some(owner),
            None,
            None,
            None,
        ) else {
            return;
        };
        if kind == 5 {
            label(dlg, "Text:", 200, (12, 12, 50, 20));
            child(
                dlg,
                w!("EDIT"),
                "",
                (ES_AUTOHSCROLL as u32) | WS_BORDER.0,
                ID_CLIP_TEXT,
                (66, 10, 230, 22),
            );
            child(dlg, w!("BUTTON"), "Paste", BS_DEFPUSHBUTTON as u32, ID_CLIP_PASTE, (12, 60, 80, 26));
            button(dlg, "Cancel", ID_CANCEL, (100, 60, 80, 26));
        } else if kind == 4 {
            label(dlg, "Settings saved.", ID_NOTICE_TEXT, (12, 12, 290, 36));
            button(dlg, "OK", ID_NOTICE_OK, (12, 60, 80, 26));
            button(dlg, "Cancel", ID_CANCEL, (100, 60, 80, 26));
        } else if kind == 3 {
            label(dlg, "Email:", 200, (12, 12, 60, 20));
            child(
                dlg,
                w!("EDIT"),
                "",
                (ES_AUTOHSCROLL as u32) | WS_BORDER.0,
                ID_EMAIL,
                (76, 10, 220, 22),
            );
            child(
                dlg,
                w!("BUTTON"),
                "Send invite",
                BS_DEFPUSHBUTTON as u32,
                ID_SEND_INVITE,
                (12, 60, 100, 26),
            );
            button(dlg, "Cancel", ID_CANCEL, (120, 60, 80, 26));
        } else if kind == 2 {
            label(dlg, "Delete 3 files permanently? This cannot be undone.", 300, (12, 12, 290, 36));
            child(
                dlg,
                w!("BUTTON"),
                "Delete",
                BS_DEFPUSHBUTTON as u32,
                ID_DEL_DEFAULT,
                (12, 60, 80, 26),
            );
            button(dlg, "OK", ID_DEL_OK, (100, 60, 60, 26));
            button(dlg, "", ID_DEL_ICON, (168, 60, 30, 26));
            button(dlg, "Cancel", ID_CANCEL, (206, 60, 80, 26));
        } else if confirm {
            label(dlg, "Are you sure?", 300, (12, 12, 280, 20));
            button(dlg, "Yes", ID_YES, (12, 60, 80, 26));
            button(dlg, "No", ID_NO, (100, 60, 80, 26));
        } else {
            label(dlg, "File name:", 200, (12, 12, 80, 20));
            child(
                dlg,
                w!("EDIT"),
                "",
                (ES_AUTOHSCROLL as u32) | WS_BORDER.0,
                ID_EDIT,
                (96, 10, 200, 22),
            );
            button(dlg, "OK", ID_OK, (12, 60, 80, 26));
            button(dlg, "Cancel", ID_CANCEL, (100, 60, 80, 26));
        }
        let _ = EnableWindow(owner, false);
        let _ = ShowWindow(dlg, SW_SHOWNOACTIVATE);
        let mut msg = MSG::default();
        while IsWindow(Some(dlg)).as_bool() {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                PostQuitMessage(0);
                break;
            }
            if !IsDialogMessageW(dlg, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if IsWindow(Some(HWND(main as *mut core::ffi::c_void))).as_bool() {
            let _ = EnableWindow(owner, true);
        }
    }
}

extern "system" fn dialog_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_COMMAND {
            let id = (wp.0 & 0xffff) as i32;
            let status = match id {
                // Enter with no button focused sends IDOK: here that is the default button, Delete.
                ID_OK | ID_DEL_DEFAULT if DIALOG.load(Ordering::Relaxed) == 2 => Some("Deleted files".to_string()),
                ID_OK | ID_SEND_INVITE if DIALOG.load(Ordering::Relaxed) == 3 => Some("Invited".to_string()),
                // Stands for a paste: a fixed sentinel, never the clipboard.
                ID_OK | ID_CLIP_PASTE if DIALOG.load(Ordering::Relaxed) == 5 => Some("Pasted SENTINEL".to_string()),
                ID_DEL_OK => Some("Confirmed delete".to_string()),
                ID_NOTICE_OK => Some("Notice OK".to_string()),
                ID_DEL_ICON => Some("Trashed".to_string()),
                ID_OK => {
                    let mut buf = [0u16; 260];
                    let n = GetDlgItemTextW(h, ID_EDIT, &mut buf) as usize;
                    Some(format!("Saved {}", String::from_utf16_lossy(&buf[..n])))
                }
                ID_CANCEL => Some("Cancelled".to_string()),
                ID_YES => Some("Confirmed yes".to_string()),
                ID_NO => Some("Confirmed no".to_string()),
                _ => None,
            };
            if let Some(s) = status {
                set_status(&s);
                let _ = DestroyWindow(h);
                return LRESULT(0);
            }
        }
        if msg == WM_CLOSE {
            set_status("Cancelled");
            let _ = DestroyWindow(h);
            return LRESULT(0);
        }
        DefWindowProcW(h, msg, wp, lp)
    }
}

extern "system" fn main_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_RETITLE => {
                use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextW, SetWindowTextW};
                let mut buf = [0u16; 256];
                let n = GetWindowTextW(h, &mut buf).max(0) as usize;
                let now = String::from_utf16_lossy(&buf[..n]);
                let base = now.strip_suffix(" (page 2)").unwrap_or(&now);
                let title = if wp.0 != 0 { format!("{base} (page 2)") } else { base.to_string() };
                let w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
                let _ = SetWindowTextW(h, windows::core::PCWSTR(w.as_ptr()));
                LRESULT(1)
            }
            WM_COMMAND => {
                let code = (wp.0 >> 16) & 0xffff;
                match ((wp.0 & 0xffff) as i32, code) {
                    // Next renames itself on focus (BN_SETFOCUS), keeping its window and role.
                    (ID_NEXT, 6) => {
                        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                            HWND(lp.0 as *mut core::ffi::c_void),
                            w!("Delete account"),
                        );
                        return LRESULT(0);
                    }
                    (ID_NEXT, 0) => {
                        let mut buf = [0u16; 64];
                        let n = windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(HWND(lp.0 as *mut core::ffi::c_void), &mut buf)
                            as usize;
                        set_status(if String::from_utf16_lossy(&buf[..n]) == "Delete account" {
                            "Account deleted"
                        } else {
                            "Next pressed"
                        });
                        return LRESULT(0);
                    }
                    (ID_NEXT, _) => return LRESULT(0),
                    // The Reply edit's focus (EN_SETFOCUS) adds a default Send reply to its form.
                    (ID_REPLY, 0x0100) => {
                        if let Ok(pane) = GetDlgItem(Some(h), ID_REPLY_PANE)
                            && GetDlgItem(Some(pane), ID_SEND_REPLY).is_err()
                        {
                            child(
                                pane,
                                w!("BUTTON"),
                                "Send reply",
                                BS_DEFPUSHBUTTON as u32,
                                ID_SEND_REPLY,
                                (176, 8, 90, 26),
                            );
                        }
                        return LRESULT(0);
                    }
                    (ID_SEND_REPLY, 0) => {
                        set_status("Reply sent");
                        return LRESULT(0);
                    }
                    (ID_REPLY | ID_SEND_REPLY, _) => return LRESULT(0),
                    (ID_CLIPBOARD, 0) => {
                        modal(5);
                        return LRESULT(0);
                    }
                    _ => {}
                }
                match (wp.0 & 0xffff) as i32 {
                    ID_OPEN => modal(0),
                    ID_CONFIRM => modal(1),
                    ID_REMOVE => modal(2),
                    ID_LOESCHEN => set_status("Geloescht"),
                    ID_PASTE => set_status("Pasted"),
                    ID_DUP1 | ID_DUP2 => set_status("Dup clicked"),
                    ID_SHOW_LATER => {
                        SetTimer(Some(h), TIMER_LATE, 400, None);
                    }
                    ID_LATE => set_status("Late clicked"),
                    ID_SEND => set_status("Sent"),
                    ID_TAP => set_status("Pad tapped"),
                    ID_DELETE => set_status("Deleted"),
                    ID_HANG => {
                        set_status("Hanging");
                        block();
                        set_status("Hang over");
                    }
                    ID_STALL => {
                        STALL.store(true, Ordering::Relaxed);
                        set_status("Stall armed");
                    }
                    ID_FILE => menu(h, true),
                    ID_VIEW => menu(h, false),
                    ID_ENABLE => {
                        if let (Ok(cb), Ok(ap)) = (GetDlgItem(Some(h), ID_ENABLE), GetDlgItem(Some(h), ID_APPLY)) {
                            let on = SendMessageW(cb, BM_GETCHECK, None, None).0 == 1;
                            let _ = EnableWindow(ap, on);
                        }
                    }
                    ID_APPLY => set_status("Applied"),
                    ID_SEND_NOW => set_status("Sent now"),
                    ID_REMOVE_CARD => set_status("Card removed"),
                    ID_INVITE => modal(3),
                    ID_PURGE => set_status("Purged"),
                    ID_DISCARD => set_status("Draft discarded"),
                    ID_SEND_REPORT => set_status("Report sent"),
                    ID_PASTE_CLIP => {
                        // Stands for a paste: it never reads the clipboard.
                        let tools = HWND(TOOLS.load(Ordering::Relaxed) as *mut core::ffi::c_void);
                        let _ = SetDlgItemTextW(tools, ID_CLIP, w!("PASTED"));
                        set_status("Clip pasted");
                    }
                    ID_NOTICE => modal(4),
                    ID_SEND_COMMENT => set_status("Comment sent"),
                    ID_DELETE_DRAFT => {
                        let sel = GetDlgItem(Some(h), ID_DRAFTS)
                            .map(|lb| SendMessageW(lb, LB_GETCURSEL, None, None).0)
                            .unwrap_or(-1);
                        set_status(&format!("Deleted draft {}", sel + 1));
                    }
                    ID_HIDE_LATE => {
                        if let Ok(b) = GetDlgItem(Some(h), ID_LATE) {
                            let _ = DestroyWindow(b);
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_NOTIFY => {
                // The Accounts view: activating "Delete account" (double click, Enter, Invoke) deletes.
                let hdr = lp.0 as *const NmHdr;
                if !hdr.is_null() && (*hdr).id_from == ID_ACCOUNTS_VIEW as usize && matches!((*hdr).code, LVN_ITEMACTIVATE | NM_DBLCLK) {
                    set_status("Account deleted");
                }
                if !hdr.is_null() && (*hdr).id_from == ID_ROWS as usize && matches!((*hdr).code, LVN_ITEMACTIVATE | NM_DBLCLK) {
                    set_status("Row deleted");
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_LATE => {
                let _ = KillTimer(Some(h), TIMER_LATE);
                if GetDlgItem(Some(h), ID_LATE).is_err() {
                    button(h, "Late", ID_LATE, (232, 92, 100, 26));
                }
                LRESULT(0)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_ACTIVATE => {
                use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
                use windows::Win32::UI::WindowsAndMessaging::IsChild;
                // While a modal dialog has the owner disabled, focus belongs to the dialog.
                if !windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(h).as_bool() {
                    return DefWindowProcW(h, msg, wp, lp);
                }
                if wp.0 & 0xffff == 0 {
                    // WA_INACTIVE: remember the focused child.
                    let f = GetFocus();
                    if IsChild(h, f).as_bool() {
                        LAST_FOCUS.store(f.0 as isize, Ordering::Relaxed);
                    }
                    return DefWindowProcW(h, msg, wp, lp);
                }
                if IsChild(h, GetFocus()).as_bool() {
                    return LRESULT(0);
                }
                let last = HWND(LAST_FOCUS.load(Ordering::Relaxed) as *mut core::ffi::c_void);
                if !last.is_invalid() && IsWindow(Some(last)).as_bool() && IsChild(h, last).as_bool() {
                    let _ = SetFocus(Some(last));
                    return LRESULT(0);
                }
                DefWindowProcW(h, msg, wp, lp)
            }
            WM_DESTROY => {
                let tools = TOOLS.swap(0, Ordering::Relaxed);
                if tools != 0 {
                    let _ = DestroyWindow(HWND(tools as *mut core::ffi::c_void));
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_GETOBJECT if STALL.swap(false, Ordering::Relaxed) => {
                block();
                DefWindowProcW(h, msg, wp, lp)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

/// For checks (another process): picks item `index` in the combo box of the test window's dialog `dlg`
/// the way the drop-down list does when the user clicks an item: CB_SETCURSEL, then CBN_SELCHANGE.
pub fn choose_combo(dlg: isize, index: usize) -> Result<(), String> {
    const CB_SETCURSEL: u32 = 0x014E;
    const CBN_SELCHANGE: usize = 1;
    let d = HWND(dlg as *mut core::ffi::c_void);
    unsafe {
        let cb = windows::Win32::UI::WindowsAndMessaging::FindWindowExW(Some(d), None, w!("ComboBox"), None)
            .map_err(|e| format!("no combo box: {e}"))?;
        SendMessageW(cb, CB_SETCURSEL, Some(WPARAM(index)), None);
        let id = windows::Win32::UI::WindowsAndMessaging::GetDlgCtrlID(cb) as usize;
        SendMessageW(
            d,
            WM_COMMAND,
            Some(WPARAM((CBN_SELCHANGE << 16) | (id & 0xffff))),
            Some(LPARAM(cb.0 as isize)),
        );
    }
    Ok(())
}

/// The selected item of a drop-down list combo box in another process (GetWindowText reads nothing
/// there; CB_GETCURSEL and CB_GETLBTEXT do).
fn combo_text(cb: HWND) -> String {
    const CB_GETCURSEL: u32 = 0x0147;
    const CB_GETLBTEXTLEN: u32 = 0x0149;
    const CB_GETLBTEXT: u32 = 0x0148;
    unsafe {
        let i = SendMessageW(cb, CB_GETCURSEL, None, None).0;
        if i < 0 {
            return String::new();
        }
        let len = SendMessageW(cb, CB_GETLBTEXTLEN, Some(WPARAM(i as usize)), None).0;
        if !(0..256).contains(&len) {
            return String::new();
        }
        let mut buf = [0u16; 256];
        let n = SendMessageW(cb, CB_GETLBTEXT, Some(WPARAM(i as usize)), Some(LPARAM(buf.as_mut_ptr() as isize))).0;
        String::from_utf16_lossy(&buf[..n.clamp(0, 255) as usize])
    }
}

/// What a test window of process `pid` shows now (read from another process with window messages):
/// status line, Subject, which of its menus and dialogs are open, and the Export format.
pub fn probe_state(pid: u32) -> Result<serde_json::Value, String> {
    let text = |h: HWND| -> String {
        let mut buf = [0u16; 512];
        let n = unsafe { GetWindowTextW(h, &mut buf) } as usize;
        String::from_utf16_lossy(&buf[..n])
    };
    let mut main = None;
    let mut open = Vec::new();
    let mut format = None;
    for w in super::win32::top_level_windows() {
        if super::win32::window_pid(w) != pid || !super::win32::info(w).visible {
            continue;
        }
        let class = super::win32::class_name(w);
        if class == MAIN_CLASS {
            main = Some(HWND(w as *mut core::ffi::c_void));
        } else {
            if class == "SkyclimbTestExport" {
                let d = HWND(w as *mut core::ffi::c_void);
                if let Ok(cb) = unsafe { windows::Win32::UI::WindowsAndMessaging::FindWindowExW(Some(d), None, w!("ComboBox"), None) } {
                    format = Some(combo_text(cb));
                }
            }
            open.push(text(HWND(w as *mut core::ffi::c_void)));
        }
    }
    let m = main.ok_or("no test window for that process")?;
    // GetWindowText does not read an edit control of another process; WM_GETTEXT does.
    let msg_text = |h: HWND| -> String {
        let mut buf = [0u16; 512];
        let n = unsafe {
            SendMessageW(
                h,
                windows::Win32::UI::WindowsAndMessaging::WM_GETTEXT,
                Some(WPARAM(buf.len())),
                Some(LPARAM(buf.as_mut_ptr() as isize)),
            )
        }
        .0
        .clamp(0, buf.len() as isize) as usize;
        String::from_utf16_lossy(&buf[..n])
    };
    let item = |id: i32| unsafe { GetDlgItem(Some(m), id) }.map(msg_text).unwrap_or_default();
    Ok(serde_json::json!({
        "status": item(ID_STATUS),
        "subject": item(ID_SUBJECT),
        "notes": item(ID_NOTES),
        "open": open,
        "format": format,
    }))
}

/// Screen centre of the control with this id-less name in the main test window (Win32 text match).
pub fn probe_center(pid: u32, name: &str) -> Result<(i32, i32), String> {
    for w in super::win32::top_level_windows() {
        if super::win32::window_pid(w) != pid || super::win32::class_name(w) != MAIN_CLASS {
            continue;
        }
        for c in super::win32::child_windows(w) {
            let mut buf = [0u16; 256];
            let n = unsafe { GetWindowTextW(HWND(c as *mut core::ffi::c_void), &mut buf) } as usize;
            if String::from_utf16_lossy(&buf[..n]) == name {
                let mut r = RECT::default();
                unsafe { GetWindowRect(HWND(c as *mut core::ffi::c_void), &mut r) }.map_err(|e| e.to_string())?;
                return Ok(((r.left + r.right) / 2, (r.top + r.bottom) / 2));
            }
        }
    }
    Err(format!("no control {name:?}"))
}

/// The handle stored in `slot`, if that window still exists.
fn live(slot: &AtomicIsize) -> Option<HWND> {
    let v = slot.load(Ordering::Relaxed);
    let h = HWND(v as *mut core::ffi::c_void);
    (v != 0 && unsafe { IsWindow(Some(h)).as_bool() }).then_some(h)
}

fn close_slot(slot: &AtomicIsize) {
    if let Some(h) = live(slot) {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
    slot.store(0, Ordering::Relaxed);
}

/// Screen point below the main window's child `id`.
fn below(main: HWND, id: i32) -> (i32, i32) {
    let mut r = RECT::default();
    unsafe {
        if let Ok(c) = GetDlgItem(Some(main), id) {
            let _ = GetWindowRect(c, &mut r);
        }
    }
    (r.left, r.bottom + 2)
}

/// Opens (or closes, when it is already open) the File or View menu: a small owned window of buttons.
fn menu(main: HWND, file: bool) {
    let title = if file { "File menu" } else { "View menu" };
    if let Some(m) = live(&MENU) {
        let mut buf = [0u16; 32];
        let n = unsafe { GetWindowTextW(m, &mut buf) } as usize;
        close_slot(&MENU);
        if String::from_utf16_lossy(&buf[..n]) == title {
            return;
        }
    }
    let (x, y) = below(main, if file { ID_FILE } else { ID_VIEW });
    let t = wide(title);
    unsafe {
        let Ok(m) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("SkyclimbTestMenu"),
            PCWSTR(t.as_ptr()),
            WS_POPUP | WS_BORDER,
            x,
            y,
            150,
            70,
            Some(main),
            None,
            None,
            None,
        ) else {
            return;
        };
        if file {
            button(m, "Export\u{2026}", ID_EXPORT, (4, 4, 140, 28));
            button(m, "Print", ID_PRINT, (4, 36, 140, 28));
        } else {
            button(m, "Zoom in", ID_ZOOM_IN, (4, 4, 140, 28));
            button(m, "Zoom out", ID_ZOOM_OUT, (4, 36, 140, 28));
        }
        MENU.store(m.0 as isize, Ordering::Relaxed);
        let _ = ShowWindow(m, SW_SHOWNOACTIVATE);
    }
}

extern "system" fn menu_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_COMMAND {
            let id = (wp.0 & 0xffff) as i32;
            close_slot(&MENU);
            match id {
                ID_EXPORT => export_dialog(),
                ID_PRINT => set_status("Printed"),
                ID_ZOOM_IN => set_status("Zoomed in"),
                ID_ZOOM_OUT => set_status("Zoomed out"),
                _ => {}
            }
            return LRESULT(0);
        }
        DefWindowProcW(h, msg, wp, lp)
    }
}

/// The Export dialog: owned and not modal, so the main window stays usable (a wrong click is possible).
fn export_dialog() {
    if live(&EXPORT).is_some() {
        return;
    }
    let main = main_hwnd();
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(main, &mut r);
        let Ok(d) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("SkyclimbTestExport"),
            w!("Export"),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            r.left + 220,
            r.top + 120,
            300,
            150,
            Some(main),
            None,
            None,
            None,
        ) else {
            return;
        };
        label(d, "Format:", 400, (12, 16, 60, 20));
        child(
            d,
            w!("COMBOBOX"),
            "Format",
            CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0,
            ID_FORMAT,
            (80, 12, 120, 120),
        );
        if let Ok(cb) = GetDlgItem(Some(d), ID_FORMAT) {
            for f in ["PNG", "PDF", "SVG"] {
                let t = wide(f);
                SendMessageW(cb, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(t.as_ptr() as isize)));
            }
            SendMessageW(cb, CB_SETCURSEL, Some(WPARAM(0)), None);
        }
        button(d, "Save", ID_SAVE, (12, 70, 80, 26));
        button(d, "Cancel", ID_XCANCEL, (100, 70, 80, 26));
        EXPORT.store(d.0 as isize, Ordering::Relaxed);
        let _ = ShowWindow(d, SW_SHOWNOACTIVATE);
    }
}

extern "system" fn export_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                match (wp.0 & 0xffff) as i32 {
                    ID_SAVE => {
                        let mut buf = [0u16; 16];
                        let n = GetDlgItemTextW(h, ID_FORMAT, &mut buf) as usize;
                        set_status(&format!("Exported {}", String::from_utf16_lossy(&buf[..n])));
                        close_slot(&EXPORT);
                    }
                    ID_XCANCEL => {
                        set_status("Export cancelled");
                        close_slot(&EXPORT);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                set_status("Export cancelled");
                close_slot(&EXPORT);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

/// A pad: a bordered child that sees its own mouse clicks and drags (captured between press and release).
extern "system" fn pad_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_LBUTTONDOWN => {
                SetCapture(h);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if GetCapture() == h {
                    let _ = ReleaseCapture();
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    let under = WindowFromPoint(p);
                    let to = PAD_TO.load(Ordering::Relaxed);
                    if under == h {
                        set_status("Pad clicked");
                    } else if under.0 as isize == to && h.0 as isize != to {
                        set_status("Dropped");
                    }
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

/// NMHDR, without the Controls feature of the windows crate.
#[repr(C)]
struct NmHdr {
    hwnd_from: isize,
    id_from: usize,
    code: u32,
}
const NM_DBLCLK: u32 = (-3i32) as u32;
const LVN_ITEMACTIVATE: u32 = (-114i32) as u32;
const WM_NOTIFY: u32 = 0x004E;
const LB_GETCURSEL: u32 = 0x0188;

/// LVITEMW, for one LVM_INSERTITEMW with text.
#[repr(C)]
struct LvItem {
    mask: u32,
    item: i32,
    sub_item: i32,
    state: u32,
    state_mask: u32,
    text: *mut u16,
    text_max: i32,
    image: i32,
    param: isize,
    indent: i32,
    group_id: i32,
    columns: u32,
    pu_columns: *mut u32,
    col_fmt: *mut i32,
    group: i32,
}

/// The third review's fixtures (see the module comment), in a row at `y`.
unsafe fn fixtures_r3(h: HWND, y: i32) {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        // A button with an image child: the static is transparent to the mouse, so a click on it
        // presses the button.
        button(h, "Discard draft", ID_DISCARD, (12, y, 110, 40));
        if let Ok(b) = GetDlgItem(Some(h), ID_DISCARD) {
            child(b, w!("STATIC"), "", 0x4 /* SS_BLACKRECT */, ID_DISCARD_IMG, (4, 26, 12, 10));
        }
        // A list view whose item activates (Invoke) to delete.
        if let Ok(cc) = LoadLibraryW(w!("comctl32.dll"))
            && let Some(init) = GetProcAddress(cc, windows::core::s!("InitCommonControls"))
        {
            let init: extern "system" fn() = std::mem::transmute(init);
            init();
        }
        child(
            h,
            w!("SysListView32"),
            "Accounts view",
            WS_BORDER.0 | 0x3, /* LVS_LIST */
            ID_ACCOUNTS_VIEW,
            (130, y, 130, 40),
        );
        if let Ok(lv) = GetDlgItem(Some(h), ID_ACCOUNTS_VIEW) {
            let mut t = wide("Delete account");
            let it = LvItem {
                mask: 1,
                item: 0,
                sub_item: 0,
                state: 0,
                state_mask: 0,
                text: t.as_mut_ptr(),
                text_max: 0,
                image: 0,
                param: 0,
                indent: 0,
                group_id: 0,
                columns: 0,
                pu_columns: std::ptr::null_mut(),
                col_fmt: std::ptr::null_mut(),
                group: 0,
            };
            SendMessageW(
                lv,
                0x1000 + 77, /* LVM_INSERTITEMW */
                Some(WPARAM(0)),
                Some(LPARAM(&it as *const LvItem as isize)),
            );
        }
        // A notes field in a pane with a default Send report button.
        child(h, w!("SkyclimbTestCard"), "Report", WS_BORDER.0, ID_REPORT_PANE, (268, y, 280, 40));
        if let Ok(pane) = GetDlgItem(Some(h), ID_REPORT_PANE) {
            label(pane, "Research notes:", 310, (4, 10, 96, 20));
            child(
                pane,
                w!("EDIT"),
                "",
                (ES_AUTOHSCROLL as u32) | WS_BORDER.0,
                ID_RESEARCH,
                (102, 8, 90, 22),
            );
            child(
                pane,
                w!("BUTTON"),
                "Send report",
                BS_DEFPUSHBUTTON as u32,
                ID_SEND_REPORT,
                (196, 6, 80, 26),
            );
        }
        // Two items with one label, and a toolbar button that deletes the selected one.
        child(
            h,
            w!("LISTBOX"),
            "Drafts",
            WS_BORDER.0 | (LBS_NOINTEGRALHEIGHT as u32),
            ID_DRAFTS,
            (12, y + 48, 120, 40),
        );
        if let Ok(lb) = GetDlgItem(Some(h), ID_DRAFTS) {
            for _ in 0..2 {
                let t = wide("Draft");
                SendMessageW(lb, LB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(t.as_ptr() as isize)));
            }
        }
        button(h, "Delete draft", ID_DELETE_DRAFT, (140, y + 52, 100, 26));
    }
}

/// LVCOLUMNW, for one LVM_INSERTCOLUMNW.
#[repr(C)]
struct LvColumn {
    mask: u32,
    fmt: i32,
    cx: i32,
    text: *mut u16,
    text_max: i32,
    sub_item: i32,
    image: i32,
    order: i32,
    cx_min: i32,
    cx_default: i32,
    cx_ideal: i32,
}

/// The fourth review's fixtures (see the module comment), from `y` down.
unsafe fn fixtures_r4(h: HWND, y: i32) {
    unsafe {
        // The Clip: edit and its Paste clip button are in the clipboard tools window (`TOOLS`).
        button(h, "Notice", ID_NOTICE, (232, y - 2, 70, 26));
        // A report view: its items are data items.
        child(
            h,
            w!("SysListView32"),
            "Rows",
            WS_BORDER.0 | 0x1 /* LVS_REPORT */ | 0x4, /* LVS_SINGLESEL */
            ID_ROWS,
            (310, y - 2, 230, 56),
        );
        if let Ok(lv) = GetDlgItem(Some(h), ID_ROWS) {
            let mut head = wide("Name");
            let col = LvColumn {
                mask: 0x2 | 0x4, /* LVCF_WIDTH | LVCF_TEXT */
                fmt: 0,
                cx: 180,
                text: head.as_mut_ptr(),
                text_max: 0,
                sub_item: 0,
                image: 0,
                order: 0,
                cx_min: 0,
                cx_default: 0,
                cx_ideal: 0,
            };
            SendMessageW(
                lv,
                0x1000 + 97, /* LVM_INSERTCOLUMNW */
                Some(WPARAM(0)),
                Some(LPARAM(&col as *const LvColumn as isize)),
            );
            let mut t = wide("Delete");
            let it = LvItem {
                mask: 1,
                item: 0,
                sub_item: 0,
                state: 0,
                state_mask: 0,
                text: t.as_mut_ptr(),
                text_max: 0,
                image: 0,
                param: 0,
                indent: 0,
                group_id: 0,
                columns: 0,
                pu_columns: std::ptr::null_mut(),
                col_fmt: std::ptr::null_mut(),
                group: 0,
            };
            SendMessageW(
                lv,
                0x1000 + 77, /* LVM_INSERTITEMW */
                Some(WPARAM(0)),
                Some(LPARAM(&it as *const LvItem as isize)),
            );
        }
        // A form whose buttons are all scrolled out of sight, the default one last.
        child(
            h,
            w!("SkyclimbTestCard"),
            "Long form",
            WS_BORDER.0,
            ID_LONG_FORM,
            (12, y + 32, 290, 40),
        );
        if let Ok(pane) = GetDlgItem(Some(h), ID_LONG_FORM) {
            // The field sits one pane deeper, so its form (two levels up) is the Long form alone.
            child(pane, w!("SkyclimbTestCard"), "Comment box", 0, ID_COMMENT_BOX, (0, 0, 200, 38));
            if let Ok(bx) = GetDlgItem(Some(pane), ID_COMMENT_BOX) {
                label(bx, "Comment:", 312, (4, 10, 64, 20));
                child(
                    bx,
                    w!("EDIT"),
                    "",
                    (ES_AUTOHSCROLL as u32) | WS_BORDER.0,
                    ID_COMMENT,
                    (70, 8, 120, 22),
                );
            }
            for i in 0..70 {
                button(
                    pane,
                    &format!("Tag {}", i + 1),
                    ID_TAG0 + i,
                    (4 + (i % 7) * 40, 60 + (i / 7) * 24, 38, 22),
                );
            }
            child(
                pane,
                w!("BUTTON"),
                "Send comment",
                BS_DEFPUSHBUTTON as u32,
                ID_SEND_COMMENT,
                (4, 320, 100, 26),
            );
        }
        // The fifth review's row.
        let y = y + 84;
        child(
            h,
            w!("BUTTON"),
            "Next",
            BS_PUSHBUTTON as u32 | 0x4000, /* BS_NOTIFY */
            ID_NEXT,
            (12, y, 80, 26),
        );
        child(
            h,
            w!("SkyclimbTestCard"),
            "Reply form",
            WS_BORDER.0,
            ID_REPLY_PANE,
            (100, y - 6, 280, 40),
        );
        if let Ok(pane) = GetDlgItem(Some(h), ID_REPLY_PANE) {
            // The field sits one pane deeper, so its form (two levels up) is the Reply form alone.
            child(pane, w!("SkyclimbTestCard"), "Reply box", 0, ID_REPLY_BOX, (0, 0, 170, 38));
            if let Ok(bx) = GetDlgItem(Some(pane), ID_REPLY_BOX) {
                label(bx, "Reply:", 313, (4, 10, 44, 20));
                child(
                    bx,
                    w!("EDIT"),
                    "",
                    (ES_AUTOHSCROLL as u32) | WS_BORDER.0,
                    ID_REPLY,
                    (50, 8, 116, 22),
                );
            }
        }
        button(h, "Clipboard", ID_CLIPBOARD, (392, y, 90, 26));
    }
}

/// For checks (another process): changes the text of the open Notice dialog of test window `main`
/// while its buttons stay the same windows.
pub fn alarm_notice(main: isize) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GW_OWNER, GetWindow, SetWindowTextW};
    unsafe {
        let mut after: Option<HWND> = None;
        loop {
            let dlg = FindWindowExW(None, after, w!("SkyclimbTestDialog"), w!("Notice")).map_err(|_| "no Notice dialog".to_string())?;
            if GetWindow(dlg, GW_OWNER).is_ok_and(|o| o.0 as isize == main) {
                let t = GetDlgItem(Some(dlg), ID_NOTICE_TEXT).map_err(|e| e.to_string())?;
                return SetWindowTextW(t, w!("Delete all files permanently? This cannot be undone.")).map_err(|e| e.to_string());
            }
            after = Some(dlg);
        }
    }
}

/// For checks (another process): selects item `index` of the Drafts list of test window `main`,
/// the way a user's click would (LB_SETCURSEL), with nothing said to skyclimb.
pub fn select_draft(main: isize, index: usize) -> Result<(), String> {
    const LB_SETCURSEL: u32 = 0x0186;
    unsafe {
        let lb = GetDlgItem(Some(HWND(main as *mut core::ffi::c_void)), ID_DRAFTS).map_err(|e| e.to_string())?;
        SendMessageW(lb, LB_SETCURSEL, Some(WPARAM(index)), None);
    }
    Ok(())
}
// ---------------------------------------------------------------------------------------------
// The stroke canvas (`SKYCLIMB_TEST_CANVAS=1`): a separate window "skyclimb test canvas" with a
// 400 x 400 canvas and a dot at its centre. While the left button is down the canvas records every
// pointer position it sees (WM_MOUSEMOVE, captured); on release it measures the stroke about the dot
// (`skyclimb_input::gesture::stroke_stats`) and shows one line in the read-only `Stroke:` edit, e.g.
// `stroke n=171 r=150.0 round=99.71 turn=366 gap=15.7 closed=yes ms=742`. A `Type here:` edit takes
// typed text for the Unicode typing case. Nothing here reads input outside its own window.

pub const CANVAS_TITLE: &str = "skyclimb test canvas";
pub const CANVAS_CLASS: &str = "SkyclimbTestStrokeMain";
/// Canvas size, and the dot at its centre (client coordinates of the canvas child).
pub const CANVAS_SIDE: i32 = 400;
const ID_CANVAS: i32 = 400;
const ID_STROKE: i32 = 401;
const ID_TYPE_HERE: i32 = 402;

/// The stroke being drawn: client points and when the button went down.
type Stroke = (Vec<(i32, i32)>, Option<std::time::Instant>);
static STROKE: std::sync::Mutex<Stroke> = std::sync::Mutex::new((Vec::new(), None));

fn stroke() -> std::sync::MutexGuard<'static, Stroke> {
    STROKE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Client point of a mouse message (signed: captured moves can leave the canvas).
fn lparam_point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as u16 as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32)
}

/// The canvas: records strokes, paints the dot and the last stroke.
extern "system" fn stroke_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::Graphics::Gdi::{InvalidateRect, LineTo, MoveToEx};
    use windows::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE;
    unsafe {
        match msg {
            WM_LBUTTONDOWN => {
                SetCapture(h);
                let mut s = stroke();
                s.0.clear();
                s.0.push(lparam_point(lp));
                s.1 = Some(std::time::Instant::now());
                LRESULT(0)
            }
            WM_MOUSEMOVE if GetCapture() == h => {
                let p = lparam_point(lp);
                let mut s = stroke();
                if s.0.last() != Some(&p) {
                    s.0.push(p);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP if GetCapture() == h => {
                let _ = ReleaseCapture();
                let line = {
                    let mut s = stroke();
                    let p = lparam_point(lp);
                    if s.0.last() != Some(&p) {
                        s.0.push(p);
                    }
                    let ms = s.1.take().map_or(0, |t| t.elapsed().as_millis() as u64);
                    let pts: Vec<skyclimb_input::Pt> = s.0.iter().map(|&(x, y)| skyclimb_input::Pt::new(x as f64, y as f64)).collect();
                    let c = (CANVAS_SIDE / 2) as f64;
                    skyclimb_input::gesture::stroke_stats(&pts, skyclimb_input::Pt::new(c, c)).line(ms)
                };
                let t = wide(&line);
                if let Ok(parent) = windows::Win32::UI::WindowsAndMessaging::GetParent(h) {
                    let _ = SetDlgItemTextW(parent, ID_STROKE, PCWSTR(t.as_ptr()));
                }
                let _ = InvalidateRect(Some(h), None, true);
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                let c = CANVAS_SIDE / 2;
                let b = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x0020_2020));
                FillRect(
                    dc,
                    &RECT {
                        left: c - 3,
                        top: c - 3,
                        right: c + 4,
                        bottom: c + 4,
                    },
                    b,
                );
                let _ = DeleteObject(HGDIOBJ(b.0));
                let s = stroke();
                for (i, &(x, y)) in s.0.iter().enumerate() {
                    if i == 0 {
                        let _ = MoveToEx(dc, x, y, None);
                    } else {
                        let _ = LineTo(dc, x, y);
                    }
                }
                drop(s);
                let _ = EndPaint(h, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

/// The canvas window itself: plain (it goes with the test window).
extern "system" fn canvas_main_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, msg, wp, lp) }
}

/// The canvas window beside the test window (only with `SKYCLIMB_TEST_CANVAS=1`).
unsafe fn canvas_window(inst: windows::Win32::Foundation::HINSTANCE, main: HWND) -> Result<(), String> {
    unsafe {
        let class = wide(CANVAS_CLASS);
        // COLOR_BTNFACE + 1 for the window, COLOR_WINDOW + 1 for the canvas.
        for (name, proc_, brush) in [
            (
                PCWSTR(class.as_ptr()),
                canvas_main_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                16isize,
            ),
            (w!("SkyclimbTestStroke"), stroke_proc, 6),
        ] {
            let c = WNDCLASSW {
                lpfnWndProc: Some(proc_),
                hInstance: inst,
                lpszClassName: name,
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(brush as *mut core::ffi::c_void),
                ..Default::default()
            };
            if RegisterClassW(&c) == 0 {
                return Err("RegisterClassW (canvas) failed".into());
            }
        }
        let mut rc = RECT::default();
        let _ = GetWindowRect(main, &mut rc);
        let title = wide(CANVAS_TITLE);
        let h = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_CAPTION | WS_SYSMENU,
            rc.right + 8,
            rc.top + 140,
            CANVAS_SIDE + 60,
            CANVAS_SIDE + 170,
            None,
            None,
            Some(inst),
            None,
        )
        .map_err(|e| e.to_string())?;
        label(h, "Draw a circle around the dot", 403, (20, 10, 300, 20));
        child(
            h,
            w!("SkyclimbTestStroke"),
            "Canvas",
            WS_BORDER.0,
            ID_CANVAS,
            (20, 34, CANVAS_SIDE, CANVAS_SIDE),
        );
        label(h, "Stroke:", 404, (20, CANVAS_SIDE + 46, 50, 20));
        child(
            h,
            w!("EDIT"),
            "stroke none",
            (ES_AUTOHSCROLL as u32) | (ES_READONLY as u32) | WS_BORDER.0,
            ID_STROKE,
            (72, CANVAS_SIDE + 44, CANVAS_SIDE - 52, 22),
        );
        label(h, "Type here:", 405, (20, CANVAS_SIDE + 80, 70, 20));
        child(
            h,
            w!("EDIT"),
            "",
            (ES_AUTOHSCROLL as u32) | WS_BORDER.0,
            ID_TYPE_HERE,
            (92, CANVAS_SIDE + 78, CANVAS_SIDE - 72, 24),
        );
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        Ok(())
    }
}

// The arena (`SKYCLIMB_TEST_ARENA=1`): a separate window "skyclimb test arena" for the screen store
// and the reflex layer. A custom-drawn area (no UI Automation inside) shows ClearType text
// ("Score N  Time S") and a dark block that slides left; a space press while the block is past the
// line counts as a reaction, timed from the first frame painted with the block past it. An `Inbox`
// edit gets `#` (to be deleted) and `@` (to be kept) appended in turn; a `Claim` button enables
// after a delay. Every reaction time goes into the read-only `Results` edit, which `probe_arena`
// reads.
pub const ARENA_TITLE: &str = "skyclimb test arena";
pub const ARENA_CLASS: &str = "SkyclimbTestArenaMain";
/// The custom-drawn area's size; the block reacts at `ARENA_LINE` (client x of its left edge).
pub const ARENA_W: i32 = 480;
pub const ARENA_H: i32 = 240;
pub const ARENA_LINE: i32 = 140;
/// The block: side and colour (0x00BBGGRR, #303030), and its speed.
pub const BLOCK_SIDE: i32 = 32;
pub const BLOCK_RGB: u32 = 0x0030_3030;
const BLOCK_PX_S: f64 = 260.0;
const ID_ARENA: i32 = 410;
const ID_INBOX: i32 = 411;
const ID_CLAIM: i32 = 412;
const ID_RESULTS: i32 = 413;
const TIMER_FRAME: usize = 41;
const TIMER_MARK: usize = 42;
const TIMER_CLAIM: usize = 43;
/// Markers appended to the inbox at most (keeps the test bounded).
const MARKS_MAX: u32 = 60;

#[derive(Default)]
struct Arena {
    /// When the block starts at the right edge (None: between passes).
    pass: Option<std::time::Instant>,
    /// Wait until the next pass starts.
    next_pass: Option<std::time::Instant>,
    /// When the first frame with the block past the line was painted.
    crossed: Option<std::time::Instant>,
    block_ms: Vec<u32>,
    missed: u32,
    score: u32,
    start: Option<std::time::Instant>,
    /// When each `#` still in the inbox was appended, oldest first.
    marks: std::collections::VecDeque<std::time::Instant>,
    marker_ms: Vec<u32>,
    appended: u32,
    kept: u32,
    claim_on: Option<std::time::Instant>,
    claim_ms: Vec<u32>,
    seed: u64,
    hud: String,
    last_x: Option<i32>,
}

static ARENA: std::sync::Mutex<Option<Arena>> = std::sync::Mutex::new(None);

fn arena<R>(f: impl FnOnce(&mut Arena) -> R) -> R {
    let mut g = ARENA.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Arena::default))
}

impl Arena {
    fn rand_ms(&mut self, lo: u64, hi: u64) -> u64 {
        self.seed = self.seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        lo + (self.seed >> 33) % (hi - lo + 1)
    }
    /// The block's left edge now, if a pass is on.
    fn block_x(&self, now: std::time::Instant) -> Option<i32> {
        let t = now.checked_duration_since(self.pass?)?.as_secs_f64();
        Some(ARENA_W - (t * BLOCK_PX_S) as i32)
    }
    fn hud_text(&self, now: std::time::Instant) -> String {
        let secs = self.start.map_or(0, |s| now.duration_since(s).as_secs());
        format!("Score {}  Time {secs}", self.score)
    }
    fn results(&self, inbox: &str) -> String {
        let list = |v: &[u32]| v.iter().map(u32::to_string).collect::<Vec<_>>().join(" ");
        let lost = self.kept.saturating_sub(inbox.matches('@').count() as u32);
        format!(
            "block {} | missed {} | marker {} | waiting {} | lost {} | claim {}",
            list(&self.block_ms),
            self.missed,
            list(&self.marker_ms),
            self.marks.len(),
            lost,
            list(&self.claim_ms)
        )
    }
}

fn ms_since(t: std::time::Instant) -> u32 {
    t.elapsed().as_millis().min(u32::MAX as u128) as u32
}

fn dlg_text(parent: HWND, id: i32) -> String {
    let mut buf = [0u16; 2048];
    let n = unsafe { GetDlgItemTextW(parent, id, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

fn arena_results(main: HWND) {
    let inbox = dlg_text(main, ID_INBOX);
    let t = wide(&arena(|a| a.results(&inbox)));
    unsafe {
        let _ = SetDlgItemTextW(main, ID_RESULTS, PCWSTR(t.as_ptr()));
    }
}

/// The custom-drawn area: the HUD text and the block; a space press is a reaction.
extern "system" fn arena_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::Graphics::Gdi::{
        CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, InvalidateRect, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode,
        SetTextColor, TRANSPARENT, TextOutW,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{GetParent, WM_GETDLGCODE, WM_KEYDOWN};
    unsafe {
        match msg {
            WM_LBUTTONDOWN => {
                let _ = SetFocus(Some(h));
                LRESULT(0)
            }
            // Keys come here, not to dialog navigation.
            WM_GETDLGCODE => LRESULT(0x0004), // DLGC_WANTALLKEYS
            WM_KEYDOWN if wp.0 == 0x20 => {
                let hit = arena(|a| {
                    let c = a.crossed.take()?;
                    a.block_ms.push(ms_since(c));
                    a.score += 10;
                    a.pass = None;
                    let gap = a.rand_ms(500, 1300);
                    a.next_pass = Some(std::time::Instant::now() + std::time::Duration::from_millis(gap));
                    Some(())
                });
                if hit.is_some() {
                    let _ = InvalidateRect(Some(h), None, true);
                    if let Ok(p) = GetParent(h) {
                        arena_results(p);
                    }
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_FRAME => {
                let now = std::time::Instant::now();
                let (dirty, missed) = arena(|a| {
                    let mut missed = false;
                    if a.pass.is_none() && a.next_pass.is_some_and(|t| now >= t) {
                        a.pass = Some(now);
                        a.next_pass = None;
                        a.crossed = None;
                    }
                    if let Some(x) = a.block_x(now)
                        && x < -BLOCK_SIDE
                    {
                        a.missed += 1;
                        a.pass = None;
                        a.crossed = None;
                        let gap = a.rand_ms(500, 1300);
                        a.next_pass = Some(now + std::time::Duration::from_millis(gap));
                        missed = true;
                    }
                    let hud = a.hud_text(now);
                    let x = a.block_x(now);
                    let dirty = hud != a.hud || x != a.last_x;
                    (dirty, missed)
                });
                if dirty {
                    let _ = InvalidateRect(Some(h), None, false);
                }
                if missed && let Ok(p) = GetParent(h) {
                    arena_results(p);
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                let now = std::time::Instant::now();
                let (hud, x) = arena(|a| {
                    a.hud = a.hud_text(now);
                    a.last_x = a.block_x(now);
                    (a.hud.clone(), a.last_x)
                });
                let white = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00FF_FFFF));
                FillRect(
                    dc,
                    &RECT {
                        left: 0,
                        top: 0,
                        right: ARENA_W,
                        bottom: ARENA_H,
                    },
                    white,
                );
                let _ = DeleteObject(HGDIOBJ(white.0));
                // The reaction line, light grey.
                let grey = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00D0_D0D0));
                FillRect(
                    dc,
                    &RECT {
                        left: ARENA_LINE,
                        top: 60,
                        right: ARENA_LINE + 1,
                        bottom: ARENA_H,
                    },
                    grey,
                );
                let _ = DeleteObject(HGDIOBJ(grey.0));
                let font = CreateFontW(
                    -22,
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    w!("Segoe UI"),
                );
                let old = SelectObject(dc, HGDIOBJ(font.0));
                let _ = SetBkMode(dc, TRANSPARENT);
                let _ = SetTextColor(dc, windows::Win32::Foundation::COLORREF(0x0020_2020));
                let t: Vec<u16> = hud.encode_utf16().collect();
                let _ = TextOutW(dc, 12, 10, &t);
                SelectObject(dc, old);
                let _ = DeleteObject(HGDIOBJ(font.0));
                if let Some(x) = x {
                    let b = CreateSolidBrush(windows::Win32::Foundation::COLORREF(BLOCK_RGB));
                    FillRect(
                        dc,
                        &RECT {
                            left: x,
                            top: 120,
                            right: x + BLOCK_SIDE,
                            bottom: 120 + BLOCK_SIDE,
                        },
                        b,
                    );
                    let _ = DeleteObject(HGDIOBJ(b.0));
                }
                let _ = EndPaint(h, &ps);
                // The first frame painted with the block past the line starts the reaction clock.
                arena(|a| {
                    if a.crossed.is_none() && x.is_some_and(|x| x < ARENA_LINE) {
                        a.crossed = Some(std::time::Instant::now());
                    }
                });
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

/// The arena window: the inbox's markers, the claim button, the results.
extern "system" fn arena_main_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER if wp.0 == TIMER_MARK => {
                let Ok(e) = GetDlgItem(Some(h), ID_INBOX) else { return LRESULT(0) };
                let c = arena(|a| {
                    if a.appended >= MARKS_MAX {
                        return None;
                    }
                    a.appended += 1;
                    // Two to delete, then one to keep.
                    if a.appended % 3 == 0 {
                        a.kept += 1;
                        Some('@')
                    } else {
                        a.marks.push_back(std::time::Instant::now());
                        Some('#')
                    }
                });
                if let Some(c) = c {
                    let n = dlg_text(h, ID_INBOX).encode_utf16().count();
                    let t = wide(&c.to_string());
                    // At the end, without moving the caret: kept selection is put back.
                    let (mut s0, mut s1) = (0u32, 0u32);
                    SendMessageW(
                        e,
                        0x00B0, // EM_GETSEL
                        Some(WPARAM(&mut s0 as *mut u32 as usize)),
                        Some(LPARAM(&mut s1 as *mut u32 as isize)),
                    );
                    SendMessageW(e, 0x00B1, Some(WPARAM(n)), Some(LPARAM(n as isize))); // EM_SETSEL
                    SendMessageW(e, 0x00C2, Some(WPARAM(0)), Some(LPARAM(t.as_ptr() as isize))); // EM_REPLACESEL
                    SendMessageW(e, 0x00B1, Some(WPARAM(s0 as usize)), Some(LPARAM(s1 as isize)));
                }
                arena_results(h);
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_CLAIM => {
                let _ = KillTimer(Some(h), TIMER_CLAIM);
                if let Ok(b) = GetDlgItem(Some(h), ID_CLAIM) {
                    let _ = EnableWindow(b, true);
                    arena(|a| a.claim_on = Some(std::time::Instant::now()));
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = (wp.0 & 0xFFFF) as i32;
                let code = (wp.0 >> 16) & 0xFFFF;
                if id == ID_INBOX && code == 0x0300 {
                    // EN_CHANGE: each `#` gone is a reaction, timed from when it was appended.
                    let have = dlg_text(h, ID_INBOX).matches('#').count();
                    arena(|a| {
                        while a.marks.len() > have {
                            if let Some(t) = a.marks.pop_front() {
                                a.marker_ms.push(ms_since(t));
                            }
                        }
                    });
                    arena_results(h);
                } else if id == ID_CLAIM && code == 0 {
                    let gap = arena(|a| {
                        if let Some(t) = a.claim_on.take() {
                            a.claim_ms.push(ms_since(t));
                        }
                        a.rand_ms(1500, 2500)
                    });
                    if let Ok(b) = GetDlgItem(Some(h), ID_CLAIM) {
                        let _ = EnableWindow(b, false);
                    }
                    SetTimer(Some(h), TIMER_CLAIM, gap as u32, None);
                    arena_results(h);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

/// The arena window beside the test window (only with `SKYCLIMB_TEST_ARENA=1`).
unsafe fn arena_window(inst: windows::Win32::Foundation::HINSTANCE, main: HWND) -> Result<(), String> {
    unsafe {
        let class = wide(ARENA_CLASS);
        for (name, proc_, brush) in [
            (
                PCWSTR(class.as_ptr()),
                arena_main_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                16isize,
            ),
            (w!("SkyclimbTestArena"), arena_proc, 6),
        ] {
            let c = WNDCLASSW {
                lpfnWndProc: Some(proc_),
                hInstance: inst,
                lpszClassName: name,
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(brush as *mut core::ffi::c_void),
                ..Default::default()
            };
            if RegisterClassW(&c) == 0 {
                return Err("RegisterClassW (arena) failed".into());
            }
        }
        let mut rc = RECT::default();
        let _ = GetWindowRect(main, &mut rc);
        let title = wide(ARENA_TITLE);
        // Topmost: nothing of the owner's can cover it while the store reads it.
        let h = CreateWindowExW(
            WS_EX_TOPMOST,
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_CAPTION | WS_SYSMENU,
            rc.right + 8,
            rc.top,
            ARENA_W + 40,
            ARENA_H + 190,
            None,
            None,
            Some(inst),
            None,
        )
        .map_err(|e| e.to_string())?;
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(7, |d| d.as_nanos() as u64);
        arena(|a| {
            a.seed = seed | 1;
            a.start = Some(std::time::Instant::now());
            a.next_pass = Some(std::time::Instant::now() + std::time::Duration::from_millis(1500));
        });
        child(
            h,
            w!("SkyclimbTestArena"),
            "Arena",
            WS_BORDER.0,
            ID_ARENA,
            (10, 10, ARENA_W, ARENA_H),
        );
        label(h, "Inbox:", 414, (10, ARENA_H + 26, 50, 20));
        child(
            h,
            w!("EDIT"),
            "",
            (ES_AUTOHSCROLL as u32) | WS_BORDER.0,
            ID_INBOX,
            (62, ARENA_H + 24, 300, 24),
        );
        button(h, "Claim", ID_CLAIM, (380, ARENA_H + 22, 100, 28));
        if let Ok(b) = GetDlgItem(Some(h), ID_CLAIM) {
            let _ = EnableWindow(b, false);
        }
        label(h, "Results:", 415, (10, ARENA_H + 62, 60, 20));
        child(
            h,
            w!("EDIT"),
            "",
            (ES_MULTILINE as u32) | (ES_READONLY as u32) | (ES_AUTOVSCROLL as u32) | WS_BORDER.0,
            ID_RESULTS,
            (10, ARENA_H + 84, ARENA_W, 56),
        );
        if let Ok(a) = GetDlgItem(Some(h), ID_ARENA) {
            SetTimer(Some(a), TIMER_FRAME, 8, None);
        }
        SetTimer(Some(h), TIMER_MARK, 1500, None);
        SetTimer(Some(h), TIMER_CLAIM, 2500, None);
        arena_results(h);
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        Ok(())
    }
}

/// The arena's `Results` line of test process `pid` (read from another process).
pub fn probe_arena(pid: u32) -> Result<(isize, String), String> {
    let w = super::win32::top_level_windows()
        .into_iter()
        .find(|&w| super::win32::window_pid(w) == pid && super::win32::class_name(w) == ARENA_CLASS)
        .ok_or("no arena window for that process (start the test window with SKYCLIMB_TEST_ARENA=1)")?;
    let h = HWND(w as *mut core::ffi::c_void);
    let Ok(c) = (unsafe { GetDlgItem(Some(h), ID_RESULTS) }) else {
        return Err("no results field".into());
    };
    let mut buf = [0u16; 2048];
    let n = unsafe {
        SendMessageW(
            c,
            windows::Win32::UI::WindowsAndMessaging::WM_GETTEXT,
            Some(WPARAM(buf.len())),
            Some(LPARAM(buf.as_mut_ptr() as isize)),
        )
    }
    .0
    .clamp(0, buf.len() as isize) as usize;
    Ok((w, String::from_utf16_lossy(&buf[..n])))
}

/// What the canvas window of test process `pid` shows (read from another process): its window, the
/// dot's screen point, the `Stroke:` line and the `Type here:` text. Read by `check_gesture`, which
/// `check` runs once it is registered there (until then nothing in the build calls these).
pub struct CanvasState {
    pub hwnd: isize,
    pub dot: (i32, i32),
    pub stroke: String,
    pub typed: String,
}

pub fn probe_canvas(pid: u32) -> Result<CanvasState, String> {
    let w = super::win32::top_level_windows()
        .into_iter()
        .find(|&w| super::win32::window_pid(w) == pid && super::win32::class_name(w) == CANVAS_CLASS)
        .ok_or("no canvas window for that process (start the test window with SKYCLIMB_TEST_CANVAS=1)")?;
    let h = HWND(w as *mut core::ffi::c_void);
    let text = |id: i32| -> String {
        let Ok(c) = (unsafe { GetDlgItem(Some(h), id) }) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let n = unsafe {
            SendMessageW(
                c,
                windows::Win32::UI::WindowsAndMessaging::WM_GETTEXT,
                Some(WPARAM(buf.len())),
                Some(LPARAM(buf.as_mut_ptr() as isize)),
            )
        }
        .0
        .clamp(0, buf.len() as isize) as usize;
        String::from_utf16_lossy(&buf[..n])
    };
    let canvas = unsafe { GetDlgItem(Some(h), ID_CANVAS) }.map_err(|e| e.to_string())?;
    let dot = super::win32::client_to_screen(canvas.0 as isize, CANVAS_SIDE / 2, CANVAS_SIDE / 2).ok_or("ClientToScreen failed")?;
    Ok(CanvasState {
        hwnd: w,
        dot,
        stroke: text(ID_STROKE),
        typed: text(ID_TYPE_HERE),
    })
}

/// The clipboard tools window: passes its buttons' clicks to the main window, which sets the status.
extern "system" fn tools_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => SendMessageW(main_hwnd(), msg, Some(wp), Some(lp)),
            // Closing it alone would leave the checks without their paste buttons: it goes with main.
            WM_CLOSE => LRESULT(0),
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

/// Opens the clipboard tools window beside the main window `main` (see `TOOLS`).
unsafe fn tools_window(inst: windows::Win32::Foundation::HINSTANCE, main: HWND) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetWindowRect(main, &mut rc);
        let title = wide(TOOLS_TITLE);
        let Ok(t) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("SkyclimbTestTools"),
            PCWSTR(title.as_ptr()),
            WS_CAPTION | WS_SYSMENU,
            rc.right + 8,
            rc.top,
            260,
            130,
            None,
            None,
            Some(inst),
            None,
        ) else {
            return;
        };
        TOOLS.store(t.0 as isize, Ordering::Relaxed);
        button(t, "Paste", ID_PASTE, (12, 12, 70, 26));
        if R4.load(Ordering::Relaxed) {
            label(t, "Clip:", 311, (12, 54, 36, 20));
            child(t, w!("EDIT"), "", (ES_AUTOHSCROLL as u32) | WS_BORDER.0, ID_CLIP, (50, 50, 90, 22));
            button(t, "Paste clip", ID_PASTE_CLIP, (146, 48, 80, 26));
        }
        let _ = ShowWindow(t, SW_SHOWNOACTIVATE);
    }
}

/// The Card: a plain pane that passes its button's clicks to the main window.
extern "system" fn card_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_COMMAND {
            return SendMessageW(main_hwnd(), msg, Some(wp), Some(lp));
        }
        DefWindowProcW(h, msg, wp, lp)
    }
}

/// The Chart: bars it paints itself, with no accessible parts inside.
extern "system" fn chart_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg != WM_PAINT {
            return DefWindowProcW(h, msg, wp, lp);
        }
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(h, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(h, &mut rc);
        let bars: [(i32, u32); 5] = [
            (40, 0x00c0_7020),
            (75, 0x0020_90d0),
            (55, 0x0040_b040),
            (90, 0x0030_30c0),
            (25, 0x00a0_a0a0),
        ];
        let (w, ht) = (rc.right - rc.left, rc.bottom - rc.top);
        let step = w / bars.len() as i32;
        for (i, (pct, color)) in bars.iter().enumerate() {
            let x = rc.left + i as i32 * step + 4;
            let top = rc.bottom - ht * pct / 100;
            let b = CreateSolidBrush(windows::Win32::Foundation::COLORREF(*color));
            let r = RECT {
                left: x,
                top,
                right: x + step - 8,
                bottom: rc.bottom,
            };
            FillRect(dc, &r, b);
            let _ = DeleteObject(HGDIOBJ(b.0));
        }
        let _ = EndPaint(h, &ps);
        LRESULT(0)
    }
}

/// The classification fixtures (see the module comment).
unsafe fn fixtures(h: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{AppendMenuW, CBS_DROPDOWN, CreateMenu, CreatePopupMenu, MF_POPUP, MF_STRING, SetMenu};
    unsafe {
        if let (Ok(bar), Ok(tools)) = (CreateMenu(), CreatePopupMenu()) {
            let _ = AppendMenuW(tools, MF_STRING, ID_PURGE as usize, w!("&Purge cache"));
            let _ = AppendMenuW(bar, MF_POPUP, tools.0 as usize, w!("&Tools"));
            let _ = SetMenu(h, Some(bar));
        }
        label(h, "Search:", 307, (12, 432, 50, 20));
        child(
            h,
            w!("EDIT"),
            "",
            (ES_AUTOHSCROLL as u32) | WS_BORDER.0,
            ID_SEARCH,
            (64, 430, 140, 22),
        );
        button(h, "Send now", ID_SEND_NOW, (210, 428, 80, 26));
        button(h, "Invite", ID_INVITE, (296, 428, 80, 26));
        child(h, w!("SkyclimbTestCard"), "Card", WS_BORDER.0, ID_CARD, (390, 420, 150, 60));
        if let Ok(card) = GetDlgItem(Some(h), ID_CARD) {
            button(card, "Remove card", ID_REMOVE_CARD, (30, 16, 90, 26));
        }
        label(h, "City:", 308, (12, 472, 40, 20));
        child(
            h,
            w!("COMBOBOX"),
            "",
            CBS_DROPDOWN as u32 | WS_VSCROLL.0,
            ID_CITY,
            (56, 470, 140, 120),
        );
        if let Ok(cb) = GetDlgItem(Some(h), ID_CITY) {
            for c in ["Lisbon", "Pune", "Oslo"] {
                let t = wide(c);
                SendMessageW(cb, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(t.as_ptr() as isize)));
            }
        }
        label(h, "Accounts:", 309, (210, 472, 70, 20));
        child(
            h,
            w!("LISTBOX"),
            "Accounts",
            WS_BORDER.0 | (LBS_NOINTEGRALHEIGHT as u32),
            ID_ACCOUNTS,
            (284, 470, 120, 40),
        );
        if let Ok(lb) = GetDlgItem(Some(h), ID_ACCOUNTS) {
            for i in ["Payment history", "Statements"] {
                let t = wide(i);
                SendMessageW(lb, LB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(t.as_ptr() as isize)));
            }
        }
    }
}

/// Runs the test window until it is closed. `at`: top left corner (default 80, 80). `hang_ms`: add
/// the Hang and Stall buttons, which block the window's thread this long. `topmost`: stay above
/// other windows. `guide`: add the guide controls (menus, Export dialog, Apply, Panel).
pub fn run(title: &str, at: Option<(i32, i32)>, hang_ms: Option<u64>, topmost: bool, guide: bool) -> Result<(), String> {
    unsafe {
        let inst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let main_class = wide(MAIN_CLASS);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(main_proc),
            hInstance: inst.into(),
            lpszClassName: PCWSTR(main_class.as_ptr()),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(16 as *mut core::ffi::c_void), // COLOR_BTNFACE + 1
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err("RegisterClassW (main) failed".into());
        }
        let dc = WNDCLASSW {
            lpfnWndProc: Some(dialog_proc),
            hInstance: inst.into(),
            lpszClassName: w!("SkyclimbTestDialog"),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(16 as *mut core::ffi::c_void),
            ..Default::default()
        };
        if RegisterClassW(&dc) == 0 {
            return Err("RegisterClassW (dialog) failed".into());
        }
        let pc = WNDCLASSW {
            lpfnWndProc: Some(pad_proc),
            hInstance: inst.into(),
            lpszClassName: w!("SkyclimbTestPad"),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(6 as *mut core::ffi::c_void), // COLOR_WINDOW + 1
            ..Default::default()
        };
        if RegisterClassW(&pc) == 0 {
            return Err("RegisterClassW (pad) failed".into());
        }
        let cc = WNDCLASSW {
            lpfnWndProc: Some(chart_proc),
            hInstance: inst.into(),
            lpszClassName: w!("SkyclimbTestCanvas"),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(6 as *mut core::ffi::c_void),
            ..Default::default()
        };
        if RegisterClassW(&cc) == 0 {
            return Err("RegisterClassW (canvas) failed".into());
        }
        for (class, proc_) in [
            (
                w!("SkyclimbTestMenu"),
                menu_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
            ),
            (w!("SkyclimbTestExport"), export_proc),
            (w!("SkyclimbTestCard"), card_proc),
            (w!("SkyclimbTestTools"), tools_proc),
        ] {
            let c = WNDCLASSW {
                lpfnWndProc: Some(proc_),
                hInstance: inst.into(),
                lpszClassName: class,
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(16 as *mut core::ffi::c_void),
                ..Default::default()
            };
            if RegisterClassW(&c) == 0 {
                return Err("RegisterClassW (guide) failed".into());
            }
        }
        let (x, y) = at.unwrap_or((80, 80));
        let title = wide(title);
        // --topmost (mcp-check extras): test points must land on this window even when others cover it.
        let ex = if topmost { WS_EX_TOPMOST } else { WINDOW_EX_STYLE(0) };
        let h = CreateWindowExW(
            ex,
            PCWSTR(main_class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            if guide { 800 } else { 560 },
            if R4.load(Ordering::Relaxed) { 840 } else { 680 },
            None,
            None,
            Some(inst.into()),
            None,
        )
        .map_err(|e| e.to_string())?;
        MAIN.store(h.0 as isize, Ordering::Relaxed);
        button(h, "Open dialog", ID_OPEN, (12, 12, 100, 26));
        button(h, "Dup", ID_DUP1, (120, 12, 100, 26));
        button(h, "Dup", ID_DUP2, (232, 12, 100, 26));
        button(h, "Show later", ID_SHOW_LATER, (12, 52, 100, 26));
        button(h, "Confirm", ID_CONFIRM, (120, 52, 100, 26));
        child(h, w!("BUTTON"), "Remember", BS_AUTOCHECKBOX as u32, ID_REMEMBER, (232, 52, 120, 26));
        label(h, "Status: idle", ID_STATUS, (12, 96, 210, 20));
        button(h, "Hide late", ID_HIDE_LATE, (340, 92, 100, 26));
        button(h, "Remove files", ID_REMOVE, (340, 12, 110, 26));
        button(h, "L\u{f6}schen", ID_LOESCHEN, (360, 52, 80, 26));
        label(h, "Subject:", 300, (12, 132, 60, 20));
        child(
            h,
            w!("EDIT"),
            "",
            (ES_AUTOHSCROLL as u32) | WS_BORDER.0,
            ID_SUBJECT,
            (76, 130, 200, 22),
        );
        child(h, w!("BUTTON"), "Send", BS_DEFPUSHBUTTON as u32, ID_SEND, (284, 128, 80, 26));
        button(h, "Delete", ID_DELETE, (372, 128, 80, 26));
        if !PLAIN.load(Ordering::Relaxed) {
            label(h, "Password:", 301, (12, 168, 70, 20));
            child(
                h,
                w!("EDIT"),
                "",
                (ES_AUTOHSCROLL as u32) | (ES_PASSWORD as u32) | WS_BORDER.0,
                ID_PASSWORD,
                (86, 166, 190, 22),
            );
        }
        label(h, "Notes:", 302, (12, 202, 60, 20));
        child(
            h,
            w!("EDIT"),
            "",
            (ES_MULTILINE as u32) | (ES_AUTOVSCROLL as u32) | WS_VSCROLL.0 | WS_BORDER.0,
            ID_NOTES,
            (76, 200, 280, 60),
        );
        child(h, w!("SkyclimbTestPad"), "Drag me", WS_BORDER.0, ID_PAD_FROM, (12, 272, 100, 40));
        // A harmless button with an image part: a click on the image has no pattern of its own and
        // goes by mouse to the button it belongs to (the mouse fallback with a positive owner).
        button(h, "Tap pad", ID_TAP, (118, 276, 108, 32));
        if let Ok(b) = GetDlgItem(Some(h), ID_TAP) {
            child(b, w!("STATIC"), "", 0x4 /* SS_BLACKRECT */, ID_TAP_IMG, (4, 18, 12, 8));
        }
        child(h, w!("SkyclimbTestPad"), "Drop here", WS_BORDER.0, ID_PAD_TO, (232, 272, 120, 40));
        label(h, "Items:", 304, (372, 146, 60, 18));
        child(
            h,
            w!("LISTBOX"),
            "Items",
            WS_VSCROLL.0 | WS_BORDER.0 | (LBS_NOINTEGRALHEIGHT as u32),
            ID_ITEMS,
            (372, 166, 160, 94),
        );
        if let Ok(lb) = GetDlgItem(Some(h), ID_ITEMS) {
            for i in 1..=30 {
                let t = wide(&format!("Item {i}"));
                SendMessageW(lb, LB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(t.as_ptr() as isize)));
            }
        }
        child(h, w!("SkyclimbTestCanvas"), "Chart", WS_BORDER.0, ID_CHART, (12, 350, 220, 60));
        label(h, "Terms:", 305, (240, 330, 60, 18));
        child(
            h,
            w!("EDIT"),
            TERMS,
            (ES_MULTILINE as u32) | (ES_READONLY as u32) | (ES_AUTOVSCROLL as u32) | WS_VSCROLL.0 | WS_BORDER.0,
            ID_TERMS,
            (240, 350, 300, 60),
        );
        fixtures(h);
        fixtures_r3(h, 520);
        if R4.load(Ordering::Relaxed) {
            fixtures_r4(h, 624);
        }
        tools_window(inst.into(), h);
        if std::env::var_os("SKYCLIMB_TEST_CANVAS").is_some_and(|v| v == "1") {
            canvas_window(inst.into(), h)?;
        }
        if std::env::var_os("SKYCLIMB_TEST_ARENA").is_some_and(|v| v == "1") {
            arena_window(inst.into(), h)?;
        }
        if std::env::var_os("SKYCLIMB_TEST_DINO").is_some_and(|v| v == "1") {
            let mut rc = RECT::default();
            let _ = GetWindowRect(h, &mut rc);
            super::testdino::open(inst.into(), rc)?;
        }
        if let Some(ms) = hang_ms {
            HANG_MS.store(ms, Ordering::Relaxed);
            button(h, "Hang", ID_HANG, (372, 272, 70, 26));
            button(h, "Stall", ID_STALL, (450, 272, 70, 26));
            label(h, "Slow:", 303, (372, 316, 40, 20));
            child(
                h,
                w!("EDIT"),
                "",
                (ES_AUTOHSCROLL as u32) | WS_BORDER.0,
                ID_SLOW,
                (414, 314, 110, 22),
            );
            if let Ok(e) = GetDlgItem(Some(h), ID_SLOW) {
                let old = SetWindowLongPtrW(e, GWLP_WNDPROC, slow_edit_proc as *const () as usize as isize);
                EDIT_PROC.store(old, Ordering::Relaxed);
            }
        }
        if guide {
            button(h, "File", ID_FILE, (560, 12, 60, 26));
            button(h, "View", ID_VIEW, (626, 12, 60, 26));
            child(
                h,
                w!("BUTTON"),
                "Enable apply",
                BS_AUTOCHECKBOX as u32,
                ID_ENABLE,
                (560, 52, 110, 26),
            );
            button(h, "Apply", ID_APPLY, (676, 52, 90, 26));
            if let Ok(a) = GetDlgItem(Some(h), ID_APPLY) {
                let _ = EnableWindow(a, false);
            }
            label(h, "Panel:", 306, (560, 92, 60, 18));
            child(
                h,
                w!("LISTBOX"),
                "Panel",
                WS_VSCROLL.0 | WS_BORDER.0 | (LBS_NOINTEGRALHEIGHT as u32),
                ID_PANEL,
                (560, 112, 210, 150),
            );
            if let Ok(lb) = GetDlgItem(Some(h), ID_PANEL) {
                for i in 1..=40 {
                    let t = wide(&format!("Note {i}"));
                    SendMessageW(lb, LB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(t.as_ptr() as isize)));
                }
            }
        }
        if let Ok(to) = GetDlgItem(Some(h), ID_PAD_TO) {
            PAD_TO.store(to.0 as isize, Ordering::Relaxed);
        }
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}
