//! Physical screen coordinates. Monitor indices are zero based, primary first.
//! Mutations include undo data even on partial failure. Restore on the same desktop.
#![deny(unsafe_code)]
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};
mod geometry;
mod harness;
mod matching;
#[allow(unsafe_code)]
mod sys;
pub use harness::{Check, selftest};
pub use sys::testwindow;

pub type Hwnd = isize;
macro_rules! choices {
    ($name:ident,$($v:ident),*)=>{
        #[derive(Debug,Copy,Clone,Serialize,Deserialize,PartialEq,Eq)]
        #[serde(rename_all="snake_case")]
        pub enum $name{$($v),*}
    }
}
choices!(
    Zone,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    LeftThird,
    CenterThird,
    RightThird,
    LeftTwoThirds,
    RightTwoThirds,
    Center,
    Full
);
choices!(Layout, SideBySide, Stacked, Grid, MainAndStack);
choices!(State, Maximize, Minimize, Restore, ToggleMaximize);
choices!(Show, Normal, Maximized, Minimized);
#[derive(Debug, Clone, Copy)]
pub enum Target {
    Next,
    Previous,
    Index(usize),
    Point(i32, i32),
}
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}
#[derive(Debug, Clone, Serialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub bounds: Rect,
    pub work: Rect,
    pub dpi: u32,
    pub primary: bool,
}
#[derive(Debug, Clone, Serialize)]
pub struct WindowInfo {
    pub hwnd: Hwnd,
    pub pid: u32,
    pub process: String,
    pub title: String,
    pub monitor: usize,
    pub state: Show,
    pub frame: Rect,
    pub is_foreground: bool,
    pub score: u8,
}
#[derive(Debug, Clone, Serialize)]
pub enum Source {
    Shortcut,
    Packaged,
    AppPath,
    Settings,
}
#[derive(Debug, Clone, Serialize)]
pub struct App {
    pub name: String,
    pub source: Source,
    pub target: String,
    pub score: u8,
}
/// WINDOWPLACEMENT fields in native workspace coordinates, plus owner identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Saved {
    pub hwnd: Hwnd,
    pub pid: u32,
    pub flags: u32,
    pub show: u32,
    pub min: [i32; 2],
    pub max: [i32; 2],
    pub normal: Rect,
}
#[derive(Debug, Serialize)]
pub enum Status {
    Done,
    NoChange,
    Refused(String),
    NotFound,
    Ambiguous(Vec<App>),
}
#[derive(Debug, Serialize)]
pub struct Report<T = ()> {
    pub status: Status,
    pub elapsed_us: u64,
    pub saved: Vec<Saved>,
    pub value: T,
}
pub type LaunchResult = Report<Option<App>>;

/// Says whether the operation that made a change may go on. The engine passes one that is false
/// once its stop word moved (R4-4): it is checked right before every placement, state change,
/// focus, close, restore and launch call, between the windows of a tile or undo, and inside the
/// launch thread, so a STOP ends the rest of a multi-window change.
pub type Guard = Arc<dyn Fn() -> bool + Send + Sync>;

thread_local! {
    static GUARD: std::cell::RefCell<Option<Guard>> = const { std::cell::RefCell::new(None) };
}

/// The refusal a guard that says no gives.
pub const STOPPED: &str = "stopped before the window change";

/// Runs `f` with `g` checked before each window change it makes (on this thread and in the
/// launch thread it starts).
pub fn guarded<R>(g: Guard, f: impl FnOnce() -> R) -> R {
    let prev = GUARD.with(|c| c.borrow_mut().replace(g));
    let r = f();
    GUARD.with(|c| *c.borrow_mut() = prev);
    r
}

pub(crate) fn current_guard() -> Option<Guard> {
    GUARD.with(|c| c.borrow().clone())
}

/// Sets (or clears) this thread's guard until the next call; `guarded` scopes one instead.
pub fn install_guard(g: Option<Guard>) {
    GUARD.with(|c| *c.borrow_mut() = g);
}

/// Err when the guard says the operation is over.
pub(crate) fn go() -> Result<(), String> {
    match current_guard() {
        Some(g) if !g() => Err(STOPPED.into()),
        _ => Ok(()),
    }
}

static LAUNCH_HOOK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// A test build's hook, run in the launch thread before its guard check (a slow launch).
pub fn set_launch_hook(f: fn()) {
    let _ = LAUNCH_HOOK.set(f);
}

pub(crate) fn launch_hook() {
    if let Some(f) = LAUNCH_HOOK.get() {
        f()
    }
}

static MANAGER_HOOK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// A test build's hook, run in the launch thread right after a packaged app's activation manager
/// is acquired and before the guard check that precedes the activation (R5-4).
pub fn set_manager_hook(f: fn()) {
    let _ = MANAGER_HOOK.set(f);
}

