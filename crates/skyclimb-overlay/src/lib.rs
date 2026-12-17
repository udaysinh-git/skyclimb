//! skyclimb-overlay: a second, agent-owned pointer drawn over the Windows desktop.
//!
//! skyclimb acts through UI Automation patterns, so the real mouse never moves. This crate draws a
//! separate pointer that glides to each control the agent is about to use and shows a click ring when it
//! acts, so a person can follow along. It is display only: it sends no input, never takes focus, never
//! reads other windows, and by default stays out of screenshots (`WDA_EXCLUDEFROMCAPTURE`).
//!
//! All coordinates are physical screen pixels (per-monitor DPI aware v2), the same space UI Automation
//! bounding rectangles use for a per-monitor aware client.
//!
//! ```no_run
//! use skyclimb_overlay::{MoveOptions, Overlay, OverlayOptions, Rect};
//! let ov = Overlay::start(OverlayOptions::default())?;
//! ov.target_rect(Rect::from_xywh(400, 300, 120, 32), MoveOptions::label("Save").wait())?;
//! ov.click_pulse()?;
//! # Ok::<(), skyclimb_overlay::Error>(())
//! ```
#![deny(unsafe_code)]

mod anim;
mod engine;
mod raster;
#[allow(unsafe_code)]
mod sys;

use std::fmt;
use std::str::FromStr;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use engine::{ActionKind, Cmd};

/// Read-only helpers used by the demo and benchmarks: monitors, the real pointer, focus, memory, CPU.
pub mod diag {
    pub use crate::sys::{
        MonitorInfo, cursor_pos, dpi_at, foreground_window, monitors, process_cpu, process_memory, set_process_per_monitor_v2, window_pid,
    };
}

/// Longest label shown beside the pointer, in characters. Longer labels are cut with an ellipsis.
pub const MAX_LABEL_CHARS: usize = 40;

/// How quickly the pointer travels. Scales every glide; `Instant` teleports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Speed {
    Deliberate,
    #[default]
    Balanced,
    Fast,
    Instant,
}

impl FromStr for Speed {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Speed, String> {
        match s.to_ascii_lowercase().as_str() {
            "deliberate" | "slow" => Ok(Speed::Deliberate),
            "balanced" | "normal" => Ok(Speed::Balanced),
            "fast" => Ok(Speed::Fast),
            "instant" | "off" => Ok(Speed::Instant),
            _ => Err(format!("unknown speed: {s} (deliberate, balanced, fast, instant)")),
        }
    }
}

/// A screen rectangle in physical pixels, right and bottom exclusive (the UIA `BoundingRectangle` shape).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn from_xywh(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn center(&self) -> (i32, i32) {
        (self.left + self.width() / 2, self.top + self.height() / 2)
    }
}

#[derive(Debug, Clone)]
pub struct OverlayOptions {
    pub speed: Speed,
    /// Keep the overlay out of screenshots and recordings. Turn off to record a demo of the overlay itself.
    pub exclude_from_capture: bool,
    /// Pointer colour as `0xRRGGBB`.
    pub accent: u32,
    /// Fade the pointer out after this long with nothing to do. `None` keeps it on screen.
    pub park_after_ms: Option<u32>,
    /// Where the pointer first appears. Defaults to the real pointer's position, read once at start.
    pub start_at: Option<(i32, i32)>,
}

