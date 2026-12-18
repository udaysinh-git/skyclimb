//! Raw Input on a hidden message-only window with RIDEV_INPUTSINK, on its own thread.
//!
//! Raw input is per process and per usage: registering here replaces any other raw input
//! registration for keyboard and mouse elsewhere in the same process.

use super::id;
use crate::takeover::RawSample;
use std::cell::RefCell;
use std::mem::size_of;
use std::sync::mpsc;
use std::thread::JoinHandle;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_DESTROY, WM_INPUT, WNDCLASSW,
};
use windows::core::w;

type Callback = Box<dyn FnMut(RawSample) + Send>;

thread_local! {
    static CALLBACK: RefCell<Option<Callback>> = RefCell::new(None);
}

pub struct RawThread {
    hwnd: isize,
    join: Option<JoinHandle<()>>,
}

impl Drop for RawThread {
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(Some(super::hwnd(self.hwnd)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

const DEVICES: [(u16, u16); 4] = [(0x01, 0x02), (0x01, 0x06), (0x0D, 0x04), (0x0D, 0x02)];

fn register(h: HWND, remove: bool) -> Result<(), String> {
    let flags = if remove { RIDEV_REMOVE } else { RIDEV_INPUTSINK };
    let target = if remove { HWND::default() } else { h };
    let dev = |(page, usage): (u16, u16)| RAWINPUTDEVICE {
        usUsagePage: page,
        usUsage: usage,
        dwFlags: flags,
        hwndTarget: target,
    };
    let size = size_of::<RAWINPUTDEVICE>() as u32;
    // Keyboard and mouse are required; touch screen and pen digitizers are best effort.
    unsafe { RegisterRawInputDevices(&[dev(DEVICES[0]), dev(DEVICES[1])], size).map_err(|e| e.to_string())? };
    for d in &DEVICES[2..] {
        let _ = unsafe { RegisterRawInputDevices(&[dev(*d)], size) };
    }
    Ok(())
}

fn parse(lparam: LPARAM) -> Option<RawSample> {
    unsafe {
        let h = HRAWINPUT(lparam.0 as *mut _);
        let header = size_of::<RAWINPUTHEADER>() as u32;
        let mut size = 0u32;
        GetRawInputData(h, RID_INPUT, None, &mut size, header);
        let bytes = (size as usize).max(size_of::<RAWINPUT>());
        let mut buf = vec![0u64; bytes.div_ceil(8)];
        let got = GetRawInputData(h, RID_INPUT, Some(buf.as_mut_ptr().cast()), &mut size, header);
        if got == u32::MAX || got == 0 {
            return None;
        }
        let raw = &*(buf.as_ptr() as *const RAWINPUT);
        let device = !raw.header.hDevice.0.is_null();
        match raw.header.dwType {
            1 => {
                let k = raw.data.keyboard;
                Some(RawSample::Key {
                    vk: k.VKey,
                    make: k.MakeCode,
                    flags: k.Flags,
                    device,
                    extra: k.ExtraInformation,
                })
            }
            0 => {
                let m = raw.data.mouse;
                let b = m.Anonymous.Anonymous;
                Some(RawSample::Mouse {
                    flags: m.usFlags.0,
                    buttons: b.usButtonFlags,
                    dx: m.lLastX,
                    dy: m.lLastY,
                    device,
                    extra: m.ulExtraInformation,
                })
            }
            _ => Some(RawSample::Hid { device }),
        }
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_INPUT => {
            if let Some(s) = parse(l) {
                CALLBACK.with(|c| {
                    if let Some(cb) = c.borrow_mut().as_mut() {
                        cb(s)
                    }
                });
            }
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(h) };
            return LRESULT(0);
        }
        WM_DESTROY => {
            let _ = register(h, true);
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }
    // WM_INPUT must reach DefWindowProc so the system frees the raw input data.
    unsafe { DefWindowProcW(h, msg, w, l) }
}

pub fn spawn(cb: Callback) -> Result<RawThread, String> {
    let (tx, rx) = mpsc::sync_channel::<Result<isize, String>>(1);
    let join = std::thread::Builder::new()
        .name("skyclimb-rawinput".into())
        .spawn(move || {
            CALLBACK.with(|c| *c.borrow_mut() = Some(cb));
            let created = (|| unsafe {
                let inst = HINSTANCE(GetModuleHandleW(None).map_err(|e| e.to_string())?.0);
                let cls = w!("SkyclimbInputRawSink");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: inst,
                    lpszClassName: cls,
                    ..Default::default()
                };
                RegisterClassW(&wc); // fails harmlessly when the class already exists
                let h = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    cls,
                    None,
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    Some(inst),
                    None,
                )
                .map_err(|e| e.to_string())?;
                if let Err(e) = register(h, false) {
                    let _ = DestroyWindow(h);
                    return Err(format!("RegisterRawInputDevices failed: {e}"));
                }
                Ok(id(h))
            })();
            let ok = created.is_ok();
            let _ = tx.send(created);
            if !ok {
                return;
            }
            let mut msg = MSG::default();
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    DispatchMessageW(&msg);
                }
            }
            CALLBACK.with(|c| *c.borrow_mut() = None);
        })
        .map_err(|e| e.to_string())?;
    match rx.recv() {
        Ok(Ok(hwnd)) => Ok(RawThread { hwnd, join: Some(join) }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => Err("raw input thread exited during setup".into()),
    }
}