pub(crate) fn manager_hook() {
    if let Some(f) = MANAGER_HOOK.get() {
        f()
    }
}

fn place(id: Hwnd, r: Rect, b: bool) -> Outcome {
    go()?;
    sys::place(id, r, b)
}

fn state(id: Hwnd, st: State) -> Outcome {
    go()?;
    sys::state(id, st)
}
type Outcome = Result<bool, String>;
fn report<T>(start: Instant, status: Status, saved: Vec<Saved>, value: T) -> Report<T> {
    Report {
        status,
        elapsed_us: start.elapsed().as_micros() as u64,
        saved,
        value,
    }
}
fn status(result: Outcome) -> Status {
    match result {
        Ok(true) => Status::Done,
        Ok(false) => Status::NoChange,
        Err(e) => Status::Refused(e),
    }
}
fn read<T: Default>(f: impl FnOnce() -> Result<T, String>) -> Report<T> {
    let start = Instant::now();
    match f() {
        Ok(v) => report(start, Status::Done, vec![], v),
        Err(e) => report(start, Status::Refused(e), vec![], T::default()),
    }
}
pub fn monitors() -> Report<Vec<MonitorInfo>> {
    read(sys::monitors)
}
pub fn list_windows() -> Report<Vec<WindowInfo>> {
    read(sys::windows)
}
pub fn resolve(query: &str) -> Report<Vec<WindowInfo>> {
    let mut r = read(|| sys::windows().map(|v| matching::windows(query, v)));
    if r.value.is_empty() && matches!(r.status, Status::Done) {
        r.status = Status::NotFound
    }
    r
}
fn change(ids: &[Hwnd], resize: bool, f: impl FnOnce() -> Outcome) -> Report {
    let start = Instant::now();
    let mut saved = vec![];
    let result = sys::aware(|| {
        for (i, &id) in ids.iter().enumerate() {
            if ids[..i].contains(&id) {
                return Err("duplicate window".into());
            }
            saved.push(sys::save(id, resize)?);
        }
        f()
    });
    let s = if result.is_err() && ids.iter().any(|&id| !sys::exists(id)) {
        Status::NotFound
    } else {
        status(result)
    };
    report(start, s, saved, ())
}
pub fn snap(id: Hwnd, z: Zone) -> Report {
    change(&[id], true, || {
        if z == Zone::Full {
            return state(id, State::Maximize);
        }
        let work = sys::current(id)?.work;
        place(id, z.rect(work), false)
    })
}
/// All windows go on the first window's monitor, first window on top.
pub fn tile(ids: &[Hwnd], layout: Layout) -> Report {
    change(ids, true, || {
        let first = *ids.first().ok_or("empty layout")?;
        let rects = layout.rects(sys::current(first)?.work, ids.len()).ok_or("invalid window count")?;
        for (&id, r) in ids.iter().zip(rects).rev() {
            place(id, r, true)?;
        }
        Ok(true)
    })
}
pub fn set_state(id: Hwnd, state: State) -> Report {
    change(&[id], false, || self::state(id, state))
}
pub fn move_to_monitor(id: Hwnd, target: Target) -> Report {
    change(&[id], true, || {
        let a = sys::current(id)?;
        let all = sys::monitors()?;
        let n = all.len();
        let b = match target {
            Target::Next => all.get((a.index + 1) % n),
            Target::Previous => all.get((a.index + n - 1) % n),
            Target::Index(i) => all.get(i),
            Target::Point(x, y) => all.iter().find(|m| {
                let r = m.bounds;
                x >= r.left && x < r.right && y >= r.top && y < r.bottom
            }),
        }
        .ok_or("monitor not found")?;
        if b.index == a.index {
            return Ok(false);
        }
        let old = sys::show(id);
        go()?;
        sys::normal(id)?;
        let dest = geometry::transfer(sys::frame(id)?, &a, b);
        place(id, dest, false)?;
        match old {
            Show::Normal => Ok(true),
            Show::Maximized => state(id, State::Maximize),
            Show::Minimized => state(id, State::Minimize),
        }
    })
}
/// How `activate` got a window to the foreground.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    /// It already was.
    Already,
    /// SetForegroundWindow was granted on its own.
    Plain,
    /// Granted after the caller's benign input event made this process the last input source.
    Input,
    /// Granted with this thread's input attached to the foreground thread for the call.
    Attach,
}

/// Brings a window to the foreground without input of its own: SetForegroundWindow, then the same
/// with this thread attached to the foreground thread's input. Checks the foreground HWND.
pub fn focus(id: Hwnd) -> Report {
    change(&[id], false, || {
        go()?;
        sys::focus(id)
    })
}

