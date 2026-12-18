//! Starting the pop-up: the settings window's choices as flags, "Restart now" and "Start with
//! Windows".
//!
//! Every engine option is a plain toggle kept in the settings file (the owner's decision), so a
//! restarted pop-up reads them from there. `--session-opts` is still accepted from older pop-ups.
//!
//! "Restart now" under `skyclimb up`: the launcher waits on the pop-up and its job object ends
//! every process in it when the launcher exits, so a pop-up that started its own successor would
//! take it down with it. There the pop-up writes the new command line to a file the launcher
//! named (`SKYCLIMB_RESTART_FILE`) and exits with `RESTART_EXIT`; the launcher starts it again.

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
    ("--beam", true),
    ("--hotwords", true),
    ("--hotwords-score", true),
    ("--after-pid", true),
    // Saved to the settings file by the first pop-up; a restart must not undo "ask me again".
    ("--approvals", true),
    ("--bypass", false),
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

/// The saved choices as pop-up flags, put after the command line's own (the first of a flag
/// counts, so a flag typed by hand still wins for that run).
pub fn saved_args(s: &Settings) -> Vec<String> {
    let mut a = skyclimb_ui::flags::popup_args(s);
    if !s.hotkeys_on {
        a.push("--no-hotkeys".into());
    }
    // "Bias the recogniser to my words": beam search with the list as hot words (opt-in).
    if s.hotwords
        && let Some(f) = hotwords_file(s)
    {
        a.extend([
            "--beam".into(),
            "4".into(),
            "--hotwords".into(),
            f,
            "--hotwords-score".into(),
            "1.5".into(),
        ]);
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

/// Writes the hot words file next to the settings (written form and split form per entry).
fn hotwords_file(s: &Settings) -> Option<String> {
    let words: Vec<skyclimb_vocab::Word> = s
        .words
        .iter()
        .map(|w| skyclimb_vocab::Word::from_parts(&w.word, &w.sounds_like, w.auto))
        .collect();
    let lines = skyclimb_vocab::hotword_lines(&words, 200);
    if lines.is_empty() {
        return None;
    }
    let p = skyclimb_ui::settings::default_path().with_file_name("hotwords.txt");
    std::fs::write(&p, lines.join("\n")).ok()?;
    Some(p.to_string_lossy().into_owned())
}

/// The command line for the pop-up that "Restart now" starts: the old one without the flags
/// the settings window decides, and the old process to wait for.
pub fn restart_args(old: &[String], pid: u32) -> Vec<String> {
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
    out.push("--after-pid".into());
    out.push(pid.to_string());
    out
}

/// The settings file moved to a newer version before the pop-up read it (the command line's
/// `--bypass` saves it first): the pop-up still says what changed.
pub static MIGRATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The exit status that asks `skyclimb up` to start the pop-up again.
pub const RESTART_EXIT: i32 = 75;

/// Set when this pop-up handed its restart to the launcher: `main` exits with `RESTART_EXIT`.
pub static EXIT_FOR_RESTART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Starts the pop-up again with `args`. Under `skyclimb up` the launcher does it (see the
/// module notes); otherwise a new process, out of any job this one is in when the job allows it,
/// waits for this one to exit.
pub fn respawn(args: &[String]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    if let Some(f) = std::env::var_os("SKYCLIMB_RESTART_FILE") {
        let keep: Vec<&String> = without_after_pid(args);
        let text = serde_json::to_string(&keep).map_err(|e| e.to_string())?;
        std::fs::write(&f, text).map_err(|e| format!("{}: {e}", std::path::Path::new(&f).display()))?;
        EXIT_FOR_RESTART.store(true, std::sync::atomic::Ordering::SeqCst);
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    // Started at sign-in with no console: the new one gets none either.
    let base = if has_console() { 0 } else { CREATE_NO_WINDOW };
    let mut last = String::new();
    for flags in [base | CREATE_BREAKAWAY_FROM_JOB, base] {
        let mut c = std::process::Command::new(&exe);
        c.args(args).creation_flags(flags);
        match c.spawn() {
            Ok(_) => return Ok(()),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

fn without_after_pid(args: &[String]) -> Vec<&String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--after-pid" {
            i += 2;
            continue;
        }
        out.push(&args[i]);
        i += 1;
    }
    out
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
        let got = restart_args(
            &v(
                "--stt local --mic 2 --bypass --claude-model opus --no-perceive --startup --speak full --font Segoe --debug-transcripts --after-pid 9",
            ),
            42,
        );
        assert_eq!(got, v("--mic 2 --startup --font Segoe --debug-transcripts --after-pid 42"));
        assert_eq!(
            without_after_pid(&got),
            v("--mic 2 --startup --font Segoe --debug-transcripts").iter().collect::<Vec<_>>()
        );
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
