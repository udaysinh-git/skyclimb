//! The overlay thread: owns the windows, runs the animation clock and the message loop.
//!
//! The loop sleeps in `MsgWaitForMultipleObjectsEx` on a waitable timer. While something is moving the
//! timer is armed for the next frame (about 60 fps); when nothing is, it is cancelled or armed for the one
//! future deadline (an outline fading or the pointer parking), so an idle overlay does not wake at all.
//! Annotations share the same clock: they ask for frames only while they animate (see `annots`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::anim::{self, Glide};
use crate::annots::Annots;
use crate::raster::{self, OutlineGeom, PointerLayout, PointerStyle, Rgb, TextMask};
use crate::sys::{self, FrameTimer, Surface};
use crate::{
    AnnotId, AnnotInfo, AnnotOptions, Clear, Dismissed, Done, Geom, Kind, MAX_LABEL_CHARS, OverlayOptions, Rect, Shape, Speed, Target,
};

const FRAME: Duration = Duration::from_micros(16_667);
/// Label text height in logical pixels.
const LABEL_PX: f32 = 12.5;

pub enum ActionKind {
    Move {
        to: (i32, i32),
        ms: Option<u32>,
        label: Option<String>,
        rect: Option<Rect>,
    },
    Pulse,
    /// Instant, ordered state changes.
    Label(Option<String>),
    Show,
    Park,
    Speed(Speed),
    Barrier,
}

impl ActionKind {
    fn kind(&self) -> Kind {
        match self {
            ActionKind::Move { rect: Some(_), .. } => Kind::Rect,
            ActionKind::Move { .. } => Kind::Move,
            ActionKind::Pulse => Kind::Pulse,
            ActionKind::Label(_) => Kind::Label,
            ActionKind::Show => Kind::Show,
            ActionKind::Park => Kind::Park,
            ActionKind::Speed(_) => Kind::Speed,
            ActionKind::Barrier => Kind::Sync,
        }
    }
}

/// Pointer actions go through the ordered queue; everything else applies as soon as it arrives.
pub enum Cmd {
    Action {
        kind: ActionKind,
        sent: Instant,
        reply: SyncSender<Done>,
    },
    Hide,
    Capture(bool),
    /// Change the destination of the glide in progress and drop queued moves.
    Retarget {
        target: Target,
        label: Option<String>,
        sent: Instant,
        reply: SyncSender<Done>,
    },
    /// Snap a running glide to its end.
    FinishNow,
    Annotate {
        id: AnnotId,
        shape: Shape,
        opts: AnnotOptions,
        sent: Instant,
    },
    Update {
        id: AnnotId,
        geom: Geom,
        sent: Instant,
        reply: SyncSender<Result<(), String>>,
    },
    Clear {
        which: Clear,
        reply: SyncSender<usize>,
    },
    List(SyncSender<Vec<AnnotInfo>>),
    Visible(bool),
    Replay(AnnotId),
    Recolor(AnnotId, crate::Color),
    /// Where the pop-up's bar is ("Clear all" goes above it).
    Bar(Option<Rect>),
    /// Remove a dismiss set as the user's cross would.
    Dismiss {
        set: String,
        reply: SyncSender<usize>,
    },
    Quit,
}

/// State the overlay thread shares with Overlay handles.
#[derive(Default)]
pub struct Shared {
    pub capture_excluded: AtomicBool,
    /// Times the thread woke from its wait.
    pub wakes: AtomicU64,
    /// Pointer frames put on screen.
    pub frames: AtomicU64,
    /// Frames in which at least one annotation was drawn or faded.
    pub annot_frames: AtomicU64,
    /// Last annotation id handed out.
    pub next_id: AtomicU64,
    /// The accent colour, `0xRRGGBB`.
    pub accent: AtomicU64,
    /// Where dismissals go (see `Overlay::on_dismiss`).
    pub dismissed: Mutex<Option<Sender<Dismissed>>>,
}

struct Queued {
    kind: ActionKind,
    sent: Instant,
    reply: SyncSender<Done>,
}

struct Running {
    kind: Kind,
    sent: Instant,
    reply: SyncSender<Done>,
    start: Instant,
    ms: f64,
    glide: Option<Glide>,
    first_frame: Option<Instant>,
}

