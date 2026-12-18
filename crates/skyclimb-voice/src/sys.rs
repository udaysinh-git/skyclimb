//! Every `unsafe` call in the crate outside the pop-up window (`popup.rs`) and the sounds
//! (`cues.rs`) lives here: input provenance, the job object that takes the Claude Code child down
//! with this process, hotkey claims, pipes, the console key reader and the memory and CPU-time
//! queries used by `bench`.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey};
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub mods: u32,
    pub vk: u32,
}

/// The input message being handled came from a real device (keyboard, mouse, touch), not from
/// SendInput or another program. Must be called while handling that message.
pub fn real_input() -> bool {
    use windows::Win32::UI::Input::{GetCurrentInputMessageSource, IMO_HARDWARE, INPUT_MESSAGE_SOURCE};
    let mut src = INPUT_MESSAGE_SOURCE::default();
    // SAFETY: fills a plain struct about the message this thread is handling.
    let ok = unsafe { GetCurrentInputMessageSource(&mut src) }.is_ok();
    // SAFETY: reads this thread's last message's extra info; skyclimb's own injected input carries a signature.
    let extra = unsafe { windows::Win32::UI::WindowsAndMessaging::GetMessageExtraInfo() }.0 as usize as u32;
    ok && src.originId == IMO_HARDWARE && (extra >> 16) != 0x5C1B
}

/// The signed-in user's display name ("Uday Sinh"), when Windows has one.
pub fn display_name() -> Option<String> {
    use windows::Win32::Security::Authentication::Identity::{GetUserNameExW, NameDisplay};
    let mut buf = [0u16; 256];
    let mut n = buf.len() as u32;
    // SAFETY: the buffer and its length in characters are passed together.
    let ok = unsafe { GetUserNameExW(NameDisplay, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut n) };
    if ok == 0 || n == 0 || n as usize > buf.len() {
        return None;
    }
    let s = String::from_utf16_lossy(&buf[..n as usize]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// The local time as a short spoken line ("It's 4:05 PM.").
pub fn time_of_day() -> String {
    // SAFETY: no arguments; fills and returns a plain struct.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    clock_line(t.wHour, t.wMinute)
}

fn clock_line(hour: u16, minute: u16) -> String {
    let h12 = match hour % 12 {
        0 => 12,
        h => h,
    };
    let half = if hour < 12 { "AM" } else { "PM" };
    format!("It's {h12}:{minute:02} {half}.")
}

#[cfg(test)]
mod clock_tests {
    #[test]
    fn clock_lines_read_plainly() {
        assert_eq!(super::clock_line(0, 5), "It's 12:05 AM.");
        assert_eq!(super::clock_line(12, 0), "It's 12:00 PM.");
        assert_eq!(super::clock_line(16, 30), "It's 4:30 PM.");
    }
}

/// The foreground window now, as a number (0 when there is none).
pub fn foreground() -> isize {
    // SAFETY: no arguments; returns a handle that is only compared.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as isize
}

/// Explorer's taskbar exists (the tray icon has somewhere to go). Looks up the class only.
pub fn taskbar_present() -> bool {
    // SAFETY: a lookup by class name; the handle is only tested.
    unsafe { windows::Win32::UI::WindowsAndMessaging::FindWindowW(windows::core::w!("Shell_TrayWnd"), PCWSTR::null()) }
        .is_ok_and(|h| !h.0.is_null())
}

/// The window in front shows a text caret: a text field has the keyboard focus. Reads only the
/// caret flags of the window's input thread, never its text or title. Apps that draw their own
/// caret say no; "type ..." then goes to the model as a request, as before.
pub fn caret_in_front() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId};
    let fg = windows::Win32::Foundation::HWND(foreground() as *mut core::ffi::c_void);
    if fg.0.is_null() {
        return false;
    }
    // SAFETY: reads the thread id of a window handle and that thread's GUI state into a local.
    unsafe {
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gi = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        tid != 0 && GetGUIThreadInfo(tid, &mut gi).is_ok() && !gi.hwndCaret.0.is_null()
    }
}

