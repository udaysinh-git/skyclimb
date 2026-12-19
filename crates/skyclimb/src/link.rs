//! How the server reaches UI Automation: a disposable worker process (default) or, with
//! `serve --in-process`, the old dedicated UIA thread.
//!
//! The worker (`skyclimb uia-worker`, the same executable) owns every UIA COM object and the
//! RuntimeId-to-element map. The server keeps sessions, refs, revisions, outlines, diffs, approvals,
//! marks and stop handling, and talks to the worker over the child's stdin and stdout (`wire.rs`).
//!
//! Every request has a deadline. When it passes, or the worker dies, or the user stops while a call has
//! been in flight for longer than [`STOP_GRACE`], the worker process is terminated (TerminateProcess)
//! and a fresh one takes over: the warm standby when there is one. The in-flight call is reported as
//! not answered and is never retried if it was an action; plain reads are retried once after a crash.
//! A new worker remembers no elements, so every ref is re-validated by RuntimeId (a full read) the
//! next time it is used. All workers live in a kill-on-close job object, so none outlives the server.

use std::fs::File;
use std::io::BufReader;
use std::os::windows::io::AsHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

use skyclimb_input::StopSignal;

use crate::sys::uia::{self, Acquired, Dispatch, ElKey, Fresh, Limits, Node, Part, Pattern, Pointed, RunError, Worker};
use crate::sys::win32::Hwnd;
use crate::wire::{self, Req, Resp, Shot};

/// A stop kills the worker once the call in flight has run this long.
pub const STOP_GRACE: Duration = Duration::from_millis(300);
/// A new worker must report ready within this.
const STARTUP: Duration = Duration::from_secs(10);
/// How often a waiting call looks at the stop signal.
const POLL: Duration = Duration::from_millis(20);
const CONNECTION_MS: u32 = 2000;
/// UIA's own transaction timeout. In the worker it sits above the server's deadline, which then decides.
const TRANSACTION_MS_THREAD: u32 = 5000;
const TRANSACTION_MS_WORKER: u32 = 20_000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// UIA on a thread of the server process (`--in-process`).
    Thread,
    /// UIA in a worker process; `standby` keeps a second, warm one ready.
    Process { standby: bool },
}

/// One worker process and the pipe to it.
struct Conn {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Vec<u8>>,
    pid: u32,
    ready: bool,
    born: Instant,
}