impl Running {
    fn progress(&self, now: Instant) -> f64 {
        if self.ms <= 0.0 {
            return 1.0;
        }
        (now.duration_since(self.start).as_secs_f64() * 1000.0 / self.ms).min(1.0)
    }
}

struct Fade {
    from: f64,
    to: f64,
    start: Instant,
    ms: f64,
}

struct Outline {
    rect: Rect,
    start: Instant,
    hold_until: Instant,
    drawn: bool,
    /// Screen position of each strip that was drawn.
    strips: Vec<(i32, i32)>,
    alpha: u8,
}

/// A finished action whose reply waits for the frame that shows its final state.
struct Finished {
    reply: SyncSender<Done>,
    done: Done,
    sent: Instant,
}

struct Engine {
    accent: Rgb,
    speed: Speed,
    park_after: Option<Duration>,
    shared: Arc<Shared>,
    exclude: bool,

    pointer: Surface,
    outlines: Vec<Surface>,
    annots: Annots,
    timer: FrameTimer,

    pos: (f64, f64),
    dpi: u32,
    label: Option<String>,
    mask: Option<(String, u32, Option<TextMask>)>,
    layout: Option<PointerLayout>,
    dirty: bool,
    drawn_tip: Option<(i32, i32)>,
    drawn_alpha: u8,
    pulse_drawn: bool,

    alpha: f64,
    fade: Option<Fade>,
    last_active: Instant,
    /// A park reached the front of the queue; fade out unless another action follows it.
    park_requested: bool,

    queue: VecDeque<Queued>,
    running: Option<Running>,
    outline: Option<Outline>,
    finished: Vec<Finished>,
    last_frame: Instant,
}