/// This pop-up's pairing secret for its engine: 32 random bytes from the system generator, as hex,
/// made once. It reaches the engine only through the `env` block of the MCP config file Claude
/// Code reads (removed when the pop-up ends), never through a command line or Claude Code's own
/// environment.
pub fn pair_secret() -> &'static str {
    static S: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    S.get_or_init(|| {
        use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
        let mut b = [0u8; 32];
        // SAFETY: the buffer outlives the call.
        let r = unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        assert!(r.is_ok(), "BCryptGenRandom failed: {r:?}");
        b.iter().map(|x| format!("{x:02x}")).collect()
    })
}

/// A random number from the system generator (challenge codes).
pub fn random_u32() -> u32 {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut b = [0u8; 4];
    // SAFETY: the buffer outlives the call.
    let r = unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(r.is_ok(), "BCryptGenRandom failed: {r:?}");
    u32::from_le_bytes(b)
}

/// Puts a pipe client handle in non-blocking mode, so every read and write keeps a deadline.
pub fn pipe_nowait(f: &std::fs::File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::System::Pipes::{NAMED_PIPE_MODE, PIPE_NOWAIT, PIPE_READMODE_BYTE, SetNamedPipeHandleState};
    let mode = NAMED_PIPE_MODE(PIPE_READMODE_BYTE.0 | PIPE_NOWAIT.0);
    // SAFETY: the handle is a live pipe client handle owned by `f`; the mode outlives the call.
    unsafe { SetNamedPipeHandleState(HANDLE(f.as_raw_handle()), Some(&mode), None, None) }.is_ok()
}

/// Bytes waiting in the pipe, or None when the server has gone.
pub fn pipe_available(f: &std::fs::File) -> Option<u32> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::System::Pipes::PeekNamedPipe;
    let mut n = 0u32;
    // SAFETY: the handle is a live pipe handle owned by `f`; `n` outlives the call.
    unsafe { PeekNamedPipe(HANDLE(f.as_raw_handle()), None, 0, None, Some(&mut n), None) }
        .ok()
        .map(|_| n)
}

/// The full path of the program serving the named pipe `f` is connected to ("" when unknown).
pub fn pipe_server_image(f: &std::fs::File) -> String {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
    let mut pid = 0u32;
    // SAFETY: the handle is a live pipe client handle owned by `f`.
    if unsafe { GetNamedPipeServerProcessId(HANDLE(f.as_raw_handle()), &mut pid) }.is_err() || pid == 0 {
        return String::new();
    }
    process_image(pid)
}

/// The full path of process `pid`'s program ("" when it is gone or cannot be read).
pub fn process_image(pid: u32) -> String {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    // SAFETY: query-only process handle, closed below; the buffer outlives the call.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(h);
        if ok {
            String::from_utf16_lossy(&buf[..n as usize])
        } else {
            String::new()
        }
    }
}

/// Reads a user-level environment variable (HKCU\\Environment) as the shell would see it in a
/// new session. Used for keys set after this process started; the value is never logged.
pub fn user_env(name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
    let sub: Vec<u16> = "Environment".encode_utf16().chain(Some(0)).collect();
    let val: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut len: u32 = 0;
    // SAFETY: first call asks for the size only; second call writes at most `len` bytes into a
    // buffer of that size.
    unsafe {
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
        if RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            flags,
            None,
            None,
            Some(&mut len),
        )
        .is_err()
            || len < 2
        {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        if RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            flags,
            None,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut len),
        )
        .is_err()
        {
            return None;
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]);
        if s.trim().is_empty() { None } else { Some(s) }
    }
}

fn hotkey_claim_name(h: Hotkey) -> Vec<u16> {
    // Same name as the engine's (skyclimb sys::win32::claim_hotkey): modifier bits and virtual key.
    format!("Local\\skyclimb-hotkey-{}-{:x}", h.mods & 0xF, h.vk)
        .encode_utf16()
        .chain(Some(0))
        .collect()
}