fn spawn_conn(exe: &PathBuf) -> Result<Conn, String> {
    let mut cmd = Command::new(exe);
    cmd.arg("uia-worker");
    // The worker reads the stop word right before each mutating call (see stopcell).
    if let Some(n) = crate::stopcell::name() {
        cmd.env(crate::stopcell::ENV, n);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("start UIA worker: {e}"))?;
    if let Err(e) = crate::sys::job::adopt(&child) {
        // The worker still exits when its stdin closes; only a hung one could linger.
        eprintln!("skyclimb: UIA worker not in the kill-on-close job: {e}");
    }
    let (Some(stdout), Some(stdin)) = (child.stdout.take(), child.stdin.take()) else {
        let _ = child.kill();
        return Err("UIA worker pipes missing".into());
    };
    let (tx, rx) = channel();
    let pid = child.id();
    thread::Builder::new()
        .name(format!("uia-worker-{pid}"))
        .spawn(move || {
            let mut r = BufReader::with_capacity(64 * 1024, stdout);
            while let Ok(Some(f)) = wire::read_frame(&mut r) {
                if tx.send(f).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Conn {
        child,
        stdin,
        rx,
        pid,
        ready: false,
        born: Instant::now(),
    })
}

/// Waits for the worker's first frame.
fn await_ready(c: &mut Conn) -> Result<(), String> {
    if c.ready {
        return Ok(());
    }
    let left = STARTUP.saturating_sub(c.born.elapsed()).max(Duration::from_millis(1));
    match c.rx.recv_timeout(left) {
        Ok(f) => match wire::decode_resp(&f) {
            Ok(Resp::Ready { .. }) => {
                c.ready = true;
                Ok(())
            }
            Ok(other) => Err(format!("UIA worker said {other:?} first")),
            Err(e) => Err(format!("UIA worker: {e}")),
        },
        Err(RecvTimeoutError::Timeout) => Err(format!("UIA worker not ready within {} s", STARTUP.as_secs())),
        Err(RecvTimeoutError::Disconnected) => Err("UIA worker exited during startup".into()),
    }
}

/// Terminates a worker and reaps it off this thread.
fn discard(c: Conn) {
    let Conn { mut child, stdin, .. } = c;
    drop(stdin);
    let _ = child.kill();
    let _ = thread::Builder::new().name("uia-worker-reap".into()).spawn(move || {
        let _ = child.wait();
    });
}

/// What went wrong in one call, before recovery.
enum Fail {
    Timeout,
    Gone,
    Stopped,
}

/// The supervisor of the worker processes.
pub struct ProcClient {
    exe: PathBuf,
    cur: Option<Conn>,
    standby: Option<Conn>,
    use_standby: bool,
    stop: Option<StopSignal>,
    /// Workers replaced so far (deadline, crash, stop).
    pub restarts: u64,
    /// Time to put the next worker in place after the last kill, in microseconds.
    pub last_recovery_us: u64,
}

impl ProcClient {
    /// Starts a worker and waits until it is ready; with `standby`, also starts a second one.
    pub fn start(standby: bool, stop: Option<StopSignal>) -> Result<ProcClient, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut cur = spawn_conn(&exe)?;
        if let Err(e) = await_ready(&mut cur) {
            discard(cur);
            return Err(e);
        }
        let standby_conn = if standby { spawn_conn(&exe).ok() } else { None };
        Ok(ProcClient {
            exe,
            cur: Some(cur),
            standby: standby_conn,
            use_standby: standby,
            stop,
            restarts: 0,
            last_recovery_us: 0,
        })
    }

    /// The active worker's pid.
    pub fn pid(&self) -> Option<u32> {
        self.cur.as_ref().map(|c| c.pid)
    }

    /// Pids of the active worker and the standby.
    pub fn pids(&self) -> Vec<u32> {
        self.cur.iter().chain(self.standby.iter()).map(|c| c.pid).collect()
    }

    /// Kills the active worker and puts the standby (or a new one) in its place; starts a new standby.
    fn recover(&mut self) {
        let t = Instant::now();
        if let Some(c) = self.cur.take() {
            discard(c);
        }
        self.restarts += 1;
        // The standby, unless it died while it waited.
        let next = self.standby.take().and_then(|mut s| match s.child.try_wait() {
            Ok(None) => Some(s),
            _ => {
                discard(s);
                None
            }
        });
        self.cur = next.or_else(|| spawn_conn(&self.exe).ok());
        if self.use_standby {
            self.standby = spawn_conn(&self.exe).ok();
        }
        self.last_recovery_us = t.elapsed().as_micros() as u64;
    }

    fn exchange(&mut self, req: &Req, deadline: Duration) -> Result<Resp, Fail> {
        let stop = self.stop.clone();
        let c = self.cur.as_mut().ok_or(Fail::Gone)?;
        await_ready(c).map_err(|e| {
            eprintln!("skyclimb: {e}");
            Fail::Gone
        })?;
        wire::write_frame(&mut c.stdin, |w| w.req(req)).map_err(|_| Fail::Gone)?;
        let t0 = Instant::now();
        loop {
            let left = deadline.saturating_sub(t0.elapsed());
            match c.rx.recv_timeout(left.min(POLL)) {
                Ok(f) => {
                    return wire::decode_resp(&f).map_err(|e| {
                        eprintln!("skyclimb: bad frame from the UIA worker: {e}");
                        Fail::Gone
                    });
                }
                Err(RecvTimeoutError::Disconnected) => return Err(Fail::Gone),
                Err(RecvTimeoutError::Timeout) => {
                    let el = t0.elapsed();
                    if el >= deadline {
                        return Err(Fail::Timeout);
                    }
                    if el >= STOP_GRACE && stop.as_ref().is_some_and(|s| s.is_set()) {
                        return Err(Fail::Stopped);
                    }
                }
            }
        }
    }

    /// Sends one request and waits up to `deadline` for its answer. On any failure the worker is
    /// replaced before this returns.
    pub fn call(&mut self, req: &Req, deadline: Duration) -> Result<Resp, RunError> {
        if self.cur.is_none() {
            self.recover();
        }
        match self.exchange(req, deadline) {
            Ok(Resp::Bad(e)) => {
                eprintln!("skyclimb: the UIA worker refused a request: {e}");
                Err(RunError::WorkerGone)
            }
            Ok(r) => Ok(r),
            Err(f) => {
                self.recover();
                Err(match f {
                    Fail::Timeout => RunError::Timeout,
                    Fail::Gone => RunError::WorkerGone,
                    Fail::Stopped => RunError::Stopped,
                })
            }
        }
    }
}

impl Drop for ProcClient {
    fn drop(&mut self) {
        for c in self.cur.take().into_iter().chain(self.standby.take()) {
            discard(c);
        }
    }
}

/// What `Link::text_rects` answers.
pub type TextRects = Result<Result<Option<Vec<[i32; 4]>>, String>, RunError>;
pub type BeforeCaret = Result<Result<Option<(String, bool)>, String>, RunError>;
pub type RichText = Result<Result<Option<String>, String>, RunError>;

/// The engine's link, shared with the marks tracker (which only ever `try_lock`s it, so a tool call
/// never waits on the tracker for longer than one of its short reads).
pub type Shared = std::sync::Arc<std::sync::Mutex<Link>>;

pub fn lock(s: &Shared) -> Result<std::sync::MutexGuard<'_, Link>, String> {
    s.lock().map_err(|_| "UIA link lock poisoned".to_string())
}