/// `focus` with a benign input event between the plain try and the attached one: `nudge` sends it
/// through the caller's guarded injector and returns its refusal, which ends the activation (see
/// `sys::activate`). The value says which way worked; `GetForegroundWindow` was checked.
pub fn activate(id: Hwnd, nudge: &mut dyn FnMut() -> Result<(), String>) -> Report<Option<Via>> {
    let start = Instant::now();
    let mut saved = vec![];
    let mut via = None;
    let result = sys::aware(|| {
        saved.push(sys::save(id, false)?);
        go()?;
        let v = sys::activate(id, Some(nudge))?;
        via = Some(v);
        Ok(v != Via::Already)
    });
    let s = if result.is_err() && !sys::exists(id) {
        Status::NotFound
    } else {
        status(result)
    };
    report(start, s, saved, via)
}
/// True if destroyed, false if still open after 250 ms.
pub fn close(id: Hwnd) -> Report<bool> {
    let start = Instant::now();
    if !sys::exists(id) {
        return report(start, Status::NotFound, vec![], false);
    }
    let result = go().and_then(|_| sys::close(id));
    let gone = matches!(result, Ok(true));
    report(start, status(result), vec![], gone)
}
pub fn restore_placements(saved: &[Saved]) -> Report {
    let ids: Vec<_> = saved.iter().map(|s| s.hwnd).collect();
    change(&ids, false, || {
        if saved.iter().any(|s| sys::pid(s.hwnd) != s.pid) {
            return Err("window owner changed".into());
        }
        for s in saved {
            go()?;
            sys::restore(s)?;
        }
        Ok(!saved.is_empty())
    })
}
#[derive(Debug, Default, Clone, Serialize)]
pub struct Index {
    pub apps: Vec<App>,
    pub build_us: u64,
    pub warnings: Vec<String>,
}
static CACHE: Mutex<Option<Arc<Index>>> = Mutex::new(None);
fn index(refresh: bool) -> Result<Arc<Index>, String> {
    let mut cache = CACHE.lock().map_err(|_| "app cache poisoned")?;
    if refresh || cache.is_none() {
        let start = Instant::now();
        let mut i = sys::apps()?;
        matching::prepare(&mut i.apps);
        i.build_us = start.elapsed().as_micros() as u64;
        *cache = Some(Arc::new(i));
    }
    Ok(cache.as_ref().unwrap().clone())
}
/// Warm this cache at startup. First use scans the shell on an STA thread.
pub fn list_apps() -> Report<Arc<Index>> {
    read(|| index(false))
}
pub fn refresh_apps() -> Report<Arc<Index>> {
    read(|| index(true))
}
/// What launching an app would start, for the engine's launch policy: the matched app, the program
/// it runs (a shortcut's target, an App Paths exe, an AUMID or a settings page) and its arguments.
#[derive(Debug, Clone)]
pub struct LaunchPlan {
    pub app: App,
    pub program: String,
    pub args: String,
    /// A shortcut's working directory.
    pub dir: String,
}

/// Finds the one app `name` means, without starting it. Err is the report `launch` would give.
pub fn plan_launch(name: &str) -> Result<LaunchPlan, LaunchResult> {
    let start = Instant::now();
    let idx = index(false).map_err(|e| report(start, Status::Refused(e), vec![], None))?;
    let mut hits = matching::apps(name, &idx.apps);
    if hits.is_empty() {
        return Err(report(start, Status::NotFound, vec![], None));
    }
    if matching::ambiguous(&hits) {
        return Err(report(start, Status::Ambiguous(hits), vec![], None));
    }
    let app = hits.remove(0);
    let (program, args, dir) = match app.source {
        // An unreadable shortcut counts as one with arguments: the policy then asks.
        Source::Shortcut => sys::shortcut_target(&app.target).unwrap_or_else(|_| (app.target.clone(), "?".into(), String::new())),
        _ => (app.target.clone(), String::new(), String::new()),
    };
    Ok(LaunchPlan { app, program, args, dir })
}

/// Starts exactly what a plan resolved: a shortcut's target program with its arguments and working
/// directory (never the .lnk, which could have changed since), a packaged app by its id, an App Paths
/// program or a settings page as listed.
pub fn launch_plan(plan: &LaunchPlan) -> LaunchResult {
    let start = Instant::now();
    let out = match plan.app.source {
        Source::Shortcut if plan.program.trim().is_empty() || plan.args == "?" => {
            Err("the shortcut does not name a program that can be checked".to_string())
        }
        Source::Shortcut => sys::launch_program(&plan.program, &plan.args, &plan.dir),
        _ => sys::launch(&plan.app),
    };
    report(start, status(out), vec![], Some(plan.app.clone()))
}

