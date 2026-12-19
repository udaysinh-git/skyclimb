//! The live store: one capture thread per output feeding a shared `Perceiver`. Queries and the
//! UIA feed lock the same `Perceiver` briefly; analysis holds the lock only while it runs.
//!
//! Threads: one per output. OCR runs on the capture thread that saw the change (Windows OCR is
//! called synchronously there, never on a UI thread). The detector, when loaded, runs there too,
//! only on a first look or a large change.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::capture::{self, Dup, Gdi, Next, OutputInfo};
use crate::geom::Rect;
use crate::perceive::Perceiver;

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

fn excludes(p: &Arc<Mutex<Perceiver>>, origin: (i32, i32)) -> Vec<Rect> {
    p.lock()
        .map(|p| p.store.masks().iter().map(|m| m.translate(-origin.0, -origin.1)).collect())
        .unwrap_or_default()
}

fn run(d: u32, o: OutputInfo, p: Arc<Mutex<Perceiver>>, stop: Arc<AtomicBool>, c: Arc<Counters>, opts: Options) {
    crate::ocr::init_thread();
    let origin = (o.rect.x, o.rect.y);
    let limit_f = opts.limit.map(|l| l.translate(-origin.0, -origin.1));
    let mut looked = false;
    let mut backoff = Duration::from_millis(100);
    while !stop.load(Ordering::Acquire) {
        let dup = if opts.force_gdi { Err("forced".to_string()) } else { Dup::open(&o) };
        match dup {
            Ok(mut dup) => {
                backoff = Duration::from_millis(100);
                dup.limit = limit_f;
                looked = false;
                while !stop.load(Ordering::Acquire) {
                    dup.exclude = excludes(&p, origin);
                    match dup.next(100) {
                        Next::Idle => {
                            c.idle_waits.fetch_add(1, Ordering::Relaxed);
                        }
                        Next::Pointer(_) => {
                            c.pointer_only.fetch_add(1, Ordering::Relaxed);
                        }
                        Next::Lost(_) => {
                            c.lost.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                        Next::Frame { update, .. } => {
                            c.frames.fetch_add(1, Ordering::Relaxed);
                            c.copy_us.fetch_add(dup.copy_us, Ordering::Relaxed);
                            let t2 = Instant::now();
                            if let Ok(mut pp) = p.lock() {
                                if looked {
                                    pp.update(d, origin, &dup.mirror, &update);
                                } else {
                                    pp.look(d, origin, &dup.mirror);
                                    looked = true;
                                }
                            }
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
                            if let Ok(mut pp) = p.lock() {
                                if looked {
                                    pp.update(d, gorigin, &g.mirror, &update);
                                } else {
                                    pp.look(d, gorigin, &g.mirror);
                                    looked = true;
                                }
                            }
                            c.analyse_us.fetch_add(t2.elapsed().as_micros() as u64, Ordering::Relaxed);
                        }
                        Next::Lost(_) => {
                            c.lost.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                        _ => {
                            c.idle_waits.fetch_add(1, Ordering::Relaxed);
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