impl Default for OverlayOptions {
    fn default() -> OverlayOptions {
        OverlayOptions {
            speed: Speed::Balanced,
            exclude_from_capture: true,
            accent: 0xF2542D,
            park_after_ms: Some(3000),
            start_at: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MoveOptions {
    /// Glide length. `None` picks one from the distance (about 120 to 350 ms). The speed setting scales both.
    pub duration_ms: Option<u32>,
    /// Text beside the pointer, such as the control's name. `None` keeps the current label, `Some("")` clears it.
    pub label: Option<String>,
    /// Block in `move_to` / `target_rect` until the pointer arrives.
    pub wait: bool,
}

impl MoveOptions {
    pub fn label(text: impl Into<String>) -> MoveOptions {
        MoveOptions {
            label: Some(text.into()),
            ..MoveOptions::default()
        }
    }
    pub fn duration(mut self, ms: u32) -> MoveOptions {
        self.duration_ms = Some(ms);
        self
    }
    pub fn wait(mut self) -> MoveOptions {
        self.wait = true;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Move,
    Rect,
    Pulse,
    Label,
    Show,
    Park,
    Speed,
    Sync,
}

impl Kind {
    /// Moves, rects and pulses draw frames; the rest are instant state changes.
    pub fn animated(self) -> bool {
        matches!(self, Kind::Move | Kind::Rect | Kind::Pulse)
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Move => "move",
            Kind::Rect => "rect",
            Kind::Pulse => "pulse",
            Kind::Label => "label",
            Kind::Show => "show",
            Kind::Park => "park",
            Kind::Speed => "speed",
            Kind::Sync => "sync",
        }
    }
}

/// How a queued action went.
#[derive(Debug, Clone, Copy)]
pub struct Done {
    pub kind: Kind,
    /// From the call that queued it until it finished, including time spent waiting behind earlier actions.
    pub total_ms: f64,
    /// The animation itself.
    pub anim_ms: f64,
    /// From the call that queued it until the first frame of it reached the screen.
    pub first_frame_us: Option<u64>,
    /// Cut short by `hide` or `shutdown`.
    pub interrupted: bool,
    /// Where the pointer tip ended, physical pixels.
    pub at: (i32, i32),
    /// Effective DPI of the monitor under the pointer at the end.
    pub dpi: u32,
}

/// Running totals from the overlay thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// Times the overlay thread woke from its wait (frames, commands, deadlines).
    pub wakes: u64,
    /// Pointer frames put on screen.
    pub frames: u64,
}

/// Completion handle for a queued animation.
#[derive(Debug)]
pub struct Ticket {
    rx: Option<Receiver<Done>>,
    done: Option<Done>,
}

impl Ticket {
    /// Block until the animation finishes.
    pub fn wait(mut self) -> Result<Done> {
        if let Some(d) = self.done {
            return Ok(d);
        }
        self.rx.take().ok_or(Error::Closed)?.recv().map_err(|_| Error::Closed)
    }

    /// The result if it has finished, without blocking.
    pub fn try_done(&mut self) -> Option<Done> {
        if self.done.is_none() {
            self.done = self.rx.as_ref().and_then(|rx| rx.try_recv().ok());
        }
        self.done
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The overlay window or its thread could not be created.
    Start(String),
    /// The overlay thread has stopped.
    Closed,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Start(e) => write!(f, "overlay failed to start: {e}"),
            Error::Closed => f.write_str("overlay is closed"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

struct Inner {
    tx: Mutex<Option<Sender<Cmd>>>,
    hwnd: isize,
    thread: Mutex<Option<JoinHandle<()>>>,
    shared: Arc<engine::Shared>,
}

impl Inner {
    fn send(&self, cmd: Cmd) -> Result<()> {
        let guard = self.tx.lock().map_err(|_| Error::Closed)?;
        guard.as_ref().ok_or(Error::Closed)?.send(cmd).map_err(|_| Error::Closed)?;
        sys::wake(self.hwnd);
        Ok(())
    }

    fn stop(&self) {
        let tx = self.tx.lock().ok().and_then(|mut g| g.take());
        if let Some(tx) = tx {
            let _ = tx.send(Cmd::Quit);
            sys::wake(self.hwnd);
        }
        let handle = self.thread.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = handle {
            let _ = h.join();
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Handle to a running overlay. Cheap to clone and safe to share across threads; the overlay stops when
/// the last clone is dropped or `shutdown` is called.
#[derive(Clone)]
pub struct Overlay {
    inner: Arc<Inner>,
}

impl Overlay {
    /// Create the overlay windows on a dedicated thread with its own message loop. Nothing is drawn until
    /// the first move, pulse or `show`.
    pub fn start(opts: OverlayOptions) -> Result<Overlay> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let shared = Arc::new(engine::Shared::default());
        let flag = shared.clone();
        let thread = std::thread::Builder::new()
            .name("skyclimb-overlay".into())
            .spawn(move || engine::run(opts, rx, ready_tx, flag))
            .map_err(|e| Error::Start(e.to_string()))?;
        let hwnd = match ready_rx.recv() {
            Ok(Ok(h)) => h,
            Ok(Err(e)) => {
                let _ = thread.join();
                return Err(Error::Start(e));
            }
            Err(_) => return Err(Error::Start("overlay thread exited".into())),
        };
        Ok(Overlay {
            inner: Arc::new(Inner {
                tx: Mutex::new(Some(tx)),
                hwnd,
                thread: Mutex::new(Some(thread)),
                shared,
            }),
        })
    }

    fn queue(&self, kind: ActionKind, wait: bool) -> Result<Ticket> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner.send(Cmd::Action {
            kind,
            sent: Instant::now(),
            reply,
        })?;
        let ticket = Ticket { rx: Some(rx), done: None };
        if wait {
            let d = ticket.wait()?;
            return Ok(Ticket { rx: None, done: Some(d) });
        }
        Ok(ticket)
    }

    /// Glide to a physical screen point along a slightly curved path with ease-out timing. Animations run
    /// in the order they were queued.
    pub fn move_to(&self, x: i32, y: i32, opts: MoveOptions) -> Result<Ticket> {
        self.queue(
            ActionKind::Move {
                to: (x, y),
                ms: opts.duration_ms,
                label: opts.label,
                rect: None,
            },
            opts.wait,
        )
    }

    /// Glide to the centre of a rect and briefly outline it.
    pub fn target_rect(&self, rect: Rect, opts: MoveOptions) -> Result<Ticket> {
        self.queue(
            ActionKind::Move {
                to: rect.center(),
                ms: opts.duration_ms,
                label: opts.label,
                rect: Some(rect),
            },
            opts.wait,
        )
    }

    /// A short ring at the pointer tip (about 150 ms) to show a click.
    pub fn click_pulse(&self) -> Result<Ticket> {
        self.queue(ActionKind::Pulse, false)
    }

    /// Set or clear the label beside the pointer (at most 40 characters), after the actions queued before it.
    pub fn set_label(&self, label: Option<String>) -> Result<Ticket> {
        self.queue(ActionKind::Label(label), false)
    }

    /// Fade the pointer in where it last was, after the actions queued before it.
    pub fn show(&self) -> Result<Ticket> {
        self.queue(ActionKind::Show, false)
    }

    /// Hide at once, skipping the queue, and drop everything queued (those tickets report `interrupted`).
    pub fn hide(&self) -> Result<()> {
        self.inner.send(Cmd::Hide)
    }

    /// Fade out once the actions queued before it have played, unless another action follows. The next move
    /// brings the pointer back where it was.
    pub fn park(&self) -> Result<Ticket> {
        self.queue(ActionKind::Park, false)
    }

    /// Change the speed for glides queued after this call.
    pub fn set_speed(&self, speed: Speed) -> Result<Ticket> {
        self.queue(ActionKind::Speed(speed), false)
    }

    /// Switch screenshot exclusion on or off while running. Applied when the overlay thread next wakes.
    pub fn set_capture_excluded(&self, on: bool) -> Result<()> {
        self.inner.send(Cmd::Capture(on))
    }

    /// Whether Windows reports the overlay as excluded from capture.
    pub fn capture_excluded(&self) -> bool {
        self.inner.shared.capture_excluded.load(Ordering::Relaxed)
    }

    /// Counters for checking frame pacing and that an idle overlay stays asleep.
    pub fn stats(&self) -> Stats {
        Stats {
            wakes: self.inner.shared.wakes.load(Ordering::Relaxed),
            frames: self.inner.shared.frames.load(Ordering::Relaxed),
        }
    }

    /// Completes once every action queued before it has played.
    pub fn sync(&self) -> Result<Ticket> {
        self.queue(ActionKind::Barrier, false)
    }

    /// Stop the overlay thread and destroy its windows. Further calls on any clone return `Error::Closed`.
    pub fn shutdown(&self) {
        self.inner.stop();
    }
}
