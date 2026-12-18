//! Starting the pop-up: the settings window's choices as flags, "Restart now", "Start with
//! Windows" and the engine options that loosen safety.
//!
//! The settings file can be written by any program of this user, so the options that loosen
//! safety (bypass, drag, window pictures, paste typing, app notes, unpaired control, the task
//! file) are never read from it. They count only when turned on in the settings window with its
//! code, and then for the session that "Restart now" starts: the old pop-up passes them to the
//! new one on its command line (`--session-opts`), and they end when skyclimb quits.

use std::path::Path;
use std::sync::OnceLock;

use skyclimb_ui::Settings;
use skyclimb_ui::settings::{Approvals, StartIn};

/// The loosening options this session was started with (`--session-opts`).
static SESSION: OnceLock<Vec<String>> = OnceLock::new();

/// Every option `--session-opts` may name, with its engine flag.
const OPTS: &[(&str, &[&str])] = &[
    ("bypass", &["--approvals", "bypass"]),
    ("drag", &["--drag", "on"]),
    ("images", &["--images", "on"]),
    ("paste_typing", &["--paste-typing", "on"]),
    ("notes", &["--notes", "on"]),
    ("unpaired_control", &["--unpaired-control", "on"]),
    ("queue_file", &["--queue-file", "on"]),
    // The pop-up's own: no engine flag.
    ("recognise_voice", &[]),
];

/// Flags the settings window decides: dropped from the old command line on a restart, so the
/// saved choice wins (the value each takes, if any).
const DECIDED: &[(&str, bool)] = &[
    ("--stt", true),
    ("--speech-model", true),
    ("--claude-model", true),
    ("--model", true),
    ("--speak", true),
    ("--hotkey", true),
    ("--cancel-hotkey", true),
    ("--type-hotkey", true),
    ("--unload-after-secs", true),
    ("--listen-at-start", true),
    ("--session-opts", true),
    ("--after-pid", true),
    ("--no-perceive", false),
    ("--no-hotkeys", false),
];

/// Reads `--session-opts a,b`: the engine flags they stand for. Unknown names are an error.
pub fn session_opts(v: Option<&str>) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let mut flags = Vec::new();
    for n in v.unwrap_or("").split(',').map(str::trim).filter(|n| !n.is_empty()) {
        let Some((name, f)) = OPTS.iter().find(|(k, _)| *k == n) else {
            return Err(format!("--session-opts: unknown option '{n}'"));
        };
        if !names.iter().any(|x: &String| x == name) {
            names.push(name.to_string());
            flags.extend(f.iter().map(|s| s.to_string()));
        }
    }
    let _ = SESSION.set(names);
    Ok(flags)
}

/// The settings as this session runs them: the file's, with the loosening options this
/// session was started with put back on.
pub fn overlay(s: &mut Settings) {
    for n in SESSION.get().map(Vec::as_slice).unwrap_or(&[]) {
        match n.as_str() {
            "bypass" => s.approvals = Approvals::Bypass,
            "drag" => s.drag = true,
            "images" => s.images = true,
            "paste_typing" => s.paste_typing = true,
            "notes" => s.notes = true,
            "unpaired_control" => s.unpaired_control = true,
            "queue_file" => s.queue_file = true,
            "recognise_voice" => s.recognise_voice = skyclimb_ui::settings::voice_enrolled(),
            _ => {}
        }
    }
}

/// The loosening options on in `s` (what the settings window confirmed in this session).
fn loosening(s: &Settings) -> Vec<&'static str> {
    // The approvals level (bypass included) is kept in the settings file itself.
    [
        (s.drag, "drag"),
        (s.images, "images"),
        (s.paste_typing, "paste_typing"),
        (s.notes, "notes"),
        (s.unpaired_control, "unpaired_control"),
        (s.queue_file, "queue_file"),
        (s.recognise_voice, "recognise_voice"),
    ]
    .into_iter()
    .filter_map(|(on, n)| on.then_some(n))
    .collect()
}

/// The saved choices as pop-up flags, put after the command line's own (the first of a flag
/// counts, so a flag typed by hand still wins for that run).
pub fn saved_args(s: &Settings) -> Vec<String> {
    let mut a = skyclimb_ui::flags::popup_args(s);
    if !s.hotkeys_on {
        a.push("--no-hotkeys".into());
    }
    a.push("--listen-at-start".into());
    a.push(
        match s.start_in {
            StartIn::Listening => "listening",
            StartIn::Asleep => "asleep",
            StartIn::MicOff => "off",
        }
        .into(),
    );
    a
}

/// The command line for the pop-up that "Restart now" starts: the old one without the flags
/// the settings window decides, the loosening options confirmed in this session, and the old
/// process to wait for.
pub fn restart_args(old: &[String], s: &Settings, pid: u32) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < old.len() {
        let a = &old[i];
        match DECIDED.iter().find(|(f, _)| f == a) {
            Some((_, takes)) => i += if *takes { 2 } else { 1 },
            None => {
                out.push(a.clone());
                i += 1;
            }
        }
    }
    let l = loosening(s);
    if !l.is_empty() {
        out.push("--session-opts".into());
        out.push(l.join(","));
    }
    out.push("--after-pid".into());
    out.push(pid.to_string());
    out
}