pub fn run(opts: OverlayOptions, rx: Receiver<Cmd>, ready: SyncSender<Result<isize, String>>, shared: Arc<Shared>) {
    sys::set_thread_per_monitor_v2();
    let pointer = match Surface::new() {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let timer = match FrameTimer::new() {
        Ok(t) => t,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let excluded = opts.exclude_from_capture && pointer.set_capture_excluded(true) && pointer.capture_excluded() == Some(true);
    shared.capture_excluded.store(excluded, Ordering::Relaxed);

    let annots = Annots::new(pointer.hwnd(), opts.exclude_from_capture, opts.accent);
    let start = opts
        .start_at
        .or_else(sys::cursor_pos)
        .unwrap_or_else(|| sys::monitors().iter().find(|m| m.primary).map_or((0, 0), |m| m.rect.center()));
    let now = Instant::now();
    let mut e = Engine {
        accent: Rgb::from_u32(opts.accent),
        speed: opts.speed,
        park_after: opts.park_after_ms.map(|ms| Duration::from_millis(ms as u64)),
        shared,
        exclude: opts.exclude_from_capture,
        timer,
        outlines: Vec::new(),
        annots,
        pos: (start.0 as f64, start.1 as f64),
        dpi: sys::dpi_at(start.0, start.1),
        label: None,
        mask: None,
        layout: None,
        dirty: true,
        drawn_tip: None,
        drawn_alpha: 0,
        pulse_drawn: false,
        alpha: 0.0,
        fade: None,
        last_active: now,
        park_requested: false,
        queue: VecDeque::new(),
        running: None,
        outline: None,
        finished: Vec::new(),
        last_frame: now,
        pointer,
    };
    if ready.send(Ok(e.pointer.hwnd())).is_err() {
        return;
    }
    e.run(rx);
}

impl Engine {
    fn run(&mut self, rx: Receiver<Cmd>) {
        loop {
            loop {
                match rx.try_recv() {
                    Ok(Cmd::Quit) | Err(TryRecvError::Disconnected) => {
                        self.cancel_all();
                        return;
                    }
                    Ok(cmd) => self.handle(cmd),
                    Err(TryRecvError::Empty) => break,
                }
            }
            let now = Instant::now();
            self.step(now);
            self.schedule(now);
            sys::wait_and_pump(&self.timer);
            self.shared.wakes.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn scale(&self) -> f64 {
        self.dpi as f64 / 96.0
    }

    fn fade_to(&mut self, to: f64, ms: f64, now: Instant) {
        let target = self.fade.as_ref().map_or(self.alpha, |f| f.to);
        if (target - to).abs() < 1e-6 {
            return;
        }
        let ms = if self.speed == Speed::Instant { 0.0 } else { ms };
        self.fade = Some(Fade {
            from: self.alpha,
            to,
            start: now,
            ms,
        });
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Action { kind, sent, reply } => self.queue.push_back(Queued { kind, sent, reply }),
            Cmd::Hide => {
                self.cancel_all();
                self.park_requested = false;
                self.alpha = 0.0;
                self.fade = None;
            }
            Cmd::Capture(on) => {
                self.exclude = on;
                let mut ok = self.pointer.set_capture_excluded(on);
                for s in &self.outlines {
                    ok &= s.set_capture_excluded(on);
                }
                ok &= self.annots.set_capture_excluded(on);
                self.shared
                    .capture_excluded
                    .store(on && ok && self.pointer.capture_excluded() == Some(true), Ordering::Relaxed);
            }
            Cmd::Retarget {
                target,
                label,
                sent,
                reply,
            } => self.retarget(target, label, sent, reply),
            Cmd::FinishNow => {
                // A glide queued in the same batch has not started yet; start it so it can be snapped.
                if self.running.is_none()
                    && self.queue.front().is_some_and(|q| matches!(q.kind, ActionKind::Move { .. }))
                    && let Some(q) = self.queue.pop_front()
                {
                    self.start(q, Instant::now());
                }
                if let Some(r) = &mut self.running
                    && r.glide.is_some()
                {
                    r.ms = 0.0;
                }
            }
            Cmd::Annotate { id, shape, opts, sent } => self.annots.add(id, shape, opts, sent),
            Cmd::Update { id, geom, sent, reply } => {
                let _ = reply.try_send(self.annots.update(id, &geom, sent));
            }
            Cmd::Clear { which, reply } => {
                let _ = reply.try_send(self.annots.clear(&which));
            }
            Cmd::List(reply) => {
                let _ = reply.try_send(self.annots.list());
            }
            Cmd::Visible(on) => self.annots.set_visible(on),
            Cmd::Replay(id) => self.annots.replay(id),
            Cmd::Recolor(id, c) => self.annots.recolor(id, c),
            Cmd::Bar(bar) => self.annots.set_bar(bar),
            Cmd::Dismiss { set, reply } => {
                let _ = reply.try_send(self.annots.dismiss_set(&set, Instant::now()));
                self.send_dismissed();
            }
            Cmd::Quit => {}
        }
    }

    /// Point the glide in progress somewhere else, starting from where the pointer is now. Queued moves are
    /// dropped (their tickets report `interrupted`); other queued actions stay. With no glide running, the
    /// move goes to the front of the queue.
    fn retarget(&mut self, target: Target, label: Option<String>, sent: Instant, reply: SyncSender<Done>) {
        let now = Instant::now();
        let mut kept = VecDeque::with_capacity(self.queue.len());
        while let Some(q) = self.queue.pop_front() {
            if matches!(q.kind, ActionKind::Move { .. }) {
                let d = self.done(q.kind.kind(), q.sent, now, now, None, true);
                let _ = q.reply.try_send(d);
            } else {
                kept.push_back(q);
            }
        }
        self.queue = kept;
        let (to, rect) = match target {
            Target::Point(x, y) => ((x, y), None),
            Target::Rect(r) => (r.center(), Some(r)),
        };
        let kind = ActionKind::Move { to, ms: None, label, rect };
        if self.running.as_ref().is_some_and(|r| r.glide.is_some()) {
            let r = self.running.take().expect("checked above");
            let d = self.done(r.kind, r.sent, r.start, now, r.first_frame, true);
            let _ = r.reply.try_send(d);
            self.start(Queued { kind, sent, reply }, now);
        } else {
            self.queue.push_front(Queued { kind, sent, reply });
        }
    }

    fn set_label(&mut self, l: Option<&str>) {
        let new = l.and_then(|s| anim::clean_label(s, MAX_LABEL_CHARS));
        if new != self.label {
            self.label = new;
            self.dirty = true;
        }
    }

    fn tip(&self) -> (i32, i32) {
        (self.pos.0.round() as i32, self.pos.1.round() as i32)
    }

    fn done(&self, kind: Kind, sent: Instant, start: Instant, now: Instant, first: Option<Instant>, interrupted: bool) -> Done {
        Done {
            kind,
            total_ms: ms_since(sent, now),
            anim_ms: ms_since(start, now),
            first_frame_us: first.map(|f| f.duration_since(sent).as_micros() as u64),
            interrupted,
            at: self.tip(),
            dpi: self.dpi,
        }
    }

    /// Drop everything queued or running and hide. Tickets report `interrupted`.
    fn cancel_all(&mut self) {
        let now = Instant::now();
        if let Some(r) = self.running.take() {
            let d = self.done(r.kind, r.sent, r.start, now, r.first_frame, true);
            let _ = r.reply.try_send(d);
        }
        while let Some(q) = self.queue.pop_front() {
            let d = self.done(q.kind.kind(), q.sent, now, now, None, true);
            let _ = q.reply.try_send(d);
        }
        for f in self.finished.drain(..) {
            let _ = f.reply.try_send(f.done);
        }
        self.pointer.hide();
        self.drawn_tip = None;
        self.end_outline();
    }

    fn start(&mut self, q: Queued, now: Instant) {
        let kind = q.kind.kind();
        if kind.animated() || kind == Kind::Show {
            self.last_active = now;
            self.park_requested = false;
            self.fade_to(1.0, anim::FADE_IN_MS, now);
        }
        let (ms, glide) = match q.kind {
            ActionKind::Move { to, ms, label, rect } => {
                if let Some(l) = label {
                    self.set_label(Some(&l));
                }
                let glide = Glide::new(self.pos, (to.0 as f64, to.1 as f64), self.scale());
                let ms = anim::glide_ms(glide.distance(), self.scale(), ms, self.speed);
                if let Some(r) = rect.filter(|r| r.width() > 0 && r.height() > 0) {
                    self.end_outline();
                    self.outline = Some(Outline {
                        rect: r,
                        start: now,
                        hold_until: now + Duration::from_secs_f64((ms + anim::OUTLINE_HOLD_MS) / 1000.0),
                        drawn: false,
                        strips: Vec::new(),
                        alpha: 0,
                    });
                }
                (ms, Some(glide))
            }
            ActionKind::Pulse => (anim::PULSE_MS, None),
            ActionKind::Label(l) => {
                self.set_label(l.as_deref());
                (0.0, None)
            }
            ActionKind::Park => {
                self.park_requested = true;
                (0.0, None)
            }
            ActionKind::Speed(s) => {
                self.speed = s;
                (0.0, None)
            }
            ActionKind::Show | ActionKind::Barrier => (0.0, None),
        };
        self.running = Some(Running {
            kind,
            sent: q.sent,
            reply: q.reply,
            start: now,
            ms,
            glide,
            first_frame: None,
        });
    }

    /// Advance every animation to `now` and draw one frame.
    fn step(&mut self, now: Instant) {
        let mut pulse = None;
        loop {
            if self.running.is_none() {
                match self.queue.pop_front() {
                    Some(q) => self.start(q, now),
                    None => break,
                }
            }
            let Some(r) = &self.running else { break };
            let t = r.progress(now);
            if let Some(g) = &r.glide {
                self.pos = g.at(anim::ease_out(t));
            }
            if r.kind == Kind::Pulse {
                pulse = Some(t as f32);
            }
            if t < 1.0 {
                break;
            }
            let r = self.running.take().expect("checked above");
            self.dpi = sys::dpi_at(self.tip().0, self.tip().1);
            let done = self.done(r.kind, r.sent, r.start, now, r.first_frame, false);
            self.finished.push(Finished {
                reply: r.reply,
                done,
                sent: r.sent,
            });
            if r.kind.animated() {
                self.last_active = now;
            }
            if r.kind == Kind::Pulse {
                pulse = None;
            }
        }

        if let Some(f) = &self.fade {
            let t = if f.ms <= 0.0 {
                1.0
            } else {
                (ms_since(f.start, now) / f.ms).min(1.0)
            };
            self.alpha = f.from + (f.to - f.from) * anim::ease_in_out(t);
            if t >= 1.0 {
                self.fade = None;
            }
        }

        let idle = self.running.is_none() && self.queue.is_empty();
        if idle && self.park_requested {
            self.park_requested = false;
            self.fade_to(0.0, anim::FADE_OUT_MS, now);
        } else if let Some(after) = self.park_after
            && idle
            && self.fade.is_none()
            && self.alpha > 0.0
            && now.duration_since(self.last_active) >= after
        {
            self.fade_to(0.0, anim::FADE_OUT_MS, now);
        }

        self.step_outline(now);
        self.draw_pointer(pulse);
        // Presses on the close buttons, from real input only (see `sys::button_proc`).
        let presses = sys::take_button_events();
        if !presses.is_empty() {
            self.annots.buttons(&presses, now);
        }
        let before = self.annots.frames;
        self.annots.step(now);
        self.send_dismissed();
        if self.annots.frames != before {
            self.shared.annot_frames.fetch_add(1, Ordering::Relaxed);
        }
        self.last_frame = now;

        let drawn_at = Instant::now();
        if let Some(r) = &mut self.running
            && r.first_frame.is_none()
        {
            r.first_frame = Some(drawn_at);
        }
        for mut f in self.finished.drain(..) {
            if f.done.kind.animated() {
                // Finished means its last frame is on screen.
                f.done.total_ms = f.done.total_ms.max(ms_since(f.sent, drawn_at));
                if f.done.first_frame_us.is_none() {
                    f.done.first_frame_us = Some(drawn_at.duration_since(f.sent).as_micros() as u64);
                }
            }
            let _ = f.reply.try_send(f.done);
        }
    }

    /// Hand what the user dismissed to the host's callback thread.
    fn send_dismissed(&mut self) {
        let out = self.annots.take_dismissed();
        if out.is_empty() {
            return;
        }
        if let Ok(g) = self.shared.dismissed.lock()
            && let Some(tx) = g.as_ref()
        {
            for d in out {
                let _ = tx.send(d);
            }
        }
    }

    fn draw_pointer(&mut self, pulse: Option<f32>) {
        let alpha = (self.alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
        if alpha == 0 {
            if self.drawn_alpha != 0 || self.drawn_tip.is_some() {
                self.pointer.hide();
                self.drawn_tip = None;
                self.drawn_alpha = 0;
            }
            return;
        }
        let tip = self.tip();
        let dpi = sys::dpi_at(tip.0, tip.1);
        if dpi != self.dpi {
            self.dpi = dpi;
            self.dirty = true;
        }
        let scale = self.scale() as f32;
        let reuse = self.layout.filter(|_| !self.dirty && pulse.is_none() && !self.pulse_drawn);
        if let Some(l) = reuse {
            if self.drawn_tip != Some(tip) || self.drawn_alpha != alpha {
                self.pointer.reposition(tip.0 - l.anchor.0, tip.1 - l.anchor.1, alpha);
                self.shared.frames.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            let stale = !matches!(&self.mask, Some((t, d, _)) if Some(t) == self.label.as_ref() && *d == self.dpi);
            if stale {
                self.mask = self.label.as_ref().map(|t| {
                    let px = (LABEL_PX * scale).round() as i32;
                    (t.clone(), self.dpi, sys::text_mask(t, px))
                });
            }
            let mask = self.mask.as_ref().and_then(|(_, _, m)| m.as_ref());
            let layout = raster::pointer_layout(scale, mask.map(|m| (m.w, m.h)));
            let px = raster::render_pointer(&layout, &PointerStyle { accent: self.accent }, scale, mask, pulse);
            let (x, y) = (tip.0 - layout.anchor.0, tip.1 - layout.anchor.1);
            self.pointer.present(&px, layout.w, layout.h, x, y, alpha);
            self.shared.frames.fetch_add(1, Ordering::Relaxed);
            self.layout = Some(layout);
            self.dirty = false;
        }
        self.pulse_drawn = pulse.is_some();
        self.drawn_tip = Some(tip);
        self.drawn_alpha = alpha;
    }

    fn end_outline(&mut self) {
        if self.outline.take().is_some() {
            for s in &mut self.outlines {
                s.release();
            }
        }
    }

    fn step_outline(&mut self, now: Instant) {
        let Some(o) = &self.outline else { return };
        let a = if now < o.hold_until {
            (ms_since(o.start, now) / anim::OUTLINE_IN_MS).min(1.0)
        } else {
            1.0 - ms_since(o.hold_until, now) / anim::OUTLINE_OUT_MS
        };
        if a <= 0.0 {
            self.end_outline();
            return;
        }
        let alpha = (anim::ease_in_out(a) * 255.0).round().clamp(1.0, 255.0) as u8;
        if !o.drawn {
            self.draw_outline(alpha);
        } else if o.alpha != alpha {
            let strips = o.strips.clone();
            for (s, (x, y)) in self.outlines.iter_mut().zip(strips) {
                s.reposition(x, y, alpha);
            }
        }
        if let Some(o) = &mut self.outline {
            o.drawn = true;
            o.alpha = alpha;
        }
    }

    /// Draw the target outline as up to four edge strips, so a large rect never needs a full-size bitmap.
    fn draw_outline(&mut self, alpha: u8) {
        let Some(o) = &self.outline else { return };
        let r = o.rect;
        let (cx, cy) = r.center();
        let geom = OutlineGeom {
            w: r.width().min(16384) as f32,
            h: r.height().min(16384) as f32,
            scale: sys::dpi_at(cx, cy) as f32 / 96.0,
        };
        let (w, h) = (geom.w as i32, geom.h as i32);
        let p = geom.pad();
        let b = geom.band();
        let (ow, oh) = (w + 2 * p, h + 2 * p);
        let regions: Vec<(i32, i32, i32, i32)> = if ow <= 2 * b + 2 || oh <= 2 * b + 2 {
            vec![(-p, -p, ow, oh)]
        } else {
            vec![
                (-p, -p, ow, b),
                (-p, h + p - b, ow, b),
                (-p, -p + b, b, oh - 2 * b),
                (w + p - b, -p + b, b, oh - 2 * b),
            ]
        };
        while self.outlines.len() < regions.len() {
            match Surface::new() {
                Ok(s) => {
                    if self.exclude {
                        s.set_capture_excluded(true);
                    }
                    self.outlines.push(s);
                }
                Err(_) => return,
            }
        }
        let mut strips = Vec::with_capacity(regions.len());
        for (s, &(rx, ry, rw, rh)) in self.outlines.iter_mut().zip(&regions) {
            let px = raster::render_outline(&geom, self.accent, (rx, ry, rw as usize, rh as usize));
            let pos = (r.left + rx, r.top + ry);
            s.present(&px, rw as usize, rh as usize, pos.0, pos.1, alpha);
            strips.push(pos);
        }
        for s in self.outlines.iter_mut().skip(regions.len()) {
            s.release();
        }
        if let Some(o) = &mut self.outline {
            o.strips = strips;
        }
    }

    /// Arm the frame timer for the next thing that needs drawing, or cancel it when nothing does.
    fn schedule(&mut self, now: Instant) {
        let animating = self.running.is_some()
            || !self.queue.is_empty()
            || self.fade.is_some()
            || self
                .outline
                .as_ref()
                .is_some_and(|o| now >= o.hold_until || ms_since(o.start, now) < anim::OUTLINE_IN_MS);
        let annots = self.annots.next_due(now);
        if animating {
            let next = self.last_frame + FRAME;
            let next = annots.map_or(next, |a| a.min(next));
            self.timer.arm(next.saturating_duration_since(now));
            return;
        }
        let mut deadline: Option<Instant> = self.outline.as_ref().map(|o| o.hold_until);
        if let Some(a) = annots {
            deadline = Some(deadline.map_or(a, |d| d.min(a)));
        }
        if let Some(after) = self.park_after
            && self.alpha > 0.0
        {
            let at = self.last_active + after;
            deadline = Some(deadline.map_or(at, |d| d.min(at)));
        }
        match deadline {
            Some(d) => self.timer.arm(d.saturating_duration_since(now)),
            None => self.timer.cancel(),
        }
    }
}

fn ms_since(a: Instant, b: Instant) -> f64 {
    b.saturating_duration_since(a).as_secs_f64() * 1000.0
}