/// Marks a global hotkey as held by this process until it exits (a named mutex, leaked on purpose).
pub fn claim_hotkey(h: Hotkey) {
    use windows::Win32::System::Threading::CreateMutexW;
    let name = hotkey_claim_name(h);
    // SAFETY: plain named mutex creation; the handle lives as long as the process.
    unsafe {
        let _ = CreateMutexW(None, false, PCWSTR(name.as_ptr()));
    }
}

/// True when a skyclimb process (pop-up or server) holds this hotkey.
pub fn hotkey_claimed(h: Hotkey) -> bool {
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    let name = hotkey_claim_name(h);
    // SAFETY: opens and closes a named mutex handle; nothing waits on it.
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) {
            Ok(x) => {
                let _ = windows::Win32::Foundation::CloseHandle(x);
                true
            }
            Err(_) => false,
        }
    }
}

/// Whether a hotkey could be registered now (registers and releases it at once). For `doctor`.
pub fn hotkey_free(h: Hotkey) -> bool {
    // SAFETY: a thread hotkey with no window, unregistered right away.
    unsafe {
        let ok = RegisterHotKey(None, 0x7F00, HOT_KEY_MODIFIERS(h.mods), h.vk).is_ok();
        if ok {
            let _ = UnregisterHotKey(None, 0x7F00);
        }
        ok
    }
}

/// Makes every child process die with this one (Claude Code and its MCP server included).
pub fn kill_children_on_exit() {
    // SAFETY: plain job object calls on our own process; the handle is leaked on purpose so the
    // job lives exactly as long as the process.
    unsafe {
        let Ok(job) = CreateJobObjectW(None, PCWSTR::null()) else { return };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok.is_ok() {
            let _ = AssignProcessToJobObject(job, GetCurrentProcess());
        }
        let _: HANDLE = job;
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Credit {
    Char,
    Return,
    None,
}

/// R5-8: what a real key press pays for in the typing row.
pub fn key_credit(vk: u16) -> Credit {
    match vk {
        0x0D => Credit::Return,
        // Space, digits, letters, the numeric pad, OEM punctuation, the extra key on some
        // layouts, and the IME's own key (it types composed text).
        0x20 | 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F | 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2 | 0xE5 => Credit::Char,
        _ => Credit::None,
    }
}

/// Process memory in bytes: private commit now and at its peak, working set now and at its peak.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemInfo {
    pub private: usize,
    pub peak_private: usize,
    pub working_set: usize,
    pub peak_working_set: usize,
}

/// Drops this process's pages from its working set. Mapped weights stay in the file cache, so
/// touching them again is a soft fault, not a disk read.
pub fn trim_working_set() -> bool {
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    // SAFETY: the pseudo handle of our own process.
    unsafe { EmptyWorkingSet(GetCurrentProcess()).is_ok() }
}

pub fn mem_info() -> Option<MemInfo> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the EX struct starts with the plain counters and `cb` gives its full size, which is
    // how the API is meant to be called for the extended counters.
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            c.cb,
        )
        .ok()?
    };
    Some(MemInfo {
        private: c.PrivateUsage,
        peak_private: c.PeakPagefileUsage,
        working_set: c.WorkingSetSize,
        peak_working_set: c.PeakWorkingSetSize,
    })
}

/// Memory of another process (a Claude Code session this pop-up started), or None.
pub fn mem_of(pid: u32) -> Option<MemInfo> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: a query-only handle, closed below; the counters as in `mem_info`.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let r = GetProcessMemoryInfo(
            h,
            (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            c.cb,
        );
        let _ = windows::Win32::Foundation::CloseHandle(h);
        r.ok()?;
    }
    Some(MemInfo {
        private: c.PrivateUsage,
        peak_private: c.PeakPagefileUsage,
        working_set: c.WorkingSetSize,
        peak_working_set: c.PeakWorkingSetSize,
    })
}