pub fn launch(name: &str) -> LaunchResult {
    let start = Instant::now();
    let idx = match index(false) {
        Ok(i) => i,
        Err(e) => return report(start, Status::Refused(e), vec![], None),
    };
    let mut hits = matching::apps(name, &idx.apps);
    if hits.is_empty() {
        return report(start, Status::NotFound, vec![], None);
    }
    if matching::ambiguous(&hits) {
        return report(start, Status::Ambiguous(hits), vec![], None);
    }
    let app = hits.remove(0);
    report(start, status(sys::launch(&app)), vec![], Some(app))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_handles_are_never_broadcast() {
        assert!(matches!(close(0).status, Status::NotFound));
        assert!(matches!(snap(0, Zone::Left).status, Status::NotFound));
        assert!(matches!(restore_placements(&[]).status, Status::NoChange));
    }
    #[test]
    #[ignore = "reads the local Windows app catalog"]
    fn local_cache() {
        let first = refresh_apps();
        let next = list_apps();
        assert!(Arc::ptr_eq(&first.value, &next.value));
        assert!(first.value.apps.iter().any(|a| a.target == "ms-settings:bluetooth"));
        let start = Instant::now();
        for name in ["chrome", "vs code", "notepad", "bluetooth settings"] {
            let hits = matching::apps(name, &next.value.apps);
            println!("{name}: {:?}", hits.first().map(|a| (&a.name, a.score, matching::ambiguous(&hits))));
        }
        println!(
            "{} apps, build {}us, cache {}us, four queries {}us",
            first.value.apps.len(),
            first.value.build_us,
            next.elapsed_us,
            start.elapsed().as_micros()
        );
    }
}

#[cfg(test)]
mod guard_tests {
    use super::*;

    #[test]
    fn a_guard_that_says_no_stops_window_changes_and_launches() {
        // R4-4: checked on this thread and inside the launch thread.
        let no: Guard = Arc::new(|| false);
        assert_eq!(guarded(no.clone(), go), Err(STOPPED.to_string()));
        let r = guarded(no.clone(), || sys::launch_program(r"C:\skyclimb-no-such-program.exe", "", ""));
        assert_eq!(r, Err(STOPPED.to_string()));
        let plan = LaunchPlan {
            app: App {
                name: "x".into(),
                source: Source::AppPath,
                target: r"C:\skyclimb-no-such-program.exe".into(),
                score: 0,
            },
            program: String::new(),
            args: String::new(),
            dir: String::new(),
        };
        let r = guarded(no.clone(), || launch_plan(&plan));
        assert!(matches!(r.status, Status::Refused(ref e) if e == STOPPED), "{:?}", r.status);
        // Without a guard, or with one that says yes, nothing is refused by it.
        assert_eq!(go(), Ok(()));
        assert_eq!(guarded(Arc::new(|| true), go), Ok(()));
    }

    /// A guard that says yes `n` times, then no: a STOP that lands after the first `n` checks.
    fn yes_then_no(n: usize) -> Guard {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Arc::new(move || calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < n)
    }

    #[test]
    fn r5_4_a_stop_during_manager_acquisition_starts_nothing() {
        // The guard passes the first check, then a STOP lands while the manager is acquired: the
        // activation is never called.
        let activated = std::sync::atomic::AtomicBool::new(false);
        let r = guarded(yes_then_no(1), || {
            go()?;
            sys::activate_packaged(
                || Ok(()),
                |_| {
                    activated.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                },
            )
        });
        assert_eq!(r, Err(STOPPED.to_string()));
        assert!(!activated.load(std::sync::atomic::Ordering::SeqCst));
        // With the guard still yes, the activation runs.
        let r = guarded(Arc::new(|| true), || sys::activate_packaged(|| Ok(()), |_| Ok(())));
        assert_eq!(r, Ok(true));
    }

    #[test]
    fn r5_4_the_real_packaged_path_checks_after_the_manager() {
        // The real activation manager is acquired (that starts nothing), then the second check
        // says no. The id names no installed app, so even a broken order would start nothing.
        let app = App {
            name: "x".into(),
            source: Source::Packaged,
            target: "skyclimb.test.none_0000000000000!App".into(),
            score: 0,
        };
        let r = guarded(yes_then_no(1), || sys::launch(&app));
        assert_eq!(r, Err(STOPPED.to_string()));
        // A program launch: the check directly before ShellExecuteExW.
        let r = guarded(yes_then_no(1), || sys::launch_program(r"C:\skyclimb-no-such-program.exe", "", ""));
        assert_eq!(r, Err(STOPPED.to_string()));
    }
}
