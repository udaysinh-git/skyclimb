//! Launch a target app, find the one new top-level window it produced, close it again.
//!
//! "Ours" means: a top-level window that did not exist before we launched, whose process
//! (or, for UWP frames, a child window's process) matches the target. Nothing else is read.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use crate::sys::win32::{self, Hwnd};

#[derive(Debug, Clone)]
pub struct Target {
    pub key: &'static str,
    pub label: String,
    pub file: String,
    pub params: String,
    /// Lower-case process names that count as a match.
    pub procs: Vec<&'static str>,
    /// Window classes that count as a match (empty = any).
    pub classes: Vec<&'static str>,
    pub wait: Duration,
    /// Fixed wait after the window appears, before the first (cold) read. An assumption, not measured.
    pub settle: Duration,
    /// Single-instance apps: if one is already open we would just activate the owner's window, so skip.
    pub skip_if_running: bool,
}

pub struct Launched {
    pub hwnd: Hwnd,
    pub pid: u32,
    pub process: String,
    pub class: String,
    pub window_wait: Duration,
    before: HashSet<Hwnd>,
    procs: Vec<&'static str>,
}

fn matches(t_procs: &[&str], t_classes: &[&str], w: &win32::WinInfo) -> bool {
    if !t_classes.is_empty() && !t_classes.iter().any(|c| c.eq_ignore_ascii_case(&w.class)) {
        return false;
    }
    let p = w.process.to_ascii_lowercase();
    if t_procs.contains(&p.as_str()) {
        return true;
    }
    // UWP apps live in an ApplicationFrameHost frame; the app process owns a child CoreWindow.
    if p == "applicationframehost.exe" {
        return win32::child_windows(w.hwnd).into_iter().any(|c| {
            let cp = win32::process_name(win32::window_pid(c)).to_ascii_lowercase();
            t_procs.contains(&cp.as_str())
        });
    }
    false
}

fn existing_match(t: &Target) -> bool {
    win32::top_level_windows()
        .into_iter()
        .map(win32::info)
        .filter(|w| w.is_app_window())
        .any(|w| matches(&t.procs, &t.classes, &w))
}

pub fn file_exists(p: &str) -> bool {
    Path::new(p).exists()
}

pub fn launch(t: &Target) -> Result<Launched, String> {
    if t.skip_if_running && existing_match(t) {
        return Err("already running (single instance); skipped so the owner's window is not touched".into());
    }
    let before: HashSet<Hwnd> = win32::top_level_windows().into_iter().collect();
    let start = Instant::now();
    win32::launch(&t.file, &t.params)?;
    while start.elapsed() < t.wait {
        thread::sleep(Duration::from_millis(100));
        for h in win32::top_level_windows() {
            if before.contains(&h) {
                continue;
            }
            let w = win32::info(h);
            if !w.is_app_window() || w.title_len == 0 {
                continue;
            }
            if matches(&t.procs, &t.classes, &w) {
                return Ok(Launched {
                    hwnd: h,
                    pid: w.pid,
                    process: w.process,
                    class: w.class,
                    window_wait: start.elapsed(),
                    before,
                    procs: t.procs.clone(),
                });
            }
        }
    }
    Err(format!(
        "no new matching window within {} s (app may have reused an existing window or opened a tab)",
        t.wait.as_secs()
    ))
}

pub struct CloseReport {
    pub closed: bool,
    pub waited: Duration,
    /// New app windows of the same processes still open after we closed ours (reported, not touched).
    pub stray_new_windows: usize,
}

impl Launched {
    /// Send WM_CLOSE and wait. `on_stuck` is called once if the window is still there after 1.5 s
    /// (used to dismiss a save prompt inside our own window).
    pub fn close(&self, mut on_stuck: impl FnMut(Hwnd)) -> CloseReport {
        let start = Instant::now();
        win32::post_close(self.hwnd);
        let mut nudged = false;
        while win32::is_window(self.hwnd) && start.elapsed() < Duration::from_secs(6) {
            thread::sleep(Duration::from_millis(50));
            if !nudged && start.elapsed() > Duration::from_millis(1500) {
                nudged = true;
                on_stuck(self.hwnd);
            }
        }
        let closed = !win32::is_window(self.hwnd);
        thread::sleep(Duration::from_millis(300));
        let stray = win32::top_level_windows()
            .into_iter()
            .filter(|h| !self.before.contains(h))
            .map(win32::info)
            .filter(|w| w.is_app_window() && matches(&self.procs, &[], w))
            .count();
        CloseReport {
            closed,
            waited: start.elapsed(),
            stray_new_windows: stray,
        }
    }
}

fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_default()
}

fn first_existing(paths: &[String]) -> Option<String> {
    paths.iter().find(|p| file_exists(p)).cloned()
}

