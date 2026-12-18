//! The agent's own on-screen pointer during `serve` (skyclimb-overlay). Display only: it never moves the
//! real mouse, sends no input and takes no focus.
//!
//! The pointer shows speed and never sets it. In every mode but `deliberate` an act starts the glide
//! toward the ref's last known rect before the fresh re-resolve read and dispatches as soon as that read
//! validates, wherever the pointer is. The click ring is queued when the dispatch returns, so it plays on
//! the control. `deliberate` waits (at most 600 ms) for arrival before dispatching.
//!
//! The overlay plays its queue strictly in order and the only call that cuts a running glide is `hide()`.
//! So that acts in quick succession do not stack glides behind each other, a target that arrives while the
//! previous glide is still playing is sent with a 0 ms duration (a snap that runs right after it).
//!
//! The overlay can never fail or block an act: every overlay error is counted and ignored, the first start
//! waits at most 500 ms, and nothing here waits on the overlay outside `deliberate`.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use skyclimb_overlay::{AnnotOptions, Clear, Done, MoveOptions, Overlay, OverlayOptions, Rect, Shape, Speed, TargetState, Ticket};

use crate::sys::win32;

/// Longest wait for the overlay thread to come up on the first act.
const START_WAIT: Duration = Duration::from_millis(500);
/// Longest wait for arrival in `deliberate` mode.
const DELIBERATE_WAIT: Duration = Duration::from_millis(600);
/// Annotation group of the ring shown on an act's target and the tick or cross after it.
pub const ACT_GROUP: &str = "act";
/// How long the target ring stays while the act runs.
const RING_MS: u32 = 600;
/// How long the tick or cross stays after the act.
const OUTCOME_MS: u32 = 900;
/// A fresh rect whose centre is further than this from where the pointer was sent gets a correcting snap.
const MOVED_PX: i32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    Off,
    Instant,
    #[default]
    Fast,
    Balanced,
    Deliberate,
}

