//! RegisterHotKey on a dedicated thread with its own message queue.

use std::sync::mpsc;
use std::thread::JoinHandle;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY, WM_QUIT};

pub const MOD_ALT: u32 = 0x1;
pub const MOD_CONTROL: u32 = 0x2;
pub const MOD_SHIFT: u32 = 0x4;
pub const MOD_WIN: u32 = 0x8;
const MOD_NOREPEAT: u32 = 0x4000;
const ERROR_HOTKEY_ALREADY_REGISTERED: i32 = 1409;

pub struct HotkeyThread {
    tid: u32,
    join: Option<JoinHandle<()>>,
}

impl Drop for HotkeyThread {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Registration failure for key `index`: (index, already taken by another program, message).
pub type RegisterError = (usize, bool, String);

/// Register each (modifiers, vk) as a thread hotkey; `on_hotkey(index)` runs on the hotkey thread.
pub fn spawn(keys: Vec<(u32, u32)>, mut on_hotkey: Box<dyn FnMut(usize) + Send>) -> Result<HotkeyThread, RegisterError> {
    let (tx, rx) = mpsc::sync_channel::<Result<u32, RegisterError>>(1);
    let join = std::thread::Builder::new()
        .name("skyclimb-stop-hotkey".into())
        .spawn(move || {
            let mut msg = MSG::default();
            unsafe {
                // Create the message queue before anyone can post WM_QUIT to it.
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            }
            let mut registered = Vec::new();
            for (i, (mods, vk)) in keys.iter().enumerate() {
                let r = unsafe { RegisterHotKey(None, i as i32 + 1, HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT), *vk) };
                if let Err(e) = r {
                    for id in &registered {
                        let _ = unsafe { UnregisterHotKey(None, *id) };
                    }
                    let taken = e.code().0 == (0x8007_0000u32 as i32 | ERROR_HOTKEY_ALREADY_REGISTERED);
                    let _ = tx.send(Err((i, taken, e.to_string())));
                    return;
                }
                registered.push(i as i32 + 1);
            }
            let _ = tx.send(Ok(unsafe { GetCurrentThreadId() }));
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    if msg.message == WM_HOTKEY && msg.wParam.0 >= 1 {
                        on_hotkey(msg.wParam.0 - 1);
                    }
                }
                for id in &registered {
                    let _ = UnregisterHotKey(None, *id);
                }
            }
        })
        .map_err(|e| (0, false, e.to_string()))?;
    match rx.recv() {
        Ok(Ok(tid)) => Ok(HotkeyThread { tid, join: Some(join) }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => Err((0, false, "hotkey thread exited during setup".into())),
    }
}