#[allow(clippy::too_many_arguments)]
fn t(
    key: &'static str,
    label: &str,
    file: &str,
    params: &str,
    procs: &[&'static str],
    classes: &[&'static str],
    wait_s: u64,
    settle_ms: u64,
) -> Target {
    Target {
        key,
        label: label.into(),
        file: file.into(),
        params: params.into(),
        procs: procs.to_vec(),
        classes: classes.to_vec(),
        wait: Duration::from_secs(wait_s),
        settle: Duration::from_millis(settle_ms),
        skip_if_running: false,
    }
}

/// Throwaway profile directories for the browser and VS Code, so the owner's
/// profile, tabs and restored sessions are never loaded into a bench window.
pub fn profile_root() -> PathBuf {
    std::env::temp_dir().join("skyclimb-profiles")
}

fn profile_arg(name: &str) -> String {
    format!("\"{}\"", profile_root().join(name).display())
}

/// `--profile own` (or `SKYCLIMB_BENCH_PROFILE=own`): the browser and VS Code start with the
/// user's own profile instead of a throwaway one. Every other guard stays: only the window the
/// launch created is read, it is closed with WM_CLOSE, and the app is skipped if it is already
/// running (so an existing window, its tabs and its session are never touched).
static OWN_PROFILE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Reads `--profile scratch|own` (default scratch, or `SKYCLIMB_BENCH_PROFILE`). Prints one line
/// when the run will use the user's own profile.
pub fn set_profile(flag: Option<&str>) -> Result<(), String> {
    let env = std::env::var("SKYCLIMB_BENCH_PROFILE").ok();
    let own = match flag.or(env.as_deref()).map(str::trim) {
        None | Some("") | Some("scratch") => false,
        Some("own") => true,
        Some(other) => return Err(format!("--profile: unknown value '{other}' (scratch, own)")),
    };
    OWN_PROFILE.store(own, std::sync::atomic::Ordering::Relaxed);
    if own {
        println!(
            "profile own: the browser and VS Code start with your real profile; only the window this run opens is read, then closed (skipped if the app is already running)"
        );
    }
    Ok(())
}

fn own_profile() -> bool {
    OWN_PROFILE.load(std::sync::atomic::Ordering::Relaxed)
}

/// An empty text file we own, opened in Notepad so the selected tab is ours.
pub struct Scratch {
    pub path: PathBuf,
    /// Notepad names the tab "<file name>. Unmodified." / ". Modified."
    pub tab_prefix: String,
    /// File name without extension; used to recognise a save prompt about this file.
    pub stem: String,
}

impl Scratch {
    pub fn create(tag: &str) -> std::io::Result<Scratch> {
        let stem = format!("skyclimb-{tag}-{}", win32::local_timestamp());
        let name = format!("{stem}.txt");
        let path = std::env::temp_dir().join(&name);
        std::fs::write(&path, b"")?;
        Ok(Scratch {
            path,
            tab_prefix: format!("{name}."),
            stem,
        })
    }
    pub fn remove(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Every bench target, or the reason it is unavailable on this machine.
pub fn targets() -> Vec<Result<Target, (String, String)>> {
    let pf = env("ProgramFiles");
    let pf86 = env("ProgramFiles(x86)");
    let local = env("LOCALAPPDATA");
    let mut out = Vec::new();

    out.push(Ok(notepad()));
    out.push(Ok(calculator()));
    let mut explorer = t(
        "explorer",
        "File Explorer (C:\\Windows)",
        "explorer.exe",
        "C:\\Windows",
        &["explorer.exe"],
        &["CabinetWClass"],
        15,
        2000,
    );
    // An open Explorer window could absorb the request as a new tab in the owner's window.
    explorer.skip_if_running = true;
    out.push(Ok(explorer));
    let mut settings = t("settings", "Settings", "ms-settings:", "", &["systemsettings.exe"], &[], 20, 3000);
    settings.skip_if_running = true;
    out.push(Ok(settings));

    let wt = format!("{local}\\Microsoft\\WindowsApps\\wt.exe");
    if file_exists(&wt) {
        out.push(Ok(t(
            "terminal",
            "Windows Terminal",
            &wt,
            "-w new",
            &["windowsterminal.exe"],
            &["CASCADIA_HOSTING_WINDOW_CLASS"],
            15,
            2000,
        )));
    } else {
        out.push(Ok(t(
            "terminal",
            "conhost (cmd)",
            "conhost.exe",
            "cmd.exe",
            &["conhost.exe", "cmd.exe"],
            &["ConsoleWindowClass"],
            10,
            1000,
        )));
    }

    let edge = first_existing(&[
        format!("{pf86}\\Microsoft\\Edge\\Application\\msedge.exe"),
        format!("{pf}\\Microsoft\\Edge\\Application\\msedge.exe"),
    ]);
    let chrome = first_existing(&[
        format!("{pf}\\Google\\Chrome\\Application\\chrome.exe"),
        format!("{local}\\Google\\Chrome\\Application\\chrome.exe"),
    ]);
    let browser = edge
        .map(|p| (p, "Edge", "msedge.exe"))
        .or(chrome.map(|p| (p, "Chrome", "chrome.exe")));
    match browser {
        Some((path, name, proc_)) => {
            let procs: &'static [&'static str] = if proc_ == "msedge.exe" { &["msedge.exe"] } else { &["chrome.exe"] };
            let own = own_profile();
            let base = if own {
                "--no-first-run --no-default-browser-check --new-window".to_string()
            } else {
                format!(
                    "--user-data-dir={} --no-first-run --no-default-browser-check --new-window",
                    profile_arg("browser")
                )
            };
            let which = if own { "your profile" } else { "temp profile" };
            let mut blank = t(
                "browser-blank",
                &format!("{name} about:blank ({which})"),
                &path,
                &format!("{base} about:blank"),
                procs,
                &["Chrome_WidgetWin_1"],
                20,
                2500,
            );
            let mut heavy = t(
                "browser-heavy",
                &format!("{name} en.wikipedia.org/wiki/Windows_11 ({which})"),
                &path,
                &format!("{base} https://en.wikipedia.org/wiki/Windows_11"),
                procs,
                &["Chrome_WidgetWin_1"],
                20,
                6000,
            );
            // With the user's profile a running browser would take the window as its own.
            blank.skip_if_running |= own;
            heavy.skip_if_running |= own;
            out.push(Ok(blank));
            out.push(Ok(heavy));
        }
        None => out.push(Err(("browser".into(), "neither Edge nor Chrome found".into()))),
    }

    match first_existing(&[
        format!("{pf}\\Microsoft VS Code\\Code.exe"),
        format!("{local}\\Programs\\Microsoft VS Code\\Code.exe"),
    ]) {
        Some(p) => {
            let own = own_profile();
            let mut code = t(
                "vscode",
                if own {
                    "VS Code (new empty window, your profile)"
                } else {
                    "VS Code (new empty window, temp profile)"
                },
                &p,
                &if own {
                    "-n".to_string()
                } else {
                    format!(
                        "-n --user-data-dir {} --extensions-dir {}",
                        profile_arg("vscode"),
                        profile_arg("vscode-ext")
                    )
                },
                &["code.exe"],
                &["Chrome_WidgetWin_1"],
                30,
                5000,
            );
            code.skip_if_running |= own;
            out.push(Ok(code));
        }
        None => out.push(Err(("vscode".into(), "VS Code not installed".into()))),
    }

    let word = first_existing(&[
        format!("{pf}\\Microsoft Office\\root\\Office16\\WINWORD.EXE"),
        format!("{pf86}\\Microsoft Office\\root\\Office16\\WINWORD.EXE"),
    ]);
    let lo = first_existing(&[format!("{pf}\\LibreOffice\\program\\soffice.exe")]);
    match (word, lo) {
        (Some(p), _) => {
            let mut w = t(
                "office",
                "Word (blank document)",
                &p,
                "/w /q",
                &["winword.exe"],
                &["OpusApp"],
                40,
                4000,
            );
            w.skip_if_running = true;
            out.push(Ok(w));
        }
        (None, Some(p)) => out.push(Ok(t(
            "office",
            "LibreOffice Writer",
            &p,
            "--writer --nologo",
            &["soffice.bin", "soffice.exe"],
            &["SALFRAME"],
            40,
            4000,
        ))),
        (None, None) => out.push(Err(("office".into(), "no Office or LibreOffice found".into()))),
    }
    out
}

/// Notepad with no file argument. Call `with_scratch` before launching: Windows 11 Notepad restores
/// the previous session into a new window, and the selected tab must be one we own.
pub fn notepad() -> Target {
    let mut n = t(
        "notepad",
        "Notepad (scratch file)",
        "notepad.exe",
        "",
        &["notepad.exe"],
        &["Notepad"],
        15,
        1000,
    );
    // With Notepad already open, a file launch can land as a tab in the owner's window.
    n.skip_if_running = true;
    n
}

impl Target {
    pub fn with_scratch(mut self, s: &Scratch) -> Target {
        self.params = format!("\"{}\"", s.path.display());
        self
    }
}

pub fn calculator() -> Target {
    let mut c = t(
        "calculator",
        "Calculator",
        "calc.exe",
        "",
        &["calculatorapp.exe", "calculator.exe"],
        &[],
        15,
        1500,
    );
    c.skip_if_running = true;
    c
}

/// Character Map: a stock Win32 app with no documents, used by `mcp-check` (not part of the bench).
pub fn charmap() -> Target {
    let mut c = t("charmap", "Character Map", "charmap.exe", "", &["charmap.exe"], &[], 10, 800);
    c.skip_if_running = true;
    c
}

pub fn by_key(key: &str) -> Option<Target> {
    targets()
        .into_iter()
        .flatten()
        .find(|t| t.key == key)
        .or_else(|| (key == "charmap").then(charmap))
}