impl Mode {
    pub fn parse(s: &str) -> Result<Mode, String> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "off" => Mode::Off,
            "instant" => Mode::Instant,
            "fast" => Mode::Fast,
            "balanced" => Mode::Balanced,
            "deliberate" => Mode::Deliberate,
            other => return Err(format!("unknown pointer mode {other:?} (off, instant, fast, balanced, deliberate)")),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Instant => "instant",
            Mode::Fast => "fast",
            Mode::Balanced => "balanced",
            Mode::Deliberate => "deliberate",
        }
    }

    fn speed(self) -> Speed {
        match self {
            Mode::Off | Mode::Instant => Speed::Instant,
            Mode::Fast => Speed::Fast,
            Mode::Balanced => Speed::Balanced,
            Mode::Deliberate => Speed::Deliberate,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Settings {
    pub mode: Mode,
    /// Let screenshots and recordings see the pointer (off by default).
    pub visible_in_capture: bool,
}

enum State {
    Idle,
    Starting(Receiver<skyclimb_overlay::Result<Overlay>>),
    Ready(Overlay),
    Failed,
}

/// Rect in the overlay's form, if it is non-empty and on some monitor.
fn usable(r: [i32; 4], offscreen: bool) -> Option<Rect> {
    let rect = Rect {
        left: r[0],
        top: r[1],
        right: r[2],
        bottom: r[3],
    };
    (!offscreen && rect.width() > 0 && rect.height() > 0 && win32::rect_on_screen(r)).then_some(rect)
}

fn moved(a: Rect, b: Rect) -> bool {
    let (ax, ay) = a.center();
    let (bx, by) = b.center();
    (ax - bx).abs() > MOVED_PX || (ay - by).abs() > MOVED_PX
}

/// Poll a ticket until it finishes or `limit` passes. Never blocks longer than `limit`.
fn wait_bounded(t: &mut Ticket, limit: Duration) -> Option<Done> {
    let start = Instant::now();
    loop {
        if let Some(d) = t.try_done() {
            return Some(d);
        }
        if start.elapsed() >= limit {
            return None;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

/// Handed to the UIA thread; runs between the fresh read and the pattern call.
pub struct Plan {
    ov: Overlay,
    blocking: bool,
    label: String,
    /// Where the early glide went, if it was sent.
    sent: Option<Rect>,
    /// `deliberate` only: the early glide's ticket, to wait on.
    ticket: Option<Ticket>,
    /// The previous glide was still playing when this act began.
    busy: bool,
}

/// What the hook did.
#[derive(Default)]
pub struct Hooked {
    /// A newer glide than the one `Pointer` holds (a correction or late start).
    ticket: Option<(Ticket, Rect)>,
    /// `deliberate`: the early glide, handed back after the wait.
    early: Option<(Ticket, Rect)>,
    pub waited: Duration,
    pub wait_timed_out: bool,
    pub corrected: bool,
    pub errors: u64,
}

impl Plan {
    /// Correct the target from the fresh rect, then wait for arrival in `deliberate` mode.
    pub fn before_dispatch(mut self, fresh: [i32; 4], offscreen: bool) -> Hooked {
        let mut h = Hooked::default();
        if let Some(rect) = usable(fresh, offscreen)
            && self.sent.is_none_or(|s| moved(s, rect))
        {
            // A correction of an early glide snaps; a first glide (no known rect before) glides.
            let mut opts = MoveOptions::label(self.label.clone());
            if self.sent.is_some() || self.busy {
                opts = opts.duration(0);
            }
            match self.ov.target_rect(rect, opts) {
                Ok(t) => {
                    h.corrected = self.sent.is_some();
                    h.ticket = Some((t, rect));
                }
                Err(_) => h.errors += 1,
            }
        }
        if self.blocking {
            let t0 = Instant::now();
            let newest = h.ticket.as_mut().map(|(t, _)| t).or(self.ticket.as_mut());
            if let Some(t) = newest {
                h.wait_timed_out = wait_bounded(t, DELIBERATE_WAIT).is_none();
            }
            h.waited = t0.elapsed();
        }
        h.early = self.ticket.take().zip(self.sent);
        h
    }
}

/// Pointer facts for one act, for the result header and the run log.
#[derive(Debug, Default, Clone, Copy)]
pub struct ActPointer {
    /// The pointer was used for this act.
    pub used: bool,
    /// Overlay calls made (moves and pulses).
    pub calls: u64,
    /// Time the act was held up by the pointer: first start plus the `deliberate` wait.
    pub block: Duration,
    /// The early glide was a snap because the previous glide was still playing.
    pub superseded: bool,
    pub corrected: bool,
    pub wait_timed_out: bool,
    /// Animation time of this act's glide, if it had finished when the result was written.
    pub anim_ms: Option<f64>,
    /// Where the glide ended relative to the target: inside the rect, and distance from its centre.
    pub hit: Option<bool>,
    pub off_px: Option<u64>,
    pub errors: u64,
}

pub struct Pointer {
    settings: Settings,
    state: State,
    /// Shared with the stop and Esc watchers, which clear and park it.
    slot: crate::safety::OvSlot,
    /// Newest glide and the rect it heads for.
    last: Option<(Ticket, Rect)>,
    /// Total overlay errors since the server started.
    pub errors: u64,
}

impl Pointer {
    pub fn new(settings: Settings, slot: crate::safety::OvSlot) -> Pointer {
        Pointer {
            settings,
            state: State::Idle,
            slot,
            last: None,
            errors: 0,
        }
    }

    pub fn mode(&self) -> Mode {
        self.settings.mode
    }

    /// The running overlay for the pointer, starting it on first use. `Off` never starts anything.
    fn overlay(&mut self) -> Option<Overlay> {
        if self.settings.mode == Mode::Off {
            return None;
        }
        self.ensure()
    }

    /// The running overlay for annotations (marks, approval prompts), whatever the pointer mode. With the
    /// pointer off it starts with nothing drawn; the pointer itself never shows.
    pub fn annotations(&mut self) -> Option<Overlay> {
        self.ensure()
    }

    fn ensure(&mut self) -> Option<Overlay> {
        if let State::Idle = self.state {
            let opts = OverlayOptions {
                speed: self.settings.mode.speed(),
                exclude_from_capture: !self.settings.visible_in_capture,
                ..OverlayOptions::default()
            };
            let (tx, rx) = mpsc::channel();
            let spawned = thread::Builder::new().name("pointer-start".into()).spawn(move || {
                let _ = tx.send(Overlay::start(opts));
            });
            self.state = match spawned {
                Ok(_) => State::Starting(rx),
                Err(_) => {
                    self.errors += 1;
                    State::Failed
                }
            };
        }
        if let State::Starting(rx) = &self.state {
            let got = match rx.recv_timeout(START_WAIT) {
                Ok(r) => Some(r),
                Err(RecvTimeoutError::Timeout) => match rx.try_recv() {
                    Ok(r) => Some(r),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => Some(Err(skyclimb_overlay::Error::Closed)),
                },
                Err(RecvTimeoutError::Disconnected) => Some(Err(skyclimb_overlay::Error::Closed)),
            };
            match got {
                Some(Ok(ov)) => {
                    if let Ok(mut g) = self.slot.lock() {
                        *g = Some(ov.clone());
                    }
                    self.state = State::Ready(ov);
                }
                Some(Err(_)) => {
                    self.errors += 1;
                    self.state = State::Failed;
                }
                // Still starting: skip the pointer for this act, look again next time.
                None => {}
            }
        }
        match &self.state {
            State::Ready(ov) => Some(ov.clone()),
            _ => None,
        }
    }

    /// Start the glide toward the ref's last known rect. Never waits except for the first start (500 ms max).
    pub fn begin(&mut self, known: Option<[i32; 4]>, label: &str) -> (Option<Plan>, ActPointer) {
        let mut ap = ActPointer::default();
        let t0 = Instant::now();
        let ov = self.overlay();
        ap.block = t0.elapsed();
        let Some(ov) = ov else { return (None, ap) };
        ap.used = true;
        let busy = self.last.as_mut().is_some_and(|(t, _)| t.try_done().is_none());
        let blocking = self.settings.mode == Mode::Deliberate;
        let mut sent = None;
        let mut ticket = None;
        if let Some(rect) = known.and_then(|r| usable(r, false)) {
            let mut opts = MoveOptions::label(label);
            if busy {
                opts = opts.duration(0);
                ap.superseded = true;
            }
            ap.calls += 1;
            match ov.target_rect(rect, opts) {
                Ok(t) => {
                    sent = Some(rect);
                    // A brief ring on the target while the act runs, so the user sees what is acted on. Queued,
                    // never waited for: the act does not slow down.
                    ap.calls += 1;
                    let ring = Shape::Target {
                        rect,
                        state: TargetState::Active,
                        n: None,
                    };
                    let _ = ov.clear(Clear::Group(ACT_GROUP.into()));
                    if ov.annotate(ring, AnnotOptions::group(ACT_GROUP).ttl(RING_MS)).is_err() {
                        ap.errors += 1;
                    }
                    if blocking {
                        ticket = Some(t);
                    } else {
                        self.last = Some((t, rect));
                    }
                }
                Err(_) => ap.errors += 1,
            }
        }
        let plan = Plan {
            ov,
            blocking,
            label: label.to_string(),
            sent,
            ticket,
            busy,
        };
        (Some(plan), ap)
    }

    /// After dispatch: take what the hook did, queue the click ring when `pulse` (click-type patterns) and
    /// add this act's overlay errors to the total.
    /// A pure set_value or focus gets no ring; the label shown with the glide stays.
    pub fn after(&mut self, ap: &mut ActPointer, hooked: Option<Hooked>, pulse: bool) {
        if !ap.used {
            return;
        }
        if let Some(h) = hooked {
            ap.block += h.waited;
            ap.wait_timed_out = h.wait_timed_out;
            ap.corrected = h.corrected;
            ap.errors += h.errors;
            ap.calls += u64::from(h.ticket.is_some());
            if let Some(newest) = h.ticket.or(h.early) {
                self.last = Some(newest);
            }
        }
        // Only a pointer that went somewhere this act gets a ring.
        if pulse
            && ap.calls > 0
            && let State::Ready(ov) = &self.state
        {
            ap.calls += 1;
            if ov.click_pulse().is_err() {
                ap.errors += 1;
            }
        }
        self.errors += ap.errors;
    }

    /// A tick (`ok`) or a cross on the target the act went to, shown briefly. Never waits.
    pub fn outcome(&mut self, ap: &ActPointer, ok: bool) {
        if !ap.used || ap.calls == 0 {
            return;
        }
        let (Some((_, rect)), State::Ready(ov)) = (self.last.as_ref(), &self.state) else {
            return;
        };
        let _ = ov.clear(Clear::Group(ACT_GROUP.into()));
        let mark = Shape::Target {
            rect: *rect,
            state: if ok { TargetState::Done } else { TargetState::Wrong },
            n: None,
        };
        if ov.annotate(mark, AnnotOptions::group(ACT_GROUP).ttl(OUTCOME_MS)).is_err() {
            self.errors += 1;
        }
    }

    /// Fill in arrival facts if the glide has finished. Never waits.
    pub fn finish(&mut self, ap: &mut ActPointer) {
        if !ap.used {
            return;
        }
        if ap.calls > 0
            && let Some((t, rect)) = self.last.as_mut()
            && let Some(d) = t.try_done()
            && !d.interrupted
        {
            ap.anim_ms = Some(d.anim_ms);
            let (cx, cy) = rect.center();
            let (x, y) = d.at;
            ap.hit = Some(x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom);
            let (dx, dy) = ((x - cx) as f64, (y - cy) as f64);
            ap.off_px = Some((dx * dx + dy * dy).sqrt().round() as u64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        assert_eq!(Mode::parse("Fast"), Ok(Mode::Fast));
        assert_eq!(Mode::parse("off"), Ok(Mode::Off));
        assert_eq!(Mode::parse("deliberate"), Ok(Mode::Deliberate));
        assert!(Mode::parse("slow").is_err());
        assert_eq!(Mode::default(), Mode::Fast);
        for m in [Mode::Off, Mode::Instant, Mode::Fast, Mode::Balanced, Mode::Deliberate] {
            assert_eq!(Mode::parse(m.name()), Ok(m));
        }
    }

    #[test]
    fn off_starts_nothing() {
        let mut p = Pointer::new(Settings::default(), Default::default());
        p.settings.mode = Mode::Off;
        let (plan, ap) = p.begin(Some([0, 0, 10, 10]), "x");
        assert!(plan.is_none());
        assert!(!ap.used);
        assert!(matches!(p.state, State::Idle));
    }

    #[test]
    fn empty_rects_are_skipped() {
        assert!(usable([0, 0, 0, 0], false).is_none());
        assert!(usable([10, 10, 5, 20], false).is_none());
        assert!(usable([0, 0, 10, 10], true).is_none());
    }
}