/// The server's handle on UI Automation. One per server, so the size of the process variant does not matter.
#[allow(clippy::large_enum_variant)]
pub enum Link {
    Thread(Worker),
    Proc(ProcClient),
}

fn unexpected<T>(r: Resp) -> Result<T, RunError> {
    eprintln!("skyclimb: unexpected answer from the UIA worker: {r:?}");
    Err(RunError::WorkerGone)
}

impl Link {
    pub fn start(mode: Mode, stop: Option<StopSignal>) -> Result<Link, String> {
        Ok(match mode {
            Mode::Thread => Link::Thread(Worker::spawn(CONNECTION_MS, TRANSACTION_MS_THREAD)?),
            Mode::Process { standby } => Link::Proc(ProcClient::start(standby, stop)?),
        })
    }

    pub fn mode(&self) -> Mode {
        match self {
            Link::Thread(_) => Mode::Thread,
            Link::Proc(p) => Mode::Process { standby: p.use_standby },
        }
    }

    /// The active worker process, if UIA runs in one.
    pub fn worker_pid(&self) -> Option<u32> {
        match self {
            Link::Thread(_) => None,
            Link::Proc(p) => p.pid(),
        }
    }

    pub fn restarts(&self) -> u64 {
        match self {
            Link::Thread(_) => 0,
            Link::Proc(p) => p.restarts,
        }
    }

    /// After a timeout or a gone worker: the thread link starts a new UIA thread (the old one is
    /// abandoned); the process link has already replaced its worker.
    pub fn respawn(&mut self) -> String {
        match self {
            Link::Thread(w) => match Worker::spawn(CONNECTION_MS, TRANSACTION_MS_THREAD) {
                Ok(n) => {
                    *w = n;
                    String::new()
                }
                Err(e) => format!("; UIA thread restart failed: {e}"),
            },
            Link::Proc(p) => format!("; UIA worker restarted ({} ms)", p.last_recovery_us / 1000),
        }
    }

    /// A read: retried once on a fresh worker when the worker died (never after a timeout or a stop).
    fn read_call(&mut self, req: Req, timeout: Duration) -> Result<Resp, RunError> {
        let Link::Proc(p) = self else {
            return Err(RunError::WorkerGone);
        };
        match p.call(&req, timeout) {
            Err(RunError::WorkerGone) => p.call(&req, timeout),
            r => r,
        }
    }

    pub fn read_window(
        &mut self,
        main: Hwnd,
        extra: Vec<Hwnd>,
        limits: Limits,
        timeout: Duration,
    ) -> Result<Result<Acquired, String>, RunError> {
        if let Link::Thread(w) = self {
            return w.run(timeout, move |u| u.read_window(main, &extra, limits));
        }
        match self.read_call(Req::ReadWindow { main, extra, limits }, timeout)? {
            Resp::Acq(a) => Ok(a),
            r => unexpected(r),
        }
    }

    pub fn read_part(
        &mut self,
        main: Hwnd,
        part: Part,
        limits: Limits,
        timeout: Duration,
    ) -> Result<Result<Option<Acquired>, String>, RunError> {
        if let Link::Thread(w) = self {
            return w.run(timeout, move |u| u.read_part(main, &part, limits));
        }
        match self.read_call(Req::ReadPart { main, part, limits }, timeout)? {
            Resp::Part(a) => Ok(a),
            r => unexpected(r),
        }
    }

    pub fn refresh(&mut self, main: Hwnd, key: &ElKey, timeout: Duration) -> Result<Fresh, RunError> {
        let key = key.clone();
        if let Link::Thread(w) = self {
            return w.run(timeout, move |u| u.refresh(main, &key));
        }
        match self.read_call(Req::Refresh { main, key }, timeout)? {
            Resp::Fresh(f) => Ok(f),
            r => unexpected(r),
        }
    }

