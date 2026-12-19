//! The live store: one capture thread per output feeding a shared `Perceiver`. Queries and the
//! UIA feed lock the same `Perceiver` briefly.
//!
//! Threads per output: the capture thread, and an analysis thread for the slow pass. On each
//! frame the capture thread evaluates the watched regions (no lock but the live layer's own),
//! then tracks sprites (the `Perceiver` lock, briefly), then hands the slow pass (OCR, classical
//! detection, the detector) to the analysis thread with the frame's changes and goes back to
//! waiting for the next frame. The analysis thread keeps its own copy of the display, synced from
//! the capture mirror by copying only what changed; while it is busy, changes pile up and go in
//! one batch. It holds the `Perceiver` lock only to plan and to apply, never while OCR runs, so a
//! slow OCR pass never delays a watched region or a sprite.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::capture::{self, Dup, Gdi, Next, OutputInfo};
use crate::frame::{Frame, Update};
use crate::geom::{Rect, merge};
use crate::live::Live;
use crate::perceive::{FastOut, Perceiver};

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Copy and analyse only this screen rect (the self-test's own window).
    pub limit: Option<Rect>,
    /// Use the GDI fallback even when duplication works.
    pub force_gdi: bool,
    /// GDI poll interval.
    pub gdi_poll: Duration,
}

#[derive(Debug, Default)]
pub struct Counters {
    pub frames: AtomicU64,
    pub idle_waits: AtomicU64,
    pub pointer_only: AtomicU64,
    pub lost: AtomicU64,
    pub copy_us: AtomicU64,
    /// Capture-thread time per frame after the copy: watched regions, sprites and the hand-off.
    pub analyse_us: AtomicU64,
    pub gdi: AtomicBool,
}

pub struct Service {
    pub perceiver: Arc<Mutex<Perceiver>>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    pub counters: Arc<Counters>,
    pub outputs: Vec<OutputInfo>,
}

impl Service {
    pub fn start(perceiver: Arc<Mutex<Perceiver>>, opts: Options) -> Service {
        let stop = Arc::new(AtomicBool::new(false));
        let counters = Arc::new(Counters::default());
        let mut outs = capture::outputs();
        if let Some(l) = opts.limit {
            outs.retain(|o| o.rect.overlaps(&l));
        }
        let mut threads = Vec::new();
        for (i, o) in outs.iter().enumerate() {
            let (p, s, c, o, opts) = (perceiver.clone(), stop.clone(), counters.clone(), o.clone(), opts.clone());
            let h = std::thread::Builder::new()
                .name(format!("perceive-{i}"))
                .spawn(move || run(i as u32, o, p, s, c, opts))
                .expect("spawn capture thread");
            threads.push(h);
        }
        Service {
            perceiver,
            stop,
            threads,
            counters,
            outputs: outs,
        }
    }

