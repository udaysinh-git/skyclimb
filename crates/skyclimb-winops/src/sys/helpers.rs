use super::*;
const RIGHTS: u32 = DESKTOP_CREATEWINDOW.0 | DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0 | DESKTOP_ENUMERATE.0 | DESKTOP_CREATEMENU.0;
/// Never switch the interactive desktop. Run on a fresh thread with no hooks or windows.
pub(crate) fn desktop<T>(name: &str, create: bool, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    unsafe {
        let previous = GetThreadDesktop(GetCurrentThreadId()).map_err(err)?;
        let n = HSTRING::from(name);
        let d = if create {
            CreateDesktopW(&n, None, None, DESKTOP_CONTROL_FLAGS(0), RIGHTS, None)
        } else {
            OpenDesktopW(&n, DESKTOP_CONTROL_FLAGS(0), false, RIGHTS)
        }
        .map_err(err)?;
        let result = SetThreadDesktop(d).map_err(err).and_then(|_| aware(f));
        let _ = SetThreadDesktop(previous);
        let _ = CloseDesktop(d);
        result
    }
}
unsafe extern "system" fn proc(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_DESTROY => PostQuitMessage(0),
            WM_TIMER => {
                let _ = DestroyWindow(w);
            }
            WM_DPICHANGED => {
                let r = *(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    w,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            _ => return DefWindowProcW(w, msg, wp, lp),
        }
        LRESULT(0)
    }
}
pub fn testwindow(title: &str) -> Result<(), String> {
    let title = title.to_owned();
    std::thread::spawn(move || {
        let run = || unsafe {
            let cls = w!("SkyclimbWinopsTest");
            let instance = HINSTANCE(GetModuleHandleW(None).map_err(err)?.0);
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance,
                lpszClassName: cls,
                hbrBackground: HBRUSH(6 as _),
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                return Err(last());
            }
            let w = CreateWindowExW(
                WS_EX_APPWINDOW,
                cls,
                &HSTRING::from(&title),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                640,
                480,
                None,
                None,
                Some(instance),
                None,
            )
            .map_err(err)?;
            if SetTimer(Some(w), 1, 60000, None) == 0 {
                return Err(last());
            }
            let _ = ShowWindow(w, SW_SHOWNOACTIVATE);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            Ok(())
        };
        if let Ok(name) = std::env::var("SKYCLIMB_TEST_DESKTOP") {
            desktop(&name, false, run)
        } else {
            aware(run)
        }
    })
    .join()
    .map_err(|_| "window thread failed")?
}