    /// The remembered element's fresh state, for an act (None: resolve with a full read).
    pub fn resolve_live(&mut self, main: Hwnd, key: &ElKey, timeout: Duration) -> Result<Option<Node>, RunError> {
        let key = key.clone();
        if let Link::Thread(w) = self {
            return w.run(timeout, move |u| u.resolve_live(main, &key));
        }
        match self.read_call(Req::ResolveLive { main, key }, timeout)? {
            Resp::Node(n) => Ok(n),
            r => unexpected(r),
        }
    }

    /// One pattern call. Never retried: a worker that died or was killed may have made the call.
    pub fn dispatch(&mut self, main: Hwnd, key: &ElKey, pattern: Pattern, expect: u64, timeout: Duration) -> Result<Dispatch, RunError> {
        let key = key.clone();
        match self {
            Link::Thread(w) => w.run(timeout, move |u| u.dispatch_key(main, &key, pattern, expect)),
            Link::Proc(p) => match p.call(
                &Req::Dispatch {
                    main,
                    key,
                    pattern,
                    expect,
                },
                timeout,
            )? {
                Resp::Dispatch(d) => Ok(d),
                r => unexpected(r),
            },
        }
    }

    /// Makes a lazy accessibility tree (Chromium) turn on. Returns how many queries answered.
    pub fn poke(&mut self, h: Hwnd, timeout: Duration) -> Result<u32, RunError> {
        if let Link::Thread(w) = self {
            return w.run(timeout, move |u| u.poke(h));
        }
        match self.read_call(Req::Poke { h }, timeout)? {
            Resp::Done => Ok(0),
            r => unexpected(r),
        }
    }

    /// The element with keyboard focus, when it is in `main` or one of its windows (remembered there).
    pub fn focused(&mut self, main: Hwnd, timeout: Duration) -> Result<Option<Node>, RunError> {
        if let Link::Thread(w) = self {
            return w.run(timeout, move |u| u.focused(main));
        }
        match self.read_call(Req::Focused { main }, timeout)? {
            Resp::Node(n) => Ok(n),
            r => unexpected(r),
        }
    }

    /// The element under a physical screen point, its ancestors and its top-level window.
    pub fn element_at(
        &mut self,
        x: i32,
        y: i32,
        skip_pid: u32,
        only_pid: u32,
        timeout: Duration,
    ) -> Result<Result<Pointed, String>, RunError> {
        if let Link::Thread(w) = self {
            return w.run(timeout, move |u| u.element_at(x, y, skip_pid, only_pid));
        }
        match self.read_call(Req::FromPoint { x, y, skip_pid, only_pid }, timeout)? {
            Resp::Point(p) => Ok(p),
            r => unexpected(r),
        }
    }

    /// A PNG of window `h`, cropped, masked and scaled (see `Req::Capture`).
    pub fn capture(
        &mut self,
        h: Hwnd,
        crop: [i32; 4],
        masks: Vec<[i32; 4]>,
        max_side: u32,
        timeout: Duration,
    ) -> Result<Result<Shot, String>, RunError> {
        if let Link::Thread(w) = self {
            return w.run(timeout, move |_| crate::extras::shot(h, crop, &masks, max_side));
        }
        match self.read_call(Req::Capture { h, crop, masks, max_side }, timeout)? {
            Resp::Image(i) => Ok(i),
            r => unexpected(r),
        }
    }

    /// Screen rects of `phrase` in a remembered element's text; Ok(None) without a TextPattern.
    pub fn text_rects(&mut self, main: Hwnd, key: &ElKey, phrase: &str, timeout: Duration) -> TextRects {
        let (key, phrase) = (key.clone(), phrase.to_string());
        if let Link::Thread(w) = self {
            return w.run(timeout, move |u| u.text_rects(main, &key, &phrase));
        }
        match self.read_call(Req::TextRects { main, key, phrase }, timeout)? {
            Resp::Rects(r) => Ok(r),
            r => unexpected(r),
        }
    }

    /// V-5: the `n` characters before the caret in a remembered element, and whether the selection
    /// is a bare caret; Ok(None) without a TextPattern.
    pub fn before_caret(&mut self, main: Hwnd, key: &ElKey, n: u32, timeout: Duration) -> BeforeCaret {
        let key = key.clone();
        if let Link::Thread(w) = self {
            return w.run(timeout, move |u| u.before_caret(main, &key, n));
        }
        match self.read_call(Req::BeforeCaret { main, key, n }, timeout)? {
            Resp::Caret(r) => Ok(r),
            r => unexpected(r),
        }
    }