    pub fn stop(self) {
        self.stop.store(true, Ordering::Release);
        for t in self.threads {
            let _ = t.join();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

// ------------------------------------------------------------------------------------------------
// One display's pipeline

struct Job {
    frame: Frame,
    update: Update,
    fo: FastOut,
}

struct PipeSt {
    /// The analysis copy of the display, when the analysis thread is not using it.
    mirror: Option<Frame>,
    job: Option<Job>,
    busy: bool,
    quit: bool,
    done: u64,
}

struct PipeShared {
    m: Mutex<PipeSt>,
    cv: Condvar,
}

/// Frames of one display through the store: watched regions and sprites on the calling thread,
/// the slow pass on a thread of its own (see the module notes). Dropping it stops that thread.
pub struct Pipeline {
    d: u32,
    origin: (i32, i32),
    p: Arc<Mutex<Perceiver>>,
    live: Arc<Live>,
    sh: Arc<PipeShared>,
    th: Option<JoinHandle<()>>,
    looked: bool,
    pending: Update,
    pending_n: u32,
    pending_look: bool,
    pending_text: Vec<Rect>,
    /// Capture-thread time of the last frame, microseconds.
    pub last_fast_us: u64,
}

impl Pipeline {
    /// Display `d` whose top left is at screen `origin`.
    pub fn new(d: u32, origin: (i32, i32), p: Arc<Mutex<Perceiver>>) -> Pipeline {
        let live = lock(&p).live();
        let sh = Arc::new(PipeShared {
            m: Mutex::new(PipeSt {
                mirror: Some(Frame::new(0, 0, 0)),
                job: None,
                busy: false,
                quit: false,
                done: 0,
            }),
            cv: Condvar::new(),
        });
        let (sh2, p2) = (sh.clone(), p.clone());
        let th = std::thread::Builder::new()
            .name(format!("perceive-slow-{d}"))
            .spawn(move || slow_loop(d, origin, &p2, &sh2))
            .ok();
        Pipeline {
            d,
            origin,
            p,
            live,
            sh,
            th,
            looked: false,
            pending: Update::default(),
            pending_n: 0,
            pending_look: false,
            pending_text: Vec::new(),
            last_fast_us: 0,
        }
    }

    fn display(&self, mirror: &Frame) -> Rect {
        Rect::new(self.origin.0, self.origin.1, mirror.w, mirror.h)
    }

    /// One frame: `mirror` is the display now, `u` what changed, `capture_us` when it showed
    /// (store clock). Returns after the regions and sprites are done; the slow pass goes on in the
    /// background.
    pub fn frame(&mut self, mirror: &Frame, u: &Update, capture_us: u64) {
        let t0 = Instant::now();
        let first = !self.looked;
        if !first && u.is_empty() {
            return;
        }
        let touched = if first { vec![mirror.bounds()] } else { u.touched() };
        self.live.on_frame(self.origin, mirror, &touched, capture_us);
        let fo = {
            let mut pp = lock(&self.p);
            pp.fast(self.d, self.origin, mirror, if first { None } else { Some(u) }, capture_us)
        };
        if !fo.skip {
            if fo.look {
                self.looked = true;
                self.pending = Update::default();
                self.pending_n = 0;
                self.pending_look = true;
                self.pending_text.clear();
            } else {
                self.merge(u);
                self.pending_text.extend(fo.text_regions);
            }
            self.flush(mirror);
        }
        self.last_fast_us = t0.elapsed().as_micros() as u64;
    }

    /// Nothing new arrived: evaluate regions that wait for a first look or moved with their
    /// window, and hand over changes that piled up while the slow pass was busy.
    pub fn idle(&mut self, mirror: &Frame) {
        // Before the first frame the mirror holds no picture yet: features from it would be
        // empty and stamped with the wrong time.
        if self.looked && mirror.w > 0 && self.live.needs_eval(self.display(mirror)) {
            self.live.on_frame(self.origin, mirror, &[], self.live.now_us());
        }
        self.flush(mirror);
    }

    /// True when `idle` has work: the capture loop should wait for frames with a short timeout.
    pub fn wants_idle(&self, mirror: &Frame) -> bool {
        self.pending_look || self.pending_n > 0 || (self.looked && mirror.w > 0 && self.live.needs_eval(self.display(mirror)))
    }

    fn merge(&mut self, u: &Update) {
        if self.pending_n == 0 && !self.pending_look {
            self.pending = u.clone();
        } else {
            // Several updates in one batch: moves become plain changes of both their areas.
            let mut dirty = std::mem::take(&mut self.pending.dirty);
            for m in self.pending.moves.drain(..).chain(u.moves.iter().copied()) {
                dirty.push(m.src);
                dirty.push(m.dst());
            }
            dirty.extend(u.dirty.iter().copied());
            if dirty.len() > 64 {
                dirty = merge(dirty, 0);
            }
            self.pending.dirty = dirty;
        }
        self.pending_n += 1;
    }

    fn flush(&mut self, mirror: &Frame) {
        if !self.pending_look && self.pending_n == 0 {
            return;
        }
        let mut st = lock(&self.sh.m);
        if st.busy || st.job.is_some() {
            return;
        }
        let Some(mut frame) = st.mirror.take() else { return };
        if self.pending_look || frame.w != mirror.w || frame.h != mirror.h {
            frame = mirror.clone();
        } else {
            for r in self.pending.touched() {
                frame.blit_from(mirror, r);
            }
        }
        let fo = FastOut {
            look: self.pending_look,
            skip: false,
            text_regions: std::mem::take(&mut self.pending_text),
        };
        st.job = Some(Job {
            frame,
            update: std::mem::take(&mut self.pending),
            fo,
        });
        st.busy = true;
        self.pending_look = false;
        self.pending_n = 0;
        drop(st);
        self.sh.cv.notify_all();
    }

    /// Slow passes finished so far.
    pub fn slow_done(&self) -> u64 {
        lock(&self.sh.m).done
    }

    /// Hands over what is pending and waits until the slow pass has caught up (tests, replays).
    pub fn settle(&mut self, mirror: &Frame, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        loop {
            self.flush(mirror);
            {
                let st = lock(&self.sh.m);
                if !st.busy && st.job.is_none() && !self.pending_look && self.pending_n == 0 {
                    return true;
                }
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return false;
                }
                let _ = self.sh.cv.wait_timeout(st, left.min(Duration::from_millis(20)));
            }
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        lock(&self.sh.m).quit = true;
        self.sh.cv.notify_all();
        if let Some(t) = self.th.take() {
            let _ = t.join();
        }
    }
}

fn slow_loop(d: u32, origin: (i32, i32), p: &Mutex<Perceiver>, sh: &PipeShared) {
    crate::ocr::init_thread();
    loop {
        let job = {
            let mut st = lock(&sh.m);
            loop {
                if st.quit {
                    return;
                }
                if let Some(j) = st.job.take() {
                    break j;
                }
                st = sh.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let u = (!job.fo.look).then_some(&job.update);
        let mut plan = lock(p).plan(d, origin, &job.frame, u, &job.fo);
        plan.read(&job.frame);
        lock(p).apply(&job.frame, plan);
        let mut st = lock(&sh.m);
        st.mirror = Some(job.frame);
        st.busy = false;
        st.done += 1;
        drop(st);
        sh.cv.notify_all();
    }
}

// ------------------------------------------------------------------------------------------------
// The capture loop

fn excludes(live: &Live, origin: (i32, i32)) -> Vec<Rect> {
    live.masks().iter().map(|m| m.translate(-origin.0, -origin.1)).collect()
}

fn run(d: u32, o: OutputInfo, p: Arc<Mutex<Perceiver>>, stop: Arc<AtomicBool>, c: Arc<Counters>, opts: Options) {
    crate::ocr::init_thread();
    let live = lock(&p).live();
    let origin = (o.rect.x, o.rect.y);
    let limit_f = opts.limit.map(|l| l.translate(-origin.0, -origin.1));
    let mut backoff = Duration::from_millis(100);
    while !stop.load(Ordering::Acquire) {
        let dup = if opts.force_gdi { Err("forced".to_string()) } else { Dup::open(&o) };
        match dup {
            Ok(mut dup) => {
                backoff = Duration::from_millis(100);
                dup.limit = limit_f;
                let mut pipe = Pipeline::new(d, origin, p.clone());
                while !stop.load(Ordering::Acquire) {
                    dup.exclude = excludes(&live, origin);
                    let timeout = if pipe.wants_idle(&dup.mirror) { 8 } else { 100 };
                    match dup.next(timeout) {
                        Next::Idle => {
                            c.idle_waits.fetch_add(1, Ordering::Relaxed);
                            pipe.idle(&dup.mirror);
                        }
                        Next::Pointer(_) => {
                            c.pointer_only.fetch_add(1, Ordering::Relaxed);
                            pipe.idle(&dup.mirror);
                        }
                        Next::Lost(_) => {
                            c.lost.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                        Next::Frame { update, .. } => {
                            c.frames.fetch_add(1, Ordering::Relaxed);
                            c.copy_us.fetch_add(dup.copy_us, Ordering::Relaxed);
                            let t2 = Instant::now();
                            let cap = dup.shown_at().map(|t| live.us_at(t)).unwrap_or_else(|| live.now_us());
                            pipe.frame(&dup.mirror, &update, cap);
                            c.analyse_us.fetch_add(t2.elapsed().as_micros() as u64, Ordering::Relaxed);
                        }
                    }
                }
            }
            Err(_) => {
                // GDI fallback: poll.
                c.gdi.store(true, Ordering::Release);
                let rect = opts.limit.and_then(|l| l.intersect(&o.rect)).unwrap_or(o.rect);
                let Ok(mut g) = Gdi::open(rect) else {
                    std::thread::sleep(backoff);
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                    continue;
                };
                let gorigin = (rect.x, rect.y);
                let mut pipe = Pipeline::new(d, gorigin, p.clone());
                let poll = if opts.gdi_poll.is_zero() {
                    Duration::from_millis(250)
                } else {
                    opts.gdi_poll
                };
                while !stop.load(Ordering::Acquire) {
                    let t = Instant::now();
                    match g.poll() {
                        Next::Frame { update, .. } => {
                            c.frames.fetch_add(1, Ordering::Relaxed);
                            c.copy_us.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
                            let t2 = Instant::now();
                            pipe.frame(&g.mirror, &update, live.us_at(t));
                            c.analyse_us.fetch_add(t2.elapsed().as_micros() as u64, Ordering::Relaxed);
                        }
                        Next::Lost(_) => {
                            c.lost.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                        _ => {
                            c.idle_waits.fetch_add(1, Ordering::Relaxed);
                            pipe.idle(&g.mirror);
                        }
                    }
                    std::thread::sleep(poll.saturating_sub(t.elapsed()));
                }
                if !opts.force_gdi {
                    std::thread::sleep(backoff);
                }
            }
        }
        if !stop.load(Ordering::Acquire) {
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_secs(5));
        }
    }
}
