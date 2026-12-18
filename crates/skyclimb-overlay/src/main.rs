//! skyclimb-overlay: run the agent pointer standalone.
#![deny(unsafe_code)]

use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

mod hints_cli;
mod shots_guide;
mod text_cli;

use serde::Deserialize;
use serde_json::json;
use skyclimb_overlay::preview::Board;
use skyclimb_overlay::{
    Anchor, AnnotOptions, Clear, Color, Corner, Done, Geom, HighlightStyle, MoveOptions, Overlay, OverlayOptions, Rect, Shape, Side, Speed,
    Target, TextPos, Ticket, diag,
};

const USAGE: &str = "\
skyclimb-overlay: a second pointer that shows what the agent is doing

usage:
  skyclimb-overlay serve [options]      read JSON commands on stdin, one per line
  skyclimb-overlay demo [options]       glide through a short scripted path on the primary monitor
  skyclimb-overlay bench [options]      measure memory, CPU and latency
  skyclimb-overlay demo-draw [options]  about 12 s of annotations on the primary monitor
  skyclimb-overlay bench-draw [options] measure annotation memory, CPU and latency
  skyclimb-overlay shots [DIR]          render every annotation into PNGs (no screen use)
  skyclimb-overlay shots-hints [DIR]    render the hint tags and grid into PNGs (no screen use)
  skyclimb-overlay shots-text [DIR]     close-ups of label, badge, tag and pointer text (no screen use)
  skyclimb-overlay bench-hints [--screen]  time tag layout and drawing for 50, 200 and 500 tags
                                        (--screen also shows them briefly on a monitor at x >= 2560)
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
  {\"cmd\":\"retarget\",\"x\":900,\"y\":400} or {\"cmd\":\"retarget\",\"rect\":[l,t,r,b],\"label\":\"OK\"}
  {\"cmd\":\"finish_now\"}
annotations (rects are [left,top,right,bottom], points [x,y]; all take group, color, ttl_ms):
  {\"cmd\":\"highlight\",\"rect\":[..],\"style\":\"outline|pulse|marching\",\"fill\":false}
  {\"cmd\":\"circle\",\"rect\":[..]} or {\"cmd\":\"circle\",\"center\":[x,y],\"radius\":30}
  {\"cmd\":\"arrow\",\"from\":[x,y],\"to\":[x,y]}  {\"cmd\":\"arrow_to\",\"rect\":[..],\"from_side\":\"auto\"}
  {\"cmd\":\"label\",\"text\":\"...\",\"rect\":[..],\"placement\":\"auto\"} (or \"point\":[x,y])
  {\"cmd\":\"badge\",\"n\":2,\"rect\":[..],\"corner\":\"top_left\"}  {\"cmd\":\"spotlight\",\"rects\":[[..],[..]]}
  {\"cmd\":\"stroke\",\"points\":[[x,y],..]}  {\"cmd\":\"line\",\"from\":[x,y],\"to\":[x,y]}
  {\"cmd\":\"box_text\",\"text\":\"...\",\"position\":\"caption\"} (or [x,y], \"monitor\":1)
  {\"cmd\":\"update\",\"id\":7,\"rect\":[..]} (or rects, points, point, from+to)
  {\"cmd\":\"clear\",\"id\":7} | {\"cmd\":\"clear\",\"group\":\"guide\"} | {\"cmd\":\"clear\"}
  {\"cmd\":\"list\"}  {\"cmd\":\"set_visible\",\"visible\":false}
hint layer:
  {\"cmd\":\"hints\",\"tags\":[{\"text\":\"7\",\"rect\":[..],\"target\":[..],\"lit\":false},..],\"group\":\"hints\"}
  {\"cmd\":\"hints_update\",\"id\":7,\"tags\":[..]} (or \"rects\":[[..],..] for the same tags moved)
  {\"cmd\":\"font\",\"family\":\"Segoe UI\"} (null for the default: Segoe UI Variable, else Segoe UI)
  {\"cmd\":\"grid\",\"rect\":[..]} then {\"cmd\":\"update\",\"id\":8,\"rect\":[..]} to narrow it into a cell
each command prints one JSON line (annotations reply at once with their id; moves when they finish);
the process exits when stdin closes.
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
        Some("demo-draw") => args.options().and_then(demo_draw),
        Some("bench-draw") => args.options().and_then(bench_draw),
        Some("monitors") => {
            monitors();
            Ok(())
        }
        Some("shots") => shots(args.0.get(1).map_or("E:\\tmp\\skyclimb-overlay-shots", String::as_str)),
        Some("shots-hints") => {
            let dir = args.0.get(1).map_or("E:\\tmp\\skyclimb-hints-shots", String::as_str);
            hints_cli::shots(std::path::Path::new(dir)).map(|written| {
                for p in written {
                    println!("{}", p.display());
                }
            })
        }
        Some("shots-text") => {
            let dir = args.0.get(1).map_or("E:\\tmp\\skyclimb-hints-shots\\text", String::as_str);
            text_cli::shots(std::path::Path::new(dir)).map(|written| {
                for p in written {
                    println!("{}", p.display());
                }
            })
        }
        Some("bench-hints") => hints_cli::bench(args.flag("--screen")),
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
    Value(serde_json::Value),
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
                Reply::Value(v) => v,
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
        // New commands (annotations, retarget) are read from a flat set of optional fields; the original
        // pointer commands keep their exact shape. `label` with a rect or point is an annotation.
        if let Some(v) = text_cli::command(&line).or_else(|| hints_cli::command(&ov, &line)) {
            if tx.send(Reply::Value(v)).is_err() {
                break;
            }
            continue;
        }
        if let Some(reply) = extended(&ov, &line) {
            if tx.send(reply).is_err() {
                break;
            }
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

/// Every field any annotation or retarget command can carry.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Ext {
    cmd: String,
    id: Option<u64>,
    rect: Option<[i32; 4]>,
    rects: Option<Vec<[i32; 4]>>,
    points: Option<Vec<[i32; 2]>>,
    point: Option<[i32; 2]>,
    center: Option<[i32; 2]>,
    radius: Option<i32>,
    from: Option<[i32; 2]>,
    to: Option<[i32; 2]>,
    x: Option<i32>,
    y: Option<i32>,
    text: Option<String>,
    label: Option<String>,
    style: Option<String>,
    fill: bool,
    from_side: Option<String>,
    placement: Option<String>,
    n: Option<u32>,
    corner: Option<String>,
    position: Option<serde_json::Value>,
    monitor: Option<usize>,
    group: Option<String>,
    color: Option<String>,
    ttl_ms: Option<u32>,
    visible: Option<bool>,
}

fn rect4(r: [i32; 4]) -> Rect {
    Rect {
        left: r[0],
        top: r[1],
        right: r[2],
        bottom: r[3],
    }
}

fn pt(p: [i32; 2]) -> (i32, i32) {
    (p[0], p[1])
}

fn need<T>(v: Option<T>, what: &str) -> Result<T, String> {
    v.ok_or_else(|| format!("missing {what}"))
}

fn parse_opt<T: std::str::FromStr<Err = String> + Default>(v: &Option<String>) -> Result<T, String> {
    v.as_deref().map_or(Ok(T::default()), str::parse)
}

/// Handle a command added with the annotation layer. `None` means it is one of the original commands.
fn extended(ov: &Overlay, line: &str) -> Option<Reply> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let cmd = v.get("cmd").and_then(|c| c.as_str()).unwrap_or_default().to_string();
    let has = |k: &str| v.get(k).is_some();
    let annot = matches!(
        cmd.as_str(),
        "highlight" | "circle" | "arrow" | "arrow_to" | "badge" | "spotlight" | "stroke" | "line" | "box_text"
    ) || (cmd == "label" && (has("rect") || has("point")));
    let other = matches!(
        cmd.as_str(),
        "retarget" | "finish_now" | "update" | "clear" | "list" | "set_visible"
    );
    if !annot && !other {
        return None;
    }
    let e: Ext = match serde_json::from_value(v) {
        Ok(e) => e,
        Err(err) => {
            return Some(Reply::Value(
                json!({"cmd": cmd, "ok": false, "error": format!("bad command: {err}")}),
            ));
        }
    };
    let res = if annot { annotate(ov, e) } else { control(ov, e) };
    Some(match res {
        Ok(r) => r,
        Err(err) => Reply::Value(json!({"cmd": cmd, "ok": false, "error": err})),
    })
}

fn annotate(ov: &Overlay, e: Ext) -> Result<Reply, String> {
    let shape = match e.cmd.as_str() {
        "highlight" => Shape::Highlight {
            rect: rect4(need(e.rect, "rect")?),
            style: parse_opt(&e.style)?,
            fill: e.fill,
        },
        "circle" => match (e.rect, e.center, e.radius) {
            (Some(r), _, _) => Shape::Circle {
                rect: rect4(r),
                enclose: true,
            },
            (None, Some(c), Some(r)) => Shape::Circle {
                rect: Rect::from_xywh(c[0] - r, c[1] - r, 2 * r, 2 * r),
                enclose: false,
            },
            _ => return Err("circle needs rect, or center and radius".into()),
        },
        "arrow" => Shape::Arrow {
            from: pt(need(e.from, "from")?),
            to: pt(need(e.to, "to")?),
        },
        "arrow_to" => Shape::ArrowTo {
            rect: rect4(need(e.rect, "rect")?),
            from: e.from.map(pt),
            side: parse_opt(&e.from_side)?,
        },
        "label" => Shape::Label {
            text: need(e.text, "text")?,
            anchor: match (e.rect, e.point) {
                (Some(r), _) => Anchor::Rect(rect4(r)),
                (None, Some(p)) => Anchor::Point(p[0], p[1]),
                _ => return Err("label needs rect or point".into()),
            },
            placement: parse_opt(&e.placement)?,
        },
        "badge" => Shape::Badge {
            n: need(e.n, "n")?,
            rect: rect4(need(e.rect, "rect")?),
            corner: parse_opt::<Corner>(&e.corner)?,
        },
        "spotlight" => Shape::Spotlight {
            rects: e.rects.unwrap_or_default().into_iter().map(rect4).collect(),
        },
        "stroke" => Shape::Stroke {
            points: need(e.points, "points")?.into_iter().map(pt).collect(),
        },
        "line" => Shape::Line {
            from: pt(need(e.from, "from")?),
            to: pt(need(e.to, "to")?),
        },
        "box_text" => Shape::BoxText {
            text: need(e.text, "text")?,
            pos: match &e.position {
                None => TextPos::Caption(e.monitor),
                Some(serde_json::Value::String(s)) if s == "caption" => TextPos::Caption(e.monitor),
                Some(v) => {
                    let p: [i32; 2] = serde_json::from_value(v.clone()).map_err(|_| "position is \"caption\" or [x, y]".to_string())?;
                    TextPos::At(p[0], p[1])
                }
            },
        },
        other => return Err(format!("unknown command {other}")),
    };
    let opts = AnnotOptions {
        group: e.group,
        color: parse_opt(&e.color)?,
        ttl_ms: e.ttl_ms,
        delay_ms: None,
        dismiss: Default::default(),
    };
    let id = ov.annotate(shape, opts).map_err(err)?;
    Ok(Reply::Value(json!({"cmd": e.cmd, "ok": true, "id": id})))
}

fn control(ov: &Overlay, e: Ext) -> Result<Reply, String> {
    let ok = |extra: serde_json::Value| {
        let mut v = json!({"cmd": e.cmd, "ok": true});
        if let (Some(m), Some(x)) = (v.as_object_mut(), extra.as_object()) {
            m.extend(x.clone());
        }
        Reply::Value(v)
    };
    match e.cmd.as_str() {
        "retarget" => {
            let target = match (e.rect, e.x, e.y) {
                (Some(r), _, _) => Target::Rect(rect4(r)),
                (None, Some(x), Some(y)) => Target::Point(x, y),
                _ => return Err("retarget needs x and y, or rect".into()),
            };
            ov.retarget(target, e.label).map(|t| Reply::Ticket("retarget", t)).map_err(err)
        }
        "finish_now" => ov.finish_now().map(|_| ok(json!({}))).map_err(err),
        "update" => {
            let id = need(e.id, "id")?;
            let geom = if let Some(r) = e.rect {
                Geom::Rect(rect4(r))
            } else if let Some(v) = e.rects {
                Geom::Rects(v.into_iter().map(rect4).collect())
            } else if let Some(p) = e.points {
                Geom::Points(p.into_iter().map(pt).collect())
            } else if let (Some(f), Some(t)) = (e.from, e.to) {
                Geom::Points(vec![pt(f), pt(t)])
            } else if let Some(p) = e.point.or(e.center) {
                Geom::Point(p[0], p[1])
            } else {
                return Err("update needs rect, rects, points, from and to, or point".into());
            };
            ov.update(id, geom).map(|_| ok(json!({"id": id}))).map_err(err)
        }
        "clear" => {
            let which = match (e.id, e.group) {
                (Some(id), _) => Clear::Id(id),
                (None, Some(g)) => Clear::Group(g),
                _ => Clear::All,
            };
            ov.clear(which).map(|n| ok(json!({"cleared": n}))).map_err(err)
        }
        "list" => {
            let list = ov.list().map_err(err)?;
            let items: Vec<serde_json::Value> = list
                .iter()
                .map(|a| {
                    json!({
                        "id": a.id,
                        "kind": a.kind,
                        "group": a.group,
                        "bounds": a.bounds.map(|b| [b.left, b.top, b.right, b.bottom]),
                        "windows": a.windows,
                        "first_frame_ms": a.first_frame_us.map(|u| u as f64 / 1000.0),
                        "closing": a.closing,
                    })
                })
                .collect();
            Ok(ok(json!({"annotations": items})))
        }
        "set_visible" => ov.set_visible(need(e.visible, "visible")?).map(|_| ok(json!({}))).map_err(err),
        other => Err(format!("unknown command {other}")),
    }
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

// ---------------------------------------------------------------- demo-draw

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// About 12 seconds on the primary monitor: each primitive in turn, a three-step guide with the pointer
/// visiting each step, a re-anchor, a spotlight, then clear. Display only: no input, no focus.
fn demo_draw(opts: OverlayOptions) -> Result<(), String> {
    let m = primary()?;
    let w = m.work;
    let s = m.dpi as f64 / 96.0;
    let at = |fx: f64, fy: f64| (w.left + (w.width() as f64 * fx) as i32, w.top + (w.height() as f64 * fy) as i32);
    // Made-up control rects, sized in logical pixels.
    let rect = |fx: f64, fy: f64, lw: f64, lh: f64| {
        let (x, y) = at(fx, fy);
        let (rw, rh) = ((lw * s) as i32, (lh * s) as i32);
        Rect::from_xywh(x - rw / 2, y - rh / 2, rw, rh)
    };
    let g = |name: &str| AnnotOptions::group(name);
    let witness = Witness::start(Duration::from_millis(4));
    let started = Instant::now();
    let ov = Overlay::start(OverlayOptions {
        start_at: Some(at(0.5, 0.5)),
        park_after_ms: None,
        ..opts
    })
    .map_err(err)?;
    let caption = |text: &str| -> Result<(), String> {
        ov.clear(Clear::Group("caption".into())).map_err(err)?;
        ov.box_text(text, TextPos::Caption(None), g("caption")).map_err(err)?;
        Ok(())
    };

    caption("highlight: outline, pulse, marching")?;
    ov.highlight(rect(0.25, 0.3, 140.0, 34.0), HighlightStyle::Outline, g("tour"))
        .map_err(err)?;
    ov.highlight(rect(0.5, 0.3, 140.0, 34.0), HighlightStyle::Pulse, g("tour"))
        .map_err(err)?;
    ov.highlight(rect(0.75, 0.3, 140.0, 34.0), HighlightStyle::Marching, g("tour"))
        .map_err(err)?;
    pause(1500);
    ov.clear(Clear::Group("tour".into())).map_err(err)?;

    caption("circle: drawn on, for \"click here\"")?;
    ov.circle(rect(0.5, 0.4, 120.0, 34.0), g("tour")).map_err(err)?;
    pause(900);
    ov.clear(Clear::Group("tour".into())).map_err(err)?;

    caption("arrow_to finds free space; arrow goes point to point")?;
    let target = rect(0.5, 0.45, 160.0, 36.0);
    ov.highlight(target, HighlightStyle::Outline, g("tour")).map_err(err)?;
    ov.arrow_to(target, Side::Auto, g("tour")).map_err(err)?;
    ov.arrow(at(0.75, 0.6), at(0.62, 0.48), g("tour").color(Color::Neutral))
        .map_err(err)?;
    pause(1000);
    ov.clear(Clear::Group("tour".into())).map_err(err)?;

    caption("label: a callout placed where there is room")?;
    let target = rect(0.5, 0.4, 160.0, 36.0);
    ov.highlight(target, HighlightStyle::Outline, g("tour")).map_err(err)?;
    ov.label("Export the sheet as a PDF", Anchor::Rect(target), Side::Auto, g("tour"))
        .map_err(err)?;
    pause(1000);
    ov.clear(Clear::Group("tour".into())).map_err(err)?;

    caption("stroke and line")?;
    let (x0, y0) = at(0.38, 0.5);
    let pts: Vec<(i32, i32)> = (0..30)
        .map(|i| {
            let t = i as f64 / 29.0;
            (x0 + (t * 360.0 * s) as i32, y0 + ((t * 10.0).sin() * 6.0 * s) as i32)
        })
        .collect();
    ov.stroke(&pts, g("tour")).map_err(err)?;
    ov.line(at(0.38, 0.56), at(0.62, 0.56), g("tour").color(Color::Success))
        .map_err(err)?;
    pause(900);
    ov.clear(Clear::All).map_err(err)?;
    pause(200);

    // A three-step guide: badge, highlight and label on each step, the pointer visiting each.
    let steps = [
        (rect(0.2, 0.25, 120.0, 32.0), "Open the File menu"),
        (rect(0.5, 0.45, 280.0, 32.0), "Type the file name here"),
        (rect(0.78, 0.7, 120.0, 34.0), "Then press Continue"),
    ];
    let mut ids = Vec::new();
    let mut arrivals = Vec::new();
    for (i, (r, text)) in steps.iter().enumerate() {
        caption(&format!("guide: step {} of 3", i + 1))?;
        ov.badge(i as u32 + 1, *r, g("guide")).map_err(err)?;
        let h = ov.highlight(*r, HighlightStyle::Outline, g("guide")).map_err(err)?;
        let l = ov.label(*text, Anchor::Rect(*r), Side::Auto, g("guide")).map_err(err)?;
        ids.push((h, l));
        let d = ov
            .target_rect(*r, MoveOptions::label(*text).wait())
            .and_then(Ticket::wait)
            .map_err(err)?;
        arrivals.push((d.at, diag::cursor_pos()));
        ov.click_pulse().and_then(Ticket::wait).map_err(err)?;
        pause(700);
    }
    // The third control "moves": re-anchor its highlight and label, and send the pointer after it.
    caption("update: annotations follow a control that moved")?;
    let moved = rect(0.7, 0.62, 120.0, 34.0);
    let (h, l) = ids[2];
    ov.update(h, Geom::Rect(moved)).map_err(err)?;
    ov.update(l, Geom::Rect(moved)).map_err(err)?;
    ov.retarget(Target::Rect(moved), None).map_err(err)?;
    pause(800);

    caption("spotlight")?;
    ov.clear(Clear::Group("guide".into())).map_err(err)?;
    ov.spotlight(&[steps[0].0, steps[1].0, moved], AnnotOptions::default())
        .map_err(err)?;
    pause(1300);
    ov.clear(Clear::All).map_err(err)?;
    ov.park().map_err(err)?;
    pause(400);
    let left = ov.list().map_err(err)?.len();
    let excluded = ov.capture_excluded();
    ov.shutdown();
    println!(
        "demo-draw ran {:.1} s on the primary monitor (dpi {}); {left} annotations left after clear",
        started.elapsed().as_secs_f64(),
        m.dpi
    );
    println!("excluded from capture: {excluded}");
    witness.finish(&arrivals);
    Ok(())
}

// ---------------------------------------------------------------- bench-draw

fn settle_mem(what: &str, ov: &Overlay) -> (usize, usize) {
    pause(500);
    let (ws, pr) = diag::process_memory().unwrap_or_default();
    let windows: usize = ov.list().map(|l| l.iter().map(|a| a.windows).sum()).unwrap_or(0);
    println!(
        "memory {what}: working set {}, private {}, {windows} annotation windows",
        mb(ws),
        mb(pr)
    );
    (ws, pr)
}

fn pctl(v: &mut [f64], q: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * q).round() as usize]
}

/// Five annotations of different kinds around a point.
fn five(ov: &Overlay, x: i32, y: i32, s: f64, group: &str) -> Result<(), String> {
    let p = |v: f64| (v * s) as i32;
    let r = Rect::from_xywh(x, y, p(140.0), p(32.0));
    let o = || AnnotOptions::group(group);
    ov.highlight(r, HighlightStyle::Outline, o()).map_err(err)?;
    ov.badge(1, r, o()).map_err(err)?;
    ov.label("Press this to continue", Anchor::Rect(r), Side::Auto, o()).map_err(err)?;
    ov.arrow_to(r, Side::Left, o()).map_err(err)?;
    ov.circle(Rect::from_xywh(x + p(220.0), y, p(80.0), p(28.0)), o()).map_err(err)?;
    Ok(())
}

fn bench_draw(opts: OverlayOptions) -> Result<(), String> {
    let witness = Witness::start(Duration::from_millis(250));
    let m = primary()?;
    let w = m.work;
    let s = m.dpi as f64 / 96.0;
    let at = |fx: f64, fy: f64| (w.left + (w.width() as f64 * fx) as i32, w.top + (w.height() as f64 * fy) as i32);
    println!("primary monitor {}x{} dpi {}", m.rect.width(), m.rect.height(), m.dpi);
    mem_line("before start");
    let ov = Overlay::start(OverlayOptions {
        park_after_ms: None,
        start_at: Some(at(0.5, 0.5)),
        ..opts
    })
    .map_err(err)?;
    ov.move_to(at(0.5, 0.5).0, at(0.5, 0.5).1, MoveOptions::label("bench").wait())
        .map_err(err)?;
    settle_mem("pointer only, 0 annotations", &ov);

    let (x, y) = at(0.2, 0.2);
    five(&ov, x, y, s, "a")?;
    settle_mem("5 annotations", &ov);
    for (i, (fx, fy)) in [(0.2, 0.45), (0.2, 0.7), (0.55, 0.2)].iter().enumerate() {
        let (x, y) = at(*fx, *fy);
        five(&ov, x, y, s, &format!("b{i}"))?;
    }
    settle_mem("20 annotations", &ov);

    let s0 = ov.stats();
    let idle = cpu_over(|| pause(3000));
    let s1 = ov.stats();
    println!(
        "cpu, 20 static annotations on screen (3 s): {idle:.3}% of one core; overlay thread woke {} times, {} annotation frames",
        s1.wakes - s0.wakes,
        s1.annot_frames - s0.annot_frames
    );

    let sp = ov
        .spotlight(
            &[Rect::from_xywh(x, y, (300.0 * s) as i32, (60.0 * s) as i32)],
            AnnotOptions::group("spot"),
        )
        .map_err(err)?;
    settle_mem("20 annotations + spotlight on the primary monitor", &ov);
    let spot = ov.list().map_err(err)?.into_iter().find(|a| a.id == sp);
    if let Some(a) = spot {
        println!(
            "spotlight uses {} windows over {:?} (panel plus hole-corner strips)",
            a.windows, a.bounds
        );
    }
    ov.clear(Clear::Group("spot".into())).map_err(err)?;
    settle_mem("after clearing the spotlight", &ov);
    ov.clear(Clear::All).map_err(err)?;
    settle_mem("after clearing everything", &ov);

    // Animating: one pulsing and one marching highlight.
    let (x, y) = at(0.4, 0.4);
    ov.highlight(
        Rect::from_xywh(x, y, (200.0 * s) as i32, (40.0 * s) as i32),
        HighlightStyle::Pulse,
        AnnotOptions::group("anim"),
    )
    .map_err(err)?;
    ov.highlight(
        Rect::from_xywh(x, y + (80.0 * s) as i32, (200.0 * s) as i32, (40.0 * s) as i32),
        HighlightStyle::Marching,
        AnnotOptions::group("anim"),
    )
    .map_err(err)?;
    pause(400);
    let s0 = ov.stats();
    let anim = cpu_over(|| pause(3000));
    let s1 = ov.stats();
    println!(
        "cpu, a pulsing and a marching highlight (3 s): {anim:.2}% of one core; {} annotation frames ({:.1} fps)",
        s1.annot_frames - s0.annot_frames,
        (s1.annot_frames - s0.annot_frames) as f64 / 3.0
    );
    ov.clear(Clear::All).map_err(err)?;
    pause(300);

    // Draw-on churn: a circle and an arrow every 300 ms, each cleared after 250 ms.
    let churn = cpu_over(|| {
        for i in 0..10 {
            let (x, y) = at(0.3 + 0.04 * i as f64, 0.5);
            let r = Rect::from_xywh(x, y, (120.0 * s) as i32, (32.0 * s) as i32);
            let _ = ov.circle(r, AnnotOptions::default().ttl(250));
            let _ = ov.arrow_to(r, Side::Auto, AnnotOptions::default().ttl(250));
            pause(300);
        }
    });
    println!("cpu, a circle and an arrow drawing on every 300 ms (3 s): {churn:.2}% of one core");
    pause(400);

    // Command to first frame, overlay idle beforehand.
    let mut lat = Vec::new();
    let mut lat_label = Vec::new();
    for i in 0..30 {
        let (x, y) = at(0.3 + 0.01 * i as f64, 0.3);
        let r = Rect::from_xywh(x, y, (120.0 * s) as i32, (32.0 * s) as i32);
        let id = ov.highlight(r, HighlightStyle::Outline, AnnotOptions::default()).map_err(err)?;
        let lid = ov
            .label(format!("Step {i}"), Anchor::Rect(r), Side::Auto, AnnotOptions::default())
            .map_err(err)?;
        pause(40);
        for a in ov.list().map_err(err)? {
            if let Some(us) = a.first_frame_us {
                if a.id == id {
                    lat.push(us as f64 / 1000.0);
                } else if a.id == lid {
                    lat_label.push(us as f64 / 1000.0);
                }
            }
        }
        ov.clear(Clear::All).map_err(err)?;
        pause(200);
    }
    println!(
        "highlight command to first frame (n={}): p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms",
        lat.len(),
        pctl(&mut lat, 0.5),
        pctl(&mut lat, 0.95),
        pctl(&mut lat, 1.0)
    );
    println!(
        "label command to first frame (text rendered fresh each time, n={}): p50 {:.2} ms, p95 {:.2} ms",
        lat_label.len(),
        pctl(&mut lat_label, 0.5),
        pctl(&mut lat_label, 0.95)
    );

    // Update: call round trip, first frame of the slide, and per-frame cost while it slides.
    let (x, y) = at(0.3, 0.4);
    let r0 = Rect::from_xywh(x, y, (140.0 * s) as i32, (34.0 * s) as i32);
    let h = ov.highlight(r0, HighlightStyle::Outline, AnnotOptions::default()).map_err(err)?;
    let l = ov
        .label("Follow me", Anchor::Rect(r0), Side::Auto, AnnotOptions::default())
        .map_err(err)?;
    pause(300);
    let (mut call, mut first, mut frame) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..30 {
        let dx = ((i % 2) as f64 * 80.0 * s) as i32;
        let r = Rect::from_xywh(x + dx, y + dx / 2, r0.width(), r0.height());
        let t0 = Instant::now();
        ov.update(h, Geom::Rect(r)).map_err(err)?;
        call.push(t0.elapsed().as_secs_f64() * 1000.0);
        ov.update(l, Geom::Rect(r)).map_err(err)?;
        pause(50);
        for a in ov.list().map_err(err)? {
            if a.id == h {
                if let Some(us) = a.update_first_frame_us {
                    first.push(us as f64 / 1000.0);
                }
                frame.push(a.last_frame_us as f64 / 1000.0);
            }
        }
        pause(100);
    }
    println!(
        "update: call returns in p50 {:.3} ms; first frame of the slide p50 {:.2} ms p95 {:.2} ms; a highlight slide frame costs p50 {:.2} ms",
        pctl(&mut call, 0.5),
        pctl(&mut first, 0.5),
        pctl(&mut first, 0.95),
        pctl(&mut frame, 0.5)
    );
    ov.clear(Clear::All).map_err(err)?;
    pause(400);
    let s0 = ov.stats();
    let after = cpu_over(|| pause(2000));
    let s1 = ov.stats();
    println!(
        "cpu after clear (2 s): {after:.3}% of one core; overlay thread woke {} times",
        s1.wakes - s0.wakes
    );
    mem_line("end");
    ov.shutdown();
    witness.finish(&[]);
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

// ---------------------------------------------------------------- shots

/// A made-up application window to draw annotations on: toolbar buttons, a search box, a list, a button.
struct FakeUi {
    file: Rect,
    save: Rect,
    export: Rect,
    search: Rect,
    row: Rect,
    cont: Rect,
}

fn fake_ui(b: &mut Board, m: &diag::MonitorInfo, dark: bool) -> FakeUi {
    let s = m.dpi as f64 / 96.0;
    let px = |v: f64| (v * s).round() as i32;
    let (bg, bar, ctl, ink, line) = if dark {
        (0x1F2023, 0x2A2B2F, 0x3A3B40, 0xD8D9DC, 0x34353A)
    } else {
        (0xF3F3F3, 0xFFFFFF, 0xE6E7EA, 0x26272B, 0xE2E3E6)
    };
    let w = m.rect;
    b.fill(w, bg, 0.0);
    b.fill(Rect::from_xywh(w.left, w.top, w.width(), px(44.0)), bar, 0.0);
    let mut x = w.left + px(12.0);
    let mut rects = Vec::new();
    for name in ["File", "Edit", "View", "Save", "Export"] {
        let r = Rect::from_xywh(x, w.top + px(8.0), px(18.0 + 7.2 * name.len() as f64), px(28.0));
        b.fill(r, ctl, 4.0 * s as f32);
        b.caption(name, r.left + px(9.0), r.top + px(5.0), 13.0 * s as f32, ink);
        rects.push(r);
        x = r.right + px(6.0);
    }
    let search = Rect::from_xywh(w.left + px(360.0), w.top + px(8.0), px(300.0), px(28.0));
    b.fill(search, ctl, 4.0 * s as f32);
    b.caption(
        "Search files",
        search.left + px(10.0),
        search.top + px(5.0),
        13.0 * s as f32,
        if dark { 0x8E9096 } else { 0x7A7C82 },
    );
    let mut row = Rect::default();
    for i in 0..9 {
        let r = Rect::from_xywh(w.left + px(24.0), w.top + px(64.0 + 34.0 * i as f64), px(560.0), px(30.0));
        b.fill(Rect::from_xywh(r.left, r.bottom, r.width(), px(1.0).max(1)), line, 0.0);
        let names = [
            "Quarterly report.xlsx",
            "Invoice 0142.pdf",
            "Holiday plan.docx",
            "Logo final.png",
            "Budget 2027.xlsx",
        ];
        b.caption(names[i % names.len()], r.left + px(6.0), r.top + px(6.0), 13.0 * s as f32, ink);
        if i == 3 {
            row = r;
        }
    }
    let cont = Rect::from_xywh(w.left + px(460.0), w.top + px(400.0), px(120.0), px(32.0));
    b.fill(cont, 0x2563EB, 5.0 * s as f32);
    b.caption("Continue", cont.left + px(30.0), cont.top + px(7.0), 13.0 * s as f32, 0xFFFFFF);
    FakeUi {
        file: rects[0],
        save: rects[3],
        export: rects[4],
        search,
        row,
        cont,
    }
}

/// Render each primitive headlessly (the same scene and rasteriser the overlay windows use) onto a fake
/// application, on light and dark backgrounds, and write PNGs. Nothing is shown on screen.
fn shots(dir: &str) -> Result<(), String> {
    let dir = std::path::Path::new(dir);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let accent = OverlayOptions::default().accent;
    // A 150% monitor like the owner's primary, cropped to the part the fake window uses.
    let dpi = 144;
    let s = dpi as f64 / 96.0;
    let px = |v: f64| (v * s).round() as i32;
    let full = Rect::from_xywh(0, 0, px(720.0), px(470.0));
    let m = diag::MonitorInfo {
        rect: full,
        work: full,
        dpi,
        primary: true,
    };
    let mons = [m];
    type Scene<'a> = Box<dyn Fn(&mut Board, &FakeUi) + 'a>;
    let at = |r: Rect| (r.center().0, r.center().1);
    let scenes: Vec<(&str, Scene)> = vec![
        (
            "highlight",
            Box::new(|b, u| {
                b.annotate(
                    &Shape::Highlight {
                        rect: u.save,
                        style: HighlightStyle::Outline,
                        fill: false,
                    },
                    Color::Accent,
                    &mons,
                    1e4,
                );
                b.annotate(
                    &Shape::Highlight {
                        rect: u.search,
                        style: HighlightStyle::Marching,
                        fill: false,
                    },
                    Color::Accent,
                    &mons,
                    1e4,
                );
                b.annotate(
                    &Shape::Highlight {
                        rect: u.row,
                        style: HighlightStyle::Outline,
                        fill: true,
                    },
                    Color::Success,
                    &mons,
                    1e4,
                );
                b.annotate(
                    &Shape::Highlight {
                        rect: u.cont,
                        style: HighlightStyle::Pulse,
                        fill: false,
                    },
                    Color::Danger,
                    &mons,
                    1e4,
                );
            }),
        ),
        (
            "circle",
            Box::new(|b, u| {
                b.annotate(
                    &Shape::Circle {
                        rect: u.cont,
                        enclose: true,
                    },
                    Color::Accent,
                    &mons,
                    1e4,
                );
                b.annotate(
                    &Shape::Circle {
                        rect: u.export,
                        enclose: true,
                    },
                    Color::Accent,
                    &mons,
                    150.0,
                );
                let (x, y) = at(u.row);
                b.annotate(
                    &Shape::Circle {
                        rect: Rect::from_xywh(x + px(150.0), y - px(14.0), px(28.0), px(28.0)),
                        enclose: false,
                    },
                    Color::Warning,
                    &mons,
                    1e4,
                );
            }),
        ),
        (
            "arrow",
            Box::new(|b, u| {
                b.annotate(
                    &Shape::ArrowTo {
                        rect: u.cont,
                        from: None,
                        side: Side::Auto,
                    },
                    Color::Accent,
                    &mons,
                    1e4,
                );
                b.annotate(
                    &Shape::ArrowTo {
                        rect: u.search,
                        from: None,
                        side: Side::Bottom,
                    },
                    Color::Accent,
                    &mons,
                    1e4,
                );
                b.annotate(
                    &Shape::Arrow {
                        from: (u.row.right + px(110.0), u.row.bottom + px(70.0)),
                        to: (u.row.right + px(8.0), u.row.center().1),
                    },
                    Color::Neutral,
                    &mons,
                    1e4,
                );
            }),
        ),
        (
            "label",
            Box::new(|b, u| {
                b.annotate(
                    &Shape::Highlight {
                        rect: u.export,
                        style: HighlightStyle::Outline,
                        fill: false,
                    },
                    Color::Accent,
                    &mons,
                    1e4,
                );
                b.annotate(
                    &Shape::Label {
                        text: "Export the sheet as PDF".into(),
                        anchor: Anchor::Rect(u.export),
                        placement: Side::Auto,
                    },
                    Color::Accent,
                    &mons,
                    1e4,
                );
                b.annotate(
                    &Shape::Label {
                        text: "Pick this row, then press Continue. The file opens in a new window once it has downloaded, which can take a few seconds on a slow connection.".into(),
                        anchor: Anchor::Rect(u.row),
                        placement: Side::Right,
                    },
                    Color::Accent,
                    &mons,
                    1e4,
                );
            }),
        ),
        (
            "badge",
            Box::new(|b, u| {
                for (i, r) in [u.file, u.search, u.cont].into_iter().enumerate() {
                    b.annotate(
                        &Shape::Badge {
                            n: i as u32 + 1,
                            rect: r,
                            corner: Corner::TopLeft,
                        },
                        Color::Accent,
                        &mons,
                        1e4,
                    );
                }
                b.annotate(
                    &Shape::Badge {
                        n: 12,
                        rect: u.row,
                        corner: Corner::TopRight,
                    },
                    Color::Success,
                    &mons,
                    1e4,
                );
                b.annotate(
                    &Shape::Badge {
                        n: 4,
                        rect: u.export,
                        corner: Corner::BottomRight,
                    },
                    Color::Warning,
                    &mons,
                    1e4,
                );
            }),
        ),
        (
            "spotlight",
            Box::new(|b, u| {
                b.annotate(
                    &Shape::Spotlight {
                        rects: vec![u.search, u.cont],
                    },
                    Color::Accent,
                    &mons,
                    1e4,
                );
            }),
        ),
        (
            "stroke",
            Box::new(|b, u| {
                let (x, y) = (u.row.left + px(40.0), u.row.bottom + px(4.0));
                let pts: Vec<(i32, i32)> = (0..24)
                    .map(|i| {
                        let t = i as f64 / 23.0;
                        (x + px(220.0 * t), y + px(3.0 * (t * 9.0).sin()))
                    })
                    .collect();
                b.annotate(&Shape::Stroke { points: pts }, Color::Accent, &mons, 1e4);
                let loop_pts: Vec<(i32, i32)> = (0..40)
                    .map(|i| {
                        let t = i as f64 / 39.0 * 6.0;
                        (
                            u.cont.left - px(150.0) + px(14.0 * t) + px(14.0 * t.cos()),
                            u.cont.center().1 + px(14.0 * t.sin()),
                        )
                    })
                    .collect();
                b.annotate(&Shape::Stroke { points: loop_pts }, Color::Danger, &mons, 1e4);
                b.annotate(
                    &Shape::Line {
                        from: (u.search.left, u.search.bottom + px(8.0)),
                        to: (u.search.right, u.search.bottom + px(8.0)),
                    },
                    Color::Success,
                    &mons,
                    1e4,
                );
            }),
        ),
        (
            "caption",
            Box::new(|b, u| {
                b.annotate(
                    &Shape::BoxText {
                        text: "Step 2 of 3: choose where to save the export".into(),
                        pos: TextPos::Caption(None),
                    },
                    Color::Accent,
                    &mons,
                    1e4,
                );
                let (x, _) = at(u.cont);
                b.annotate(
                    &Shape::BoxText {
                        text: "Free-standing note".into(),
                        pos: TextPos::At(x - px(60.0), u.row.bottom + px(20.0)),
                    },
                    Color::Accent,
                    &mons,
                    1e4,
                );
            }),
        ),
        (
            "guide",
            Box::new(|b, u| {
                let steps = [
                    (u.file, "Open the File menu"),
                    (u.search, "Type the file name here"),
                    (u.cont, "Then press Continue"),
                ];
                for (i, (r, t)) in steps.iter().enumerate() {
                    let o = (Color::Accent, &mons[..], 1e4);
                    b.annotate(
                        &Shape::Highlight {
                            rect: *r,
                            style: HighlightStyle::Outline,
                            fill: false,
                        },
                        o.0,
                        o.1,
                        o.2,
                    );
                    b.annotate(
                        &Shape::Badge {
                            n: i as u32 + 1,
                            rect: *r,
                            corner: Corner::TopLeft,
                        },
                        o.0,
                        o.1,
                        o.2,
                    );
                    b.annotate(
                        &Shape::Label {
                            text: (*t).into(),
                            anchor: Anchor::Rect(*r),
                            placement: Side::Auto,
                        },
                        o.0,
                        o.1,
                        o.2,
                    );
                }
                b.pointer(u.cont.center().0, u.cont.center().1, Some("Continue"), s as f32);
            }),
        ),
    ];
    let mut written = Vec::new();
    for (name, draw) in &scenes {
        for dark in [false, true] {
            let mut b = Board::new(full, 0, accent);
            let ui = fake_ui(&mut b, &m, dark);
            draw(&mut b, &ui);
            let path = dir.join(format!("{name}-{}.png", if dark { "dark" } else { "light" }));
            b.save_png(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            written.push(path);
        }
    }
    written.extend(shots_guide::run(&dir.join("guide"))?);
    written.extend(hints_cli::shots(&dir.join("hints"))?);
    for p in written {
        println!("{}", p.display());
    }
    Ok(())
}