    /// A remembered element's text with its formatting, rendered; Ok(None) without a TextPattern.
    pub fn rich_text(&mut self, main: Hwnd, key: &ElKey, label: &str, timeout: Duration) -> RichText {
        let (key, label) = (key.clone(), label.to_string());
        if let Link::Thread(w) = self {
            return w.run(timeout, move |u| u.rich_text(main, &key, &label));
        }
        match self.read_call(Req::RichText { main, key, label }, timeout)? {
            Resp::Rich(r) => Ok(r),
            r => unexpected(r),
        }
    }

    /// Made-up nodes through the whole path (bench only).
    pub fn synthetic(&mut self, n: u32, timeout: Duration) -> Result<Acquired, RunError> {
        match self {
            Link::Thread(w) => w.run(timeout, move |_| wire::synthetic(n)),
            Link::Proc(p) => match p.call(&Req::Synthetic { n }, timeout)? {
                Resp::Acq(Ok(a)) => Ok(a),
                r => unexpected(r),
            },
        }
    }

    /// One round trip with no UIA work (bench only).
    pub fn ping(&mut self, timeout: Duration) -> Result<(), RunError> {
        match self {
            Link::Thread(w) => w.run(timeout, |_| ()),
            Link::Proc(p) => match p.call(&Req::Ping, timeout)? {
                Resp::Pong { .. } => Ok(()),
                r => unexpected(r),
            },
        }
    }

    /// Pids of the worker processes (active first).
    pub fn pids(&self) -> Vec<u32> {
        match self {
            Link::Thread(_) => Vec::new(),
            Link::Proc(p) => p.pids(),
        }
    }

    /// Kills the active worker as a deadline would and puts the next in place; returns the time taken.
    pub fn force_recover(&mut self) -> Option<Duration> {
        match self {
            Link::Thread(_) => None,
            Link::Proc(p) => {
                let t = Instant::now();
                p.recover();
                Some(t.elapsed())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The worker process
// ---------------------------------------------------------------------------

fn handle(u: &uia::Uia, req: Req) -> Resp {
    match req {
        Req::Ping => Resp::Pong { pid: std::process::id() },
        Req::ReadWindow { main, extra, limits } => Resp::Acq(u.read_window(main, &extra, limits)),
        Req::ReadPart { main, part, limits } => Resp::Part(u.read_part(main, &part, limits)),
        Req::Refresh { main, key } => Resp::Fresh(u.refresh(main, &key)),
        Req::ResolveLive { main, key } => Resp::Node(u.resolve_live(main, &key)),
        Req::Dispatch {
            main,
            key,
            pattern,
            expect,
        } => Resp::Dispatch(u.dispatch_key(main, &key, pattern, expect)),
        Req::Poke { h } => {
            u.poke(h);
            Resp::Done
        }
        Req::Synthetic { n } => Resp::Acq(Ok(wire::synthetic(n))),
        Req::FromPoint { x, y, skip_pid, only_pid } => Resp::Point(u.element_at(x, y, skip_pid, only_pid)),
        Req::Capture { h, crop, masks, max_side } => Resp::Image(crate::extras::shot(h, crop, &masks, max_side)),
        Req::TextRects { main, key, phrase } => Resp::Rects(u.text_rects(main, &key, &phrase)),
        Req::BeforeCaret { main, key, n } => Resp::Caret(u.before_caret(main, &key, n)),
        Req::RichText { main, key, label } => Resp::Rich(u.rich_text(main, &key, &label)),
        Req::Focused { main } => Resp::Node(u.focused(main)),
    }
}

/// `skyclimb uia-worker`: answers requests on stdin until it closes. Nothing else goes to stdout.
pub fn worker_main() -> Result<(), String> {
    crate::stopcell::attach_from_env();
    let inp = std::io::stdin().as_handle().try_clone_to_owned().map_err(|e| e.to_string())?;
    let out = std::io::stdout().as_handle().try_clone_to_owned().map_err(|e| e.to_string())?;
    let mut inp = BufReader::with_capacity(64 * 1024, File::from(inp));
    let mut out = File::from(out);
    uia::run_here(CONNECTION_MS, TRANSACTION_MS_WORKER, |u| -> Result<(), String> {
        wire::write_frame(&mut out, |w| w.resp(&Resp::Ready { pid: std::process::id() })).map_err(|e| e.to_string())?;
        while let Some(f) = wire::read_frame(&mut inp).map_err(|e| e.to_string())? {
            let resp = match wire::decode_req(&f) {
                Ok(r) => handle(u, r),
                Err(e) => Resp::Bad(e),
            };
            wire::write_frame(&mut out, |w| w.resp(&resp)).map_err(|e| e.to_string())?;
        }
        Ok(())
    })?
}