/// User plus kernel CPU time of this process.
pub fn cpu_time() -> Option<Duration> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetProcessTimes;
    let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: four owned FILETIME out-parameters; the pseudo handle needs no closing.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u).ok()? };
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) * 100;
    Some(Duration::from_nanos(t(k) + t(u)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    Esc,
    Char(char),
}

/// Console input without line buffering or echo, for single key presses. Restores the
/// previous mode when dropped.
pub struct RawConsole {
    handle: HANDLE,
    old: windows::Win32::System::Console::CONSOLE_MODE,
}

impl RawConsole {
    /// Fails when stdin is not a console (redirected or piped).
    pub fn new() -> Result<Self, String> {
        use windows::Win32::System::Console::{
            CONSOLE_MODE, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, FlushConsoleInputBuffer, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE,
            SetConsoleMode,
        };
        // SAFETY: plain console calls on this process's own stdin handle.
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE).map_err(|e| e.to_string())?;
            let mut old = CONSOLE_MODE::default();
            GetConsoleMode(handle, &mut old).map_err(|_| "stdin is not a console; run bench in a terminal window".to_string())?;
            SetConsoleMode(handle, CONSOLE_MODE(old.0 & !(ENABLE_LINE_INPUT.0 | ENABLE_ECHO_INPUT.0))).map_err(|e| e.to_string())?;
            let _ = FlushConsoleInputBuffer(handle);
            Ok(Self { handle, old })
        }
    }

    /// Next key press, waiting at most `timeout`.
    pub fn key(&self, timeout: Duration) -> Option<Key> {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Console::{GetNumberOfConsoleInputEvents, INPUT_RECORD, KEY_EVENT, ReadConsoleInputW};
        use windows::Win32::System::Threading::WaitForSingleObject;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            // SAFETY: waits on and reads from our own console input handle into a local buffer.
            unsafe {
                if WaitForSingleObject(self.handle, left.as_millis() as u32) != WAIT_OBJECT_0 {
                    return None;
                }
                let mut n = 0u32;
                if GetNumberOfConsoleInputEvents(self.handle, &mut n).is_err() || n == 0 {
                    if left.is_zero() {
                        return None;
                    }
                    continue;
                }
                let mut buf = [INPUT_RECORD::default(); 16];
                let mut read = 0u32;
                if ReadConsoleInputW(self.handle, &mut buf, &mut read).is_err() {
                    return None;
                }
                for r in &buf[..read as usize] {
                    if r.EventType as u32 != KEY_EVENT {
                        continue;
                    }
                    let k = r.Event.KeyEvent;
                    if !k.bKeyDown.as_bool() {
                        continue;
                    }
                    match (k.wVirtualKeyCode, k.uChar.UnicodeChar) {
                        (0x0D, _) => return Some(Key::Enter),
                        (0x1B, _) => return Some(Key::Esc),
                        (_, c) if c != 0 => {
                            if let Some(ch) = char::from_u32(c as u32) {
                                return Some(Key::Char(ch.to_ascii_lowercase()));
                            }
                        }
                        _ => {}
                    }
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
        }
    }
}

impl Drop for RawConsole {
    fn drop(&mut self) {
        use windows::Win32::System::Console::SetConsoleMode;
        // SAFETY: restores the mode read in `new` on the same handle.
        unsafe {
            let _ = SetConsoleMode(self.handle, self.old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r5_8_only_typing_keys_earn_credit() {
        assert_eq!(key_credit(0x41), Credit::Char);
        assert_eq!(key_credit(0x20), Credit::Char);
        assert_eq!(key_credit(0x0D), Credit::Return);
        // Shift, Ctrl, Alt, arrows, Home, F5, Tab and Escape pay for nothing.
        for vk in [0x10, 0x11, 0x12, 0x25, 0x28, 0x24, 0x74, 0x09, 0x1B, 0xA0, 0x5B] {
            assert_eq!(key_credit(vk), Credit::None, "{vk:#x}");
        }
    }
}
