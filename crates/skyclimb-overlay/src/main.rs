//! skyclimb-overlay: run the agent pointer standalone.
#![deny(unsafe_code)]

use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;
use skyclimb_overlay::{Done, MoveOptions, Overlay, OverlayOptions, Rect, Speed, Ticket, diag};

const USAGE: &str = "\
skyclimb-overlay: a second pointer that shows what the agent is doing

usage:
  skyclimb-overlay serve [options]      read JSON commands on stdin, one per line
  skyclimb-overlay demo [options]       glide through a short scripted path on the primary monitor
  skyclimb-overlay bench [options]      measure memory, CPU and latency
  skyclimb-overlay monitors             list displays with their bounds and DPI

options:
  --speed deliberate|balanced|fast|instant
  --visible-in-capture                  let screenshots and recordings see the overlay
  --accent RRGGBB                       pointer colour
  --park-after MS | --no-park           fade out after MS idle (default 3000)

serve commands (newline-delimited JSON):
  {\"cmd\":\"move\",\"x\":800,\"y\":400,\"label\":\"Save\",\"ms\":250}
  {\"cmd\":\"rect\",\"x\":760,\"y\":385,\"w\":80,\"h\":30,\"label\":\"Save\"}
  {\"cmd\":\"pulse\"}  {\"cmd\":\"label\",\"text\":\"...\"}  {\"cmd\":\"show\"}  {\"cmd\":\"hide\"}
  {\"cmd\":\"park\"}  {\"cmd\":\"speed\",\"speed\":\"fast\"}  {\"cmd\":\"quit\"}
each completed command prints one JSON line; the process exits when stdin closes.
";

struct Args(Vec<String>);

impl Args {
    fn flag(&self, name: &str) -> bool {
        self.0.iter().any(|a| a == name)
    }
    fn value(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .position(|a| a == name)
            .and_then(|i| self.0.get(i + 1))
            .map(|s| s.as_str())
    }
    fn options(&self) -> Result<OverlayOptions, String> {
        let mut o = OverlayOptions::default();
        if let Some(s) = self.value("--speed") {
            o.speed = s.parse()?;
        }
        if self.flag("--visible-in-capture") {
            o.exclude_from_capture = false;
        }
        if let Some(a) = self.value("--accent") {
            o.accent = u32::from_str_radix(a.trim_start_matches('#'), 16).map_err(|_| format!("bad --accent: {a}"))?;
        }
        if let Some(ms) = self.value("--park-after") {
            o.park_after_ms = Some(ms.parse().map_err(|_| format!("bad --park-after: {ms}"))?);
        }
        if self.flag("--no-park") {
            o.park_after_ms = None;
        }
        Ok(o)
    }
}

fn main() -> ExitCode {
    // Physical pixels everywhere, so monitor bounds and command coordinates agree with the overlay.
    diag::set_process_per_monitor_v2();
    let args = Args(std::env::args().skip(1).collect());
    let result = match args.0.first().map(String::as_str) {
        Some("serve") => args.options().and_then(serve),
        Some("demo") => args.options().and_then(demo),
        Some("bench") => args.options().and_then(bench),
        Some("monitors") => {
            monitors();
            Ok(())
        }
        _ => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn monitors() {
    for m in diag::monitors() {
        let r = m.rect;
        println!(
            "{}x{} at ({}, {})  dpi {} ({}%){}",
            r.width(),
            r.height(),
            r.left,
            r.top,
            m.dpi,
            m.dpi * 100 / 96,
            if m.primary { "  primary" } else { "" }
        );
    }
}

// ---------------------------------------------------------------- serve

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
enum Req {
    Move {
        x: i32,
        y: i32,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        ms: Option<u32>,
    },
    Rect {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        ms: Option<u32>,
    },
    Pulse,
    Label {
        #[serde(default)]
        text: Option<String>,
    },
    Show,
    Hide,
    Park,
    Speed {
        speed: String,
    },
    Quit,
}

enum Reply {
    Ticket(&'static str, Ticket),
    Error(String),
    Quit,
}

fn done_json(cmd: &str, d: &Done) -> serde_json::Value {
    let r1 = |v: f64| (v * 10.0).round() / 10.0;
    json!({
        "cmd": cmd,
        "ok": true,
        "ms": r1(d.total_ms),
        "anim_ms": r1(d.anim_ms),
        "first_frame_ms": d.first_frame_us.map(|us| r1(us as f64 / 1000.0)),
        "interrupted": d.interrupted,
        "x": d.at.0,
        "y": d.at.1,
        "dpi": d.dpi,
    })
}

fn serve(opts: OverlayOptions) -> Result<(), String> {
    let ov = Overlay::start(opts).map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel::<Reply>();
    // Replies are written in command order by a second thread, so reading stdin never waits on an animation
    // and a command's latency is measured from when it was read.
    let writer = std::thread::spawn(move || {
        let stdout = std::io::stdout();
        for reply in rx {
            let line = match reply {
                Reply::Ticket(cmd, t) => match t.wait() {
                    Ok(d) => done_json(cmd, &d),
                    Err(e) => json!({"cmd": cmd, "ok": false, "error": e.to_string()}),
                },
                Reply::Error(e) => json!({"ok": false, "error": e}),
                Reply::Quit => json!({"cmd": "quit", "ok": true}),
            };
            let mut out = stdout.lock();
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }
    });

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let req: Req = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                let _ = tx.send(Reply::Error(format!("bad command: {e}")));
                continue;
            }
        };
        let sent = match req {
            Req::Move { x, y, label, ms } => ov
                .move_to(
                    x,
                    y,
                    MoveOptions {
                        duration_ms: ms,
                        label,
                        wait: false,
                    },
                )
                .map(|t| Reply::Ticket("move", t)),
            Req::Rect { x, y, w, h, label, ms } => ov
                .target_rect(
                    Rect::from_xywh(x, y, w, h),
                    MoveOptions {
                        duration_ms: ms,
                        label,
                        wait: false,
                    },
                )
                .map(|t| Reply::Ticket("rect", t)),
            Req::Pulse => ov.click_pulse().map(|t| Reply::Ticket("pulse", t)),
            Req::Label { text } => ov.set_label(text).map(|t| Reply::Ticket("label", t)),
            Req::Show => ov.show().map(|t| Reply::Ticket("show", t)),
            Req::Hide => ov.hide().and_then(|_| ov.sync()).map(|t| Reply::Ticket("hide", t)),
            Req::Park => ov.park().map(|t| Reply::Ticket("park", t)),
            Req::Speed { speed } => match speed.parse::<Speed>() {
                Ok(s) => ov.set_speed(s).map(|t| Reply::Ticket("speed", t)),
                Err(e) => {
                    let _ = tx.send(Reply::Error(e));
                    continue;
                }
            },
            Req::Quit => {
                let _ = tx.send(Reply::Quit);
                break;
            }
        };
        let reply = sent.unwrap_or_else(|e| Reply::Error(e.to_string()));
        if tx.send(reply).is_err() {
            break;
        }
    }
    // Let queued animations finish and their replies print, then close.
    drop(tx);
    let _ = writer.join();
    ov.shutdown();
    Ok(())
}

// ---------------------------------------------------------------- demo

/// Watches focus and the real pointer from a side thread while the overlay runs. The owner may be using
/// the machine, so a change alone proves nothing; what matters is whether the foreground window ever
/// belonged to this process, and whether the real pointer ever sat where the overlay pointer arrived.
struct Witness {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<Seen>,
    before: (isize, Option<(i32, i32)>),
}

/// Where the overlay pointer arrived and where the real pointer was at that moment.
type Arrival = ((i32, i32), Option<(i32, i32)>);

#[derive(Default)]
struct Seen {
    samples: u32,
    ours: u32,
    focus_changes: u32,
    /// (ms since start, new foreground window, its process id) for each focus change.
    focus_log: Vec<(u128, isize, u32)>,
    pointer_changes: u32,
}

impl Witness {
    /// Sample every very. Sampling costs CPU in this process, so the bench samples slowly.
    fn start(every: Duration) -> Witness {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let before = (diag::foreground_window(), diag::cursor_pos());
        let thread = std::thread::spawn(move || {
            let me = std::process::id();
            let mut seen = Seen::default();
            let t0 = Instant::now();
            let (mut fg, mut cur) = before;
            while !flag.load(Ordering::Relaxed) {
                let (f, c) = (diag::foreground_window(), diag::cursor_pos());
                seen.samples += 1;
                if diag::window_pid(f) == me {
                    seen.ours += 1;
                }
                if f != fg {
                    seen.focus_changes += 1;
                    seen.focus_log.push((t0.elapsed().as_millis(), f, diag::window_pid(f)));
                }
                seen.pointer_changes += (c != cur) as u32;
                (fg, cur) = (f, c);
                std::thread::sleep(every);
            }
            seen
        });
        Witness { stop, thread, before }
    }

    fn finish(self, arrivals: &[Arrival]) {
        self.stop.store(true, Ordering::Relaxed);
        let seen = self.thread.join().unwrap_or_default();
        let after = (diag::foreground_window(), diag::cursor_pos());
        let same = |b: bool| if b { "unchanged" } else { "changed" };
        println!(
            "foreground window: before {:#x}, after {:#x} ({}); {} samples, {} focus changes, {} owned by this process",
            self.before.0,
            after.0,
            same(self.before.0 == after.0),
            seen.samples,
            seen.focus_changes,
            seen.ours
        );
        println!(
            "real pointer: before {:?}, after {:?} ({}); moved between {} of {} samples",
            self.before.1,
            after.1,
            same(self.before.1 == after.1),
            seen.pointer_changes,
            seen.samples
        );
        println!(
            "before window owned by pid {}, this process is pid {}",
            diag::window_pid(self.before.0),
            std::process::id()
        );
        for (ms, h, pid) in &seen.focus_log {
            println!("  focus moved at +{ms} ms to {h:#x} (pid {pid})");
        }
        let hits = arrivals.iter().filter(|(ghost, real)| Some(*ghost) == *real).count();
        println!(
            "real pointer was at the overlay pointer's arrival point {hits} of {} times",
            arrivals.len()
        );
    }
}

fn primary() -> Result<diag::MonitorInfo, String> {
    diag::monitors()
        .into_iter()
        .find(|m| m.primary)
        .ok_or_else(|| "no primary monitor".into())
}

fn err(e: skyclimb_overlay::Error) -> String {
    e.to_string()
}

fn demo(opts: OverlayOptions) -> Result<(), String> {
    let m = primary()?;
    let w = m.work;
    let s = m.dpi as f64 / 96.0;
    let at = |fx: f64, fy: f64| (w.left + (w.width() as f64 * fx) as i32, w.top + (w.height() as f64 * fy) as i32);
    let rect = |fx: f64, fy: f64, lw: f64, lh: f64| {
        let (x, y) = at(fx, fy);
        let (rw, rh) = ((lw * s) as i32, (lh * s) as i32);
        Rect::from_xywh(x - rw / 2, y - rh / 2, rw, rh)
    };
    // (target, label, outline the target, click)
    let script: [(Rect, &str, bool, bool); 6] = [
        (rect(0.1, 0.06, 90.0, 30.0), "File menu", true, true),
        (rect(0.5, 0.15, 360.0, 34.0), "Search box", true, true),
        (rect(0.82, 0.32, 1.0, 1.0), "Display settings", false, true),
        (rect(0.28, 0.6, 240.0, 30.0), "Name field", true, true),
        (
            rect(0.74, 0.82, 96.0, 32.0),
            "A label long enough to be cut at forty characters",
            true,
            true,
        ),
        (rect(0.5, 0.5, 1.0, 1.0), "Done", false, false),
    ];

    let witness = Witness::start(Duration::from_millis(4));
    let started = Instant::now();
    let ov = Overlay::start(OverlayOptions {
        start_at: Some(at(0.5, 0.5)),
        ..opts
    })
    .map_err(err)?;
    let mut arrivals = Vec::new();
    for (r, label, outline, click) in script {
        let o = MoveOptions::label(label).wait();
        let t = if outline {
            ov.target_rect(r, o)
        } else {
            ov.move_to(r.center().0, r.center().1, o)
        };
        let d = t.and_then(Ticket::wait).map_err(err)?;
        arrivals.push((d.at, diag::cursor_pos()));
        if click {
            ov.click_pulse().and_then(Ticket::wait).map_err(err)?;
        }
        std::thread::sleep(Duration::from_millis(420));
    }
    ov.park().map_err(err)?;
    std::thread::sleep(Duration::from_millis(400));
    let excluded = ov.capture_excluded();
    ov.shutdown();

    println!(
        "demo ran {:.1} s on the primary monitor (dpi {})",
        started.elapsed().as_secs_f64(),
        m.dpi
    );
    println!("excluded from capture: {excluded}");
    witness.finish(&arrivals);
    Ok(())
}

// ---------------------------------------------------------------- bench

fn mb(b: usize) -> String {
    format!("{:.2} MB", b as f64 / (1024.0 * 1024.0))
}

fn mem_line(what: &str) {
    if let Some((ws, private)) = diag::process_memory() {
        println!("memory {what}: working set {}, private {}", mb(ws), mb(private));
    }
}

/// CPU used by the whole process over `f`, as a percentage of one core.
fn cpu_over(f: impl FnOnce()) -> f64 {
    let (c0, t0) = (diag::process_cpu(), Instant::now());
    f();
    let (c1, t1) = (diag::process_cpu(), Instant::now());
    (c1 - c0).as_secs_f64() / (t1 - t0).as_secs_f64() * 100.0
}

fn bench(opts: OverlayOptions) -> Result<(), String> {
    let witness = Witness::start(Duration::from_millis(250));
    let e = |e: skyclimb_overlay::Error| e.to_string();
    let m = primary()?;
    let w = m.work;
    let pts: Vec<(i32, i32)> = [(0.2, 0.25), (0.75, 0.3), (0.7, 0.75), (0.25, 0.7)]
        .iter()
        .map(|&(fx, fy)| (w.left + (w.width() as f64 * fx) as i32, w.top + (w.height() as f64 * fy) as i32))
        .collect();

    mem_line("before start");
    let ov = Overlay::start(OverlayOptions {
        park_after_ms: None,
        start_at: Some(pts[0]),
        ..opts
    })
    .map_err(e)?;
    println!("excluded from capture: {}", ov.capture_excluded());
    mem_line("started, nothing drawn");

    ov.move_to(pts[1].0, pts[1].1, MoveOptions::label("Warm up").wait()).map_err(e)?;
    std::thread::sleep(Duration::from_millis(300));
    let s0 = ov.stats();
    let idle = cpu_over(|| std::thread::sleep(Duration::from_secs(2)));
    let s1 = ov.stats();
    println!(
        "cpu idle, pointer visible (2 s): {idle:.3}% of one core; overlay thread woke {} times, drew {} frames",
        s1.wakes - s0.wakes,
        s1.frames - s0.frames
    );

    // Frame pacing over one long glide.
    let s0 = ov.stats();
    let d = ov
        .move_to(pts[3].0, pts[3].1, MoveOptions::default().duration(1000).wait())
        .and_then(Ticket::wait)
        .map_err(e)?;
    let s1 = ov.stats();
    println!(
        "frame pacing, one 1000 ms glide: {} frames in {:.0} ms = {:.1} fps, {} wakes",
        s1.frames - s0.frames,
        d.anim_ms,
        (s1.frames - s0.frames) as f64 * 1000.0 / d.anim_ms,
        s1.wakes - s0.wakes
    );
    mem_line("idle, pointer visible");

    let mut peak = (0usize, 0usize);
    let mut frames_ok = true;
    let busy = cpu_over(|| {
        let t0 = Instant::now();
        let mut i = 0;
        while t0.elapsed() < Duration::from_secs(3) {
            let p = pts[i % pts.len()];
            let label = format!("Target {i}");
            let r = Rect::from_xywh(p.0 - 60, p.1 - 16, 120, 32);
            frames_ok &= ov.target_rect(r, MoveOptions::label(label).wait()).is_ok();
            frames_ok &= ov.click_pulse().and_then(Ticket::wait).is_ok();
            if let Some((ws, pr)) = diag::process_memory() {
                peak = (peak.0.max(ws), peak.1.max(pr));
            }
            i += 1;
        }
    });
    println!("cpu animating, glides + outlines + pulses back to back (3 s): {busy:.2}% of one core");
    println!("memory animating, peak sampled: working set {}, private {}", mb(peak.0), mb(peak.1));

    let mut lat: Vec<f64> = Vec::new();
    for i in 0..30 {
        let p = pts[i % pts.len()];
        let d = ov
            .move_to(p.0, p.1, MoveOptions::default().duration(60).wait())
            .and_then(Ticket::wait)
            .map_err(e)?;
        if let Some(us) = d.first_frame_us {
            lat.push(us as f64 / 1000.0);
        }
    }
    lat.sort_by(f64::total_cmp);
    let pct = |q: f64| lat[((lat.len() - 1) as f64 * q).round() as usize];
    println!(
        "move command to first frame on screen (n={}): p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms",
        lat.len(),
        pct(0.5),
        pct(0.95),
        pct(1.0)
    );

    // A rect as large as the whole primary monitor: the outline is drawn as edge strips, so this should
    // cost well under a megabyte rather than a full-screen bitmap.
    let full = m.rect;
    let (_, p0) = diag::process_memory().unwrap_or_default();
    ov.target_rect(full, MoveOptions::label("Whole screen").wait())
        .and_then(Ticket::wait)
        .map_err(e)?;
    let (_, p1) = diag::process_memory().unwrap_or_default();
    println!(
        "outline around the whole {}x{} primary monitor: private bytes {} -> {}",
        full.width(),
        full.height(),
        mb(p0),
        mb(p1)
    );
    std::thread::sleep(Duration::from_millis(900));

    for mon in diag::monitors() {
        let (cx, cy) = mon.rect.center();
        let d = ov
            .move_to(cx, cy, MoveOptions::label(format!("dpi {}", mon.dpi)).wait())
            .and_then(Ticket::wait)
            .map_err(e)?;
        println!(
            "monitor {}x{} at ({}, {}) dpi {}: pointer arrived at {:?}, overlay used dpi {} -> {}",
            mon.rect.width(),
            mon.rect.height(),
            mon.rect.left,
            mon.rect.top,
            mon.dpi,
            d.at,
            d.dpi,
            if d.at == (cx, cy) && d.dpi == mon.dpi { "ok" } else { "MISMATCH" }
        );
    }

    ov.park().map_err(e)?;
    std::thread::sleep(Duration::from_millis(600));
    let s0 = ov.stats();
    let parked = cpu_over(|| std::thread::sleep(Duration::from_secs(2)));
    let s1 = ov.stats();
    println!(
        "cpu idle, parked (2 s): {parked:.3}% of one core; overlay thread woke {} times",
        s1.wakes - s0.wakes
    );
    mem_line("idle, parked");
    ov.shutdown();
    if !frames_ok {
        println!("warning: some animations reported errors");
    }
    witness.finish(&[]);
    Ok(())
}