/// Starts the pop-up again with `args` (no window of its own; it waits for this process).
#[allow(unsafe_code)]
pub fn respawn(args: &[String]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut c = std::process::Command::new(exe);
    c.args(args);
    if !has_console() {
        // Started at sign-in with no console: the new one gets none either.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// `--after-pid N`: waits (up to 15 s) for the pop-up that started this one to exit, so its
/// hotkeys, tray icon and engine are gone first.
#[allow(unsafe_code)]
pub fn wait_for(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: opens a handle only to wait on it, and closes it.
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(h, 15_000);
            let _ = CloseHandle(h);
        }
    }
}

#[allow(unsafe_code)]
fn has_console() -> bool {
    // SAFETY: no arguments; returns a handle that is only compared.
    !unsafe { windows::Win32::System::Console::GetConsoleWindow() }.is_invalid()
}

/// `--startup` (the sign-in entry): the console Windows opened for this process alone is closed.
/// A console shared with a terminal stays.
#[allow(unsafe_code)]
pub fn detach_console() {
    use windows::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
    let mut pids = [0u32; 4];
    // SAFETY: fills a small array we own.
    let n = unsafe { GetConsoleProcessList(&mut pids) };
    if n == 1 {
        // SAFETY: detaches this process from its own console; writes to stderr then go nowhere.
        unsafe {
            let _ = FreeConsole();
        }
    }
}

/// The "Start with Windows" entry's command for the pop-up at `exe`.
pub fn login_command(exe: &Path) -> String {
    format!("\"{}\" --startup", exe.display())
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "skyclimb";

/// "Start with Windows": adds or removes this user's sign-in entry (HKCU, no admin rights).
#[allow(unsafe_code)]
pub fn set_start_with_windows(on: bool) -> Result<(), String> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW,
        RegSetValueExW,
    };
    use windows::core::PCWSTR;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    let mut h = HKEY::default();
    // SAFETY: opens (or creates) this user's Run key with buffers that outlive the call.
    let r = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut h,
            None,
        )
    };
    if r.is_err() {
        return Err(format!("could not open the sign-in list ({})", r.0));
    }
    let result = if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let cmd = wide(&login_command(&exe));
        // SAFETY: the value bytes are the UTF-16 string with its terminator.
        let bytes = unsafe { std::slice::from_raw_parts(cmd.as_ptr().cast::<u8>(), cmd.len() * 2) };
        // SAFETY: a key we opened, a name and data that outlive the call.
        unsafe { RegSetValueExW(h, PCWSTR(name.as_ptr()), None, REG_SZ, Some(bytes)) }
    } else {
        // SAFETY: as above; a value that is not there is fine.
        match unsafe { RegDeleteValueW(h, PCWSTR(name.as_ptr())) } {
            r if r.0 == 2 => windows::Win32::Foundation::WIN32_ERROR(0),
            r => r,
        }
    };
    // SAFETY: closes the key we opened.
    unsafe {
        let _ = RegCloseKey(h);
    }
    if result.is_err() {
        return Err(format!("could not change the sign-in list ({})", result.0));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn restart_keeps_own_flags_and_drops_decided_ones() {
        let s = Settings::default();
        let got = restart_args(
            &v("--stt local --mic 2 --claude-model opus --no-perceive --startup --speak full --font Segoe --after-pid 9"),
            &s,
            42,
        );
        assert_eq!(got, v("--mic 2 --startup --font Segoe --after-pid 42"));
    }

    #[test]
    fn restart_carries_only_confirmed_loosening() {
        let mut s = Settings {
            drag: true,
            queue_file: true,
            approvals: Approvals::Bypass,
            ..Default::default()
        };
        let got = restart_args(&v("--session-opts images"), &s, 7);
        assert_eq!(got, v("--session-opts drag,queue_file --after-pid 7"));
        s.drop_loosening();
        assert_eq!(restart_args(&[], &s, 7), v("--after-pid 7"));
    }

    #[test]
    fn session_opts_map_to_engine_flags() {
        assert_eq!(session_opts(Some("drag,bypass,drag")).unwrap(), v("--drag on --approvals bypass"));
        assert!(session_opts(Some("everything")).is_err());
        assert!(session_opts(None).unwrap().is_empty());
    }

    #[test]
    fn saved_choices_become_flags() {
        let s = Settings {
            hotkeys_on: false,
            start_in: StartIn::Asleep,
            claude_model: "haiku".into(),
            ..Default::default()
        };
        let a = saved_args(&s).join(" ");
        assert!(a.contains("--claude-model haiku"), "{a}");
        assert!(a.contains("--no-hotkeys"), "{a}");
        assert!(a.ends_with("--listen-at-start asleep"), "{a}");
    }

    #[test]
    fn login_entry_starts_the_popup_quietly() {
        assert_eq!(
            login_command(Path::new(r"C:\apps\skyclimb-voice.exe")),
            "\"C:\\apps\\skyclimb-voice.exe\" --startup"
        );
    }
}
