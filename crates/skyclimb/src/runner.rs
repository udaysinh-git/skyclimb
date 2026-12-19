//! The runner game (Chrome's dinosaur) as frames show it: where the canvas sits, what one frame
//! holds (the T-rex, its height above the ground, the obstacles), and a recorder that keeps the
//! last seconds of the game canvas with every key sent and dumps them at each game over.
//!
//! The recorder is a test instrument: it runs only when `SKYCLIMB_RUNNER_REC` names a directory,
//! reads only the canvas rectangle of the watched game and writes only that.

pub mod play;
pub mod score;

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Where the game sits on screen. `canvas` is x, y, w, h in screen pixels; `rex_x` (the T-rex's
/// left) and `foot` (the row under a standing T-rex) are canvas pixels; `s` is screen pixels per
/// game pixel; `tol` the colour distance that counts as drawn (half the T-rex's contrast).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    pub canvas: [i32; 4],
    pub s: f64,
    pub rex_x: i32,
    pub foot: i32,
    pub tol: u32,
}

impl Geo {
    /// From the T-rex's box `d` (screen, left top right bottom) and the ground line's ends
    /// `line` (screen x), clipped to window rect `win`.
    pub fn new(d: [i32; 4], s: f64, tol: u32, win: [i32; 4], line: [i32; 2]) -> Geo {
        let px = |v: f64| (v * s).round() as i32;
        // The ground line's start, unless it was found right of the T-rex (then it is wrong).
        let x0 = (d[0] - px(60.0)).max(line[0].min(d[0])).max(win[0]);
        let y0 = (d[3] - px(145.0)).max(win[1]);
        // The score sits at the canvas's right end, past where the ground line is found to end.
        // On chrome://dino the canvas spans the window's width, so read on to the window's edge
        // (up to 800 game pixels right of the T-rex).
        let x1 = line[1].max(d[0] + px(800.0)).min(win[2] - 2);
        let y1 = (d[3] + px(8.0)).min(win[3]);
        Geo {
            canvas: [x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)],
            s,
            rex_x: d[0] - x0,
            foot: d[3] - y0,
            tol,
        }
    }

    pub fn px(&self, v: f64) -> i32 {
        (v * self.s).round() as i32
    }

    /// Canvas pixels to game pixels.
    pub fn game(&self, v: i32) -> f64 {
        v as f64 / self.s
    }

    /// The T-rex's front (canvas pixels): 44 game pixels from its left.
    pub fn front(&self) -> i32 {
        self.rex_x + self.px(44.0)
    }
}

/// Something drawn ahead of the T-rex: columns `x0..x1`, rows `top..bot` (canvas pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ob {
    pub x0: i32,
    pub x1: i32,
    pub top: i32,
    pub bot: i32,
}

/// What one frame shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sense {
    pub bg: u32,
    /// The T-rex's box (canvas pixels) and its feet's height above the ground in game pixels.
    pub rex: Option<[i32; 4]>,
    pub lift: f64,
    pub obs: Vec<Ob>,
    /// Runs of inked rows in the T-rex's columns (canvas rows, top and bottom exclusive).
    pub runs: Vec<[i32; 2]>,
}

impl Sense {
    pub fn on_ground(&self) -> bool {
        self.rex.is_some() && self.lift < 3.0
    }
}

fn diff(a: u32, b: u32) -> u32 {
    let ch = |k: u32| ((a >> k) & 0xff).abs_diff((b >> k) & 0xff);
    ch(16).max(ch(8)).max(ch(0))
}

/// The background: the most common colour of a sparse grid over the canvas.
pub fn background(w: i32, h: i32, px: &[u32]) -> u32 {
    let mut v = Vec::with_capacity(((w / 5 + 1) * (h / 5 + 1)) as usize);
    for y in (0..h).step_by(5) {
        for x in (0..w).step_by(5) {
            v.push(px[(y * w + x) as usize]);
        }
    }
    skyclimb_perceive::live::dominant(&v, None)
}

/// Where the canvas ends on the right: the window may show page beside it, which differs from
/// the canvas's background in every row (checked on 9 rows).
pub fn canvas_end(g: &Geo, w: i32, h: i32, px: &[u32], bg: u32) -> i32 {
    let rows: Vec<i32> = (0..9).map(|k| (h - 1) * k / 8).collect();
    let mut x = w;
    while x > w / 2 && rows.iter().all(|&y| diff(px[(y * w + x - 1) as usize], bg) > g.tol) {
        x -= 1;
    }
    x
}

/// Rows this close over the feet (game pixels) are the ground line's: not read.
pub const LOW: f64 = 6.0;

/// Whether the "GAME OVER" letters show: six or more marks in their band (80 to 105 game pixels
/// over the feet), letter sized, standing on one line, tops within 3 pixels (stars and the moon
/// of the night sky do not line up so), within 230 game pixels.
pub fn game_over(g: &Geo, s: &Sense) -> bool {
    let low = g.foot - g.px(LOW);
    let marks: Vec<&Ob> = s
        .obs
        .iter()
        .filter(|o| {
            let wd = g.game(o.x1 - o.x0);
            g.game(low - o.bot) > 80.0 && g.game(low - o.top) < 105.0 && (4.0..16.0).contains(&wd)
        })
        .collect();
    let (one, three) = (g.px(1.5).max(1), g.px(3.0).max(1));
    marks.iter().any(|m| {
        let row: Vec<&&Ob> = marks
            .iter()
            .filter(|o| (o.bot - m.bot).abs() <= one && (o.top - m.top).abs() <= three && (o.x0 - m.x0).abs() < g.px(230.0))
            .collect();
        row.len() >= 6
    })
}

/// Reads one frame of the canvas (`w` x `h`, 0xRRGGBB per pixel, top down). `was`: the T-rex's
/// height over the ground in the frame before, which tells it from a cactus passing under it or a
/// bird passing over it.
pub fn sense(g: &Geo, w: i32, h: i32, px: &[u32], was: f64) -> Sense {
    let bg = background(w, h, px);
    let ink = |x: i32, y: i32| diff(px[(y * w + x) as usize], bg) > g.tol;
    // Rows above the ground line: from 110 game pixels over the feet (birds fly up to 90; the
    // score sits higher) down to 6 game pixels over them (the line's bumps reach 5).
    let top = (g.foot - g.px(110.0)).max(0);
    let low = (g.foot - g.px(LOW)).min(h);
    // A column's lowest inked part: up from its lowest ink to a gap of over 3 game pixels (a
    // bird flying over a cactus is a separate thing).
    let gap_rows = g.px(3.0).max(1);
    let span = |x: i32| -> Option<(i32, i32)> {
        let b = (top..low).rev().find(|&y| ink(x, y))?;
        let mut t = b;
        let mut y = b;
        while y > top && b - y < low - top {
            y -= 1;
            if ink(x, y) {
                t = y;
            } else if t - y > gap_rows {
                break;
            }
        }
        Some((t, b + 1))
    };
    // The T-rex: in its body columns (the tail and the snout tip are thin), runs of inked rows
    // from 140 game pixels over the feet (its head at the top of a jump) down. A run at least 17
    // tall (a ducking T-rex shows 19) is the T-rex, or a cactus under it or a bird over it: the
    // one nearest the height it had a frame ago.
    let (cx0, cx1) = ((g.rex_x + g.px(4.0)).max(0), (g.rex_x + g.px(40.0)).min(w));
    let rtop = (g.foot - g.px(140.0)).max(0);
    let mut runs: Vec<[i32; 4]> = Vec::new();
    let mut cur: Option<[i32; 4]> = None;
    let mut blank = 0;
    for y in rtop..low {
        let xs = (cx0..cx1).filter(|&x| ink(x, y));
        let (mut a, mut b) = (i32::MAX, i32::MIN);
        for x in xs {
            a = a.min(x);
            b = b.max(x + 1);
        }
        if a < b {
            cur = Some(match cur {
                None => [a, y, b, y + 1],
                Some(r) => [r[0].min(a), r[1], r[2].max(b), y + 1],
            });
            blank = 0;
        } else if cur.is_some() {
            blank += 1;
            if blank > g.px(2.0) {
                runs.extend(cur.take());
            }
        }
    }
    runs.extend(cur);
    let rows: Vec<[i32; 2]> = runs.iter().map(|r| [r[1], r[3]]).collect();
    let rex = runs
        .into_iter()
        .filter(|r| g.game(r[3] - r[1]) >= 17.0)
        .min_by(|a, b| (g.game(low - a[3]) - was).abs().total_cmp(&(g.game(low - b[3]) - was).abs()));
    // The feet's height over the ground: the run's lowest row (a T-rex on the ground reaches the
    // rows cut above the line, so its run ends there).
    let lift = rex.map_or(was, |r| if r[3] >= low { 0.0 } else { g.game(g.foot - r[3]) });
    // Obstacles: runs of drawn columns ahead of the T-rex (gaps up to 4 game pixels inside one).
    let mut obs: Vec<Ob> = Vec::new();
    let gap = g.px(4.0).max(1);
    // From 21 game pixels ahead of the T-rex's front: a ducking T-rex reaches 15 past it, and its
    // snout tip a few more at a fractional scale.
    let w_end = canvas_end(g, w, h, px, bg);
    let mut x = (g.rex_x + g.px(65.0)).max(0);
    let mut cur: Option<Ob> = None;
    let mut last_ink = 0;
    while x < w_end {
        if let Some((t, b)) = span(x) {
            // A column apart in height from the run so far (a bird beside a cactus) starts anew.
            if let Some(o) = cur
                && (t >= o.bot || b <= o.top)
            {
                obs.push(o);
                cur = None;
            }
            cur = Some(match cur {
                None => Ob {
                    x0: x,
                    x1: x + 1,
                    top: t,
                    bot: b,
                },
                Some(o) => Ob {
                    x0: o.x0,
                    x1: x + 1,
                    top: o.top.min(t),
                    bot: o.bot.max(b),
                },
            });
            last_ink = x;
        } else if let Some(o) = cur
            && x - last_ink > gap
        {
            obs.push(o);
            cur = None;
        }
        x += 1;
    }
    if let Some(o) = cur {
        obs.push(o);
    }
    Sense {
        bg,
        rex,
        lift,
        obs,
        runs: rows,
    }
}

// ------------------------------------------------------------------------------------------------
// The recorder

/// One recorded frame.
struct Rec {
    t_us: u64,
    sense: Sense,
    /// Speed in game pixels per 60 Hz frame, from obstacles moving between frames.
    speed: f64,
    /// Keys sent since the previous frame (store clock, what).
    keys: Vec<(u64, String)>,
    /// What the rule decided on this frame: its trigger line (canvas x) and a short line.
    rule: Option<(Option<i32>, String)>,
    thumb: Vec<u8>,
}

struct Recorder {
    geo: Geo,
    dir: std::path::PathBuf,
    frames: VecDeque<Rec>,
    keys: Vec<(u64, String)>,
    rules: VecDeque<(u64, Option<i32>, String)>,
    dumps: u32,
    /// Capture time of the first frame of this game (after the last game over).
    game_start: Option<u64>,
    /// The last frame in full (width, height, pixels): its score corner goes in each dump.
    last: Option<(i32, i32, Vec<u32>)>,
}

static REC: Mutex<Option<Recorder>> = Mutex::new(None);
static REC_RUN: AtomicBool = AtomicBool::new(false);
/// Thumbnails are the canvas at one third.
const THUMB: i32 = 3;
/// Frames kept: 2.5 s at 100 Hz.
const KEEP: usize = 250;

fn live_now() -> u64 {
    crate::screen::live().map_or(0, |l| l.now_us())
}

/// A key sent to the game (any program's), when the recorder runs.
pub fn key_event(what: &str) {
    if !REC_RUN.load(Ordering::Relaxed) {
        return;
    }
    let t = live_now();
    if let Ok(mut g) = REC.lock()
        && let Some(r) = g.as_mut()
    {
        r.keys.push((t, what.to_string()));
    }
}

/// What the rule decided on the frame captured at `t_us` (store clock).
pub fn rule_note(t_us: u64, trig: Option<i32>, line: String) {
    if !REC_RUN.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(mut g) = REC.lock()
        && let Some(r) = g.as_mut()
    {
        r.rules.push_back((t_us, trig, line));
        while r.rules.len() > 600 {
            r.rules.pop_front();
        }
    }
}

/// Starts the recorder over `geo`'s canvas when `SKYCLIMB_RUNNER_REC` names a directory. It ends
/// when `alive` says the rule is gone.
pub fn start_recorder(geo: Geo, alive: impl Fn() -> bool + Send + 'static) {
    let Some(dir) = std::env::var_os("SKYCLIMB_RUNNER_REC") else {
        return;
    };
    let Some(live) = crate::screen::live() else { return };
    if REC_RUN.swap(true, Ordering::SeqCst) {
        // One recorder at a time: a new arm takes over the geometry.
        if let Ok(mut g) = REC.lock()
            && let Some(r) = g.as_mut()
        {
            r.geo = geo;
        }
        return;
    }
    let dir = std::path::PathBuf::from(dir);
    let _ = std::fs::create_dir_all(&dir);
    let dumps = std::fs::read_dir(&dir).map(|d| d.count() as u32).unwrap_or(0);
    *REC.lock().unwrap_or_else(|p| p.into_inner()) = Some(Recorder {
        geo,
        dir,
        frames: VecDeque::new(),
        keys: Vec::new(),
        rules: VecDeque::new(),
        dumps,
        game_start: None,
        last: None,
    });
    let _ = std::thread::Builder::new().name("skyclimb-runner-rec".into()).spawn(move || {
        let c = geo.canvas;
        let rect = skyclimb_perceive::Rect::new(c[0], c[1], c[2], c[3]);
        let watch = live.watch_region(skyclimb_perceive::RegionSpec::screen(rect).with_pixels());
        let mut changes = u64::MAX;
        let mut last_new = Instant::now();
        let mut dumped = true;
        let mut gone_since: Option<Instant> = None;
        let mut over_since: Option<Instant> = None;
        let mut over_dumped = false;
        let mut seq = live.last_wake().seq;
        loop {
            if let Some(w) = live.wait(seq, Duration::from_millis(30)) {
                seq = w.seq;
            }
            if alive() {
                gone_since = None;
            } else if gone_since.is_none() {
                gone_since = Some(Instant::now());
                // The score as the rule ended.
                if let Ok(g) = REC.lock()
                    && let Some(r) = g.as_ref()
                {
                    score_corner(&r.geo, &r.last, &r.dir.join("end-score.png"));
                }
            } else if gone_since.is_some_and(|t| t.elapsed() > Duration::from_secs(3)) {
                break;
            }
            let f = watch.features();
            if let Some(f) = f
                && f.changes != changes
                && let Some(px) = &f.pixels
                && px.len() == (f.rect.w * f.rect.h) as usize
            {
                changes = f.changes;
                last_new = Instant::now();
                // The page may keep drawing after a game over (the restart button): the letters
                // for 300 ms are enough.
                if push_frame(f.capture_us, f.rect.w, f.rect.h, px) {
                    let t = *over_since.get_or_insert_with(Instant::now);
                    if !over_dumped && t.elapsed() > Duration::from_millis(300) {
                        over_dumped = true;
                        dumped = true;
                        dump();
                    }
                } else {
                    over_since = None;
                    over_dumped = false;
                    dumped = false;
                }
            } else if !dumped && last_new.elapsed() > Duration::from_millis(400) {
                // The canvas stopped changing: the game is over (or paused). Dump what led here.
                dumped = true;
                dump();
            }
        }
        if let Ok(mut g) = REC.lock() {
            *g = None;
        }
        REC_RUN.store(false, Ordering::SeqCst);
    });
}

/// Records one frame; true when it shows the game over letters.
fn push_frame(t_us: u64, w: i32, h: i32, px: &[u32]) -> bool {
    let mut g = REC.lock().unwrap_or_else(|p| p.into_inner());
    let Some(r) = g.as_mut() else { return false };
    let geo = r.geo;
    let se = sense(&geo, w, h, px, r.frames.back().map_or(0.0, |f| f.sense.lift));
    let over = game_over(&geo, &se);
    if game_over(&geo, &se) || r.frames.back().is_none_or(|f| f.t_us / 500_000 != t_us / 500_000) {
        r.last = Some((w, h, px.to_vec()));
    }
    // Speed: the nearest obstacle's left edge against the previous frame's.
    let speed = match r.frames.back() {
        Some(p) if t_us > p.t_us => {
            let dt = (t_us - p.t_us) as f64 / 1e6;
            let mv = se.obs.iter().filter_map(|o| {
                p.sense
                    .obs
                    .iter()
                    .map(|q| q.x0 - o.x0)
                    .filter(|&d| d >= 0 && d < geo.px(40.0))
                    .min()
                    .filter(|_| o.x0 > geo.front() + geo.px(10.0) && o.x1 < w - 2)
            });
            let v: Vec<f64> = mv.map(|d| geo.game(d) / dt / 60.0).collect();
            match v.first() {
                Some(&v) if p.speed > 0.0 => 0.8 * p.speed + 0.2 * v,
                Some(&v) => v,
                None => p.speed,
            }
        }
        _ => 0.0,
    };
    if r.game_start.is_none() {
        r.game_start = Some(t_us);
    }
    let keys: Vec<(u64, String)> = std::mem::take(&mut r.keys);
    // The thumbnail: per 3x3 block, the strongest contrast to the background.
    let (tw, th) = (w / THUMB, h / THUMB);
    let mut thumb = vec![0u8; (tw * th) as usize];
    for ty in 0..th {
        for tx in 0..tw {
            let mut m = 0;
            for dy in 0..THUMB {
                for dx in 0..THUMB {
                    m = m.max(diff(px[((ty * THUMB + dy) * w + tx * THUMB + dx) as usize], se.bg));
                }
            }
            thumb[(ty * tw + tx) as usize] = m.min(255) as u8;
        }
    }
    r.frames.push_back(Rec {
        t_us,
        sense: se,
        speed,
        keys,
        rule: None,
        thumb,
    });
    while r.frames.len() > KEEP {
        r.frames.pop_front();
    }
    over
}

fn dump() {
    let mut g = REC.lock().unwrap_or_else(|p| p.into_inner());
    let Some(r) = g.as_mut() else { return };
    let start = r.game_start.take();
    if r.frames.len() < 10 || r.dumps >= 60 {
        r.frames.clear();
        return;
    }
    r.dumps += 1;
    let geo = r.geo;
    let over = r.frames.back().is_some_and(|f| game_over(&geo, &f.sense));
    let dir = r.dir.join(format!("d{:02}{}", r.dumps, if over { "" } else { "-stall" }));
    let _ = std::fs::create_dir_all(&dir);
    let last = r.frames.back().map_or(0, |f| f.t_us);
    let first = last.saturating_sub(2_000_000);
    // The rule's lines, matched by capture time now (the rule may read a frame after this
    // recorder did).
    let rules: Vec<(u64, Option<i32>, String)> = r.rules.iter().cloned().collect();
    for f in r.frames.iter_mut() {
        if f.rule.is_none() {
            f.rule = rules.iter().rev().find(|x| x.0 == f.t_us).map(|x| (x.1, x.2.clone()));
        }
    }
    let frames: Vec<&Rec> = r.frames.iter().filter(|f| f.t_us >= first).collect();
    let rel = |t: u64| (t as i64 - last as i64) as f64 / 1000.0;
    let mut log = String::new();
    log.push_str(&format!(
        "canvas {:?} scale {:.3} rex_x {} foot {} tol {} | game {:.1} s | {} frames in the last 2 s\n\
         per frame: t ms before the last frame | T-rex box game px rel. its left and feet | lift | obstacles as \
         dist-from-front..end top-bottom (game px above the feet) | speed | keys | rule\n",
        geo.canvas,
        geo.s,
        geo.rex_x,
        geo.foot,
        geo.tol,
        start.map_or(0.0, |s| (last.saturating_sub(s)) as f64 / 1e6),
        frames.len()
    ));
    let low = geo.foot - geo.px(LOW);
    let mut prev_t = None;
    for (i, f) in frames.iter().enumerate() {
        let gap = prev_t.map_or(0, |p| (f.t_us - p) / 1000);
        prev_t = Some(f.t_us);
        let rex = f.sense.rex.map_or("none".to_string(), |b| {
            format!(
                "{:.0}..{:.0} up {:.0}..{:.0}",
                geo.game(b[0] - geo.rex_x),
                geo.game(b[2] - geo.rex_x),
                geo.game(low - b[3]),
                geo.game(low - b[1])
            )
        });
        let obs: Vec<String> = f
            .sense
            .obs
            .iter()
            .map(|o| {
                format!(
                    "{:.0}..{:.0} {:.0}-{:.0}",
                    geo.game(o.x0 - geo.front()),
                    geo.game(o.x1 - geo.front()),
                    geo.game(low - o.top),
                    geo.game(low - o.bot)
                )
            })
            .collect();
        let runs: Vec<String> = f
            .sense
            .runs
            .iter()
            .map(|r| format!("{:.0}-{:.0}", geo.game(low - r[1]), geo.game(low - r[0])))
            .collect();
        let keys: Vec<String> = f.keys.iter().map(|(t, k)| format!("{k}@{:.0}", rel(*t))).collect();
        log.push_str(&format!(
            "{i:3} {:7.1}{} rex [{rex}] runs [{}] lift {:.1}{} obs [{}] v {:.2} keys [{}] {}\n",
            rel(f.t_us),
            if gap > 40 { format!(" GAP {gap} ms") } else { String::new() },
            runs.join(" "),
            f.sense.lift,
            if f.sense.on_ground() { " G" } else { "" },
            obs.join(", "),
            f.speed,
            keys.join(" "),
            f.rule.as_ref().map_or(String::new(), |r| r.1.clone())
        ));
    }
    let _ = std::fs::write(dir.join("log.txt"), log);
    // Two sheets: the last 48 frames, and the last 2 s every 4th frame.
    let tail: Vec<&Rec> = frames.iter().rev().take(48).rev().copied().collect();
    let every: Vec<&Rec> = frames.iter().rev().step_by(4).take(50).rev().copied().collect();
    let base = frames.len() - tail.len();
    let _ = std::fs::write(dir.join("last48.png"), sheet(&geo, &tail, base, 4));
    score_corner(&geo, &r.last, &dir.join("score.png"));
    let _ = std::fs::write(dir.join("every4.png"), sheet(&geo, &every, 0, 5));
    r.frames.clear();
}

/// A grid of thumbnails, row by row, with overlays: the T-rex's box green, obstacles red, the
/// rule's trigger line blue, keys as squares along the top (Space down red, up pink, Down blue,
/// up cyan, a press orange).
/// Writes the canvas's top right (the scores) at full size from `last`.
fn score_corner(geo: &Geo, last: &Option<(i32, i32, Vec<u32>)>, path: &std::path::Path) {
    let Some((w, h, px)) = last else { return };
    let (x0, y1) = (w / 2, (geo.foot - geo.px(100.0)).clamp(1, *h));
    let mut b = crate::png::Bitmap::new((w - x0) as u32, y1 as u32);
    for y in 0..y1 {
        for x in x0..*w {
            let v = px[(y * w + x) as usize];
            let i = ((y as u32 * b.w + (x - x0) as u32) * 4) as usize;
            b.px[i] = v as u8;
            b.px[i + 1] = (v >> 8) as u8;
            b.px[i + 2] = (v >> 16) as u8;
            b.px[i + 3] = 255;
        }
    }
    let _ = std::fs::write(path, crate::png::encode(&b));
}

fn sheet(geo: &Geo, frames: &[&Rec], _base: usize, cols: usize) -> Vec<u8> {
    let (tw, th) = ((geo.canvas[2] / THUMB) as u32, (geo.canvas[3] / THUMB) as u32);
    let rows = frames.len().div_ceil(cols) as u32;
    let (cw, ch) = (tw + 4, th + 4);
    let mut b = crate::png::Bitmap::new(cw * cols as u32, (ch * rows).max(1));
    b.px.iter_mut().for_each(|p| *p = 0x80);
    let put = |b: &mut crate::png::Bitmap, x: u32, y: u32, rgb: (u8, u8, u8)| {
        if x < b.w && y < b.h {
            let i = ((y * b.w + x) * 4) as usize;
            b.px[i] = rgb.2;
            b.px[i + 1] = rgb.1;
            b.px[i + 2] = rgb.0;
        }
    };
    for (k, f) in frames.iter().enumerate() {
        let (ox, oy) = ((k % cols) as u32 * cw + 2, (k / cols) as u32 * ch + 2);
        for y in 0..th {
            for x in 0..tw {
                // A frame of another size (the window moved) draws blank.
                let v = f.thumb.get((y * tw + x) as usize).copied().unwrap_or(0) as u32;
                let gr = 255 - (v * 3).min(230) as u8;
                put(&mut b, ox + x, oy + y, (gr, gr, gr));
            }
        }
        let rect = |b: &mut crate::png::Bitmap, r: [i32; 4], c: (u8, u8, u8)| {
            let (x0, y0, x1, y1) = (r[0] / THUMB, r[1] / THUMB, (r[2] - 1) / THUMB, (r[3] - 1) / THUMB);
            for x in x0..=x1 {
                put(b, ox + x.max(0) as u32, oy + y0.max(0) as u32, c);
                put(b, ox + x.max(0) as u32, oy + y1.max(0) as u32, c);
            }
            for y in y0..=y1 {
                put(b, ox + x0.max(0) as u32, oy + y.max(0) as u32, c);
                put(b, ox + x1.max(0) as u32, oy + y.max(0) as u32, c);
            }
        };
        if let Some(r) = f.sense.rex {
            rect(&mut b, r, (0, 170, 0));
        }
        for o in &f.sense.obs {
            rect(&mut b, [o.x0, o.top, o.x1, o.bot], (220, 0, 0));
        }
        if let Some((Some(tx), _)) = &f.rule {
            for y in 0..th {
                put(&mut b, ox + (*tx / THUMB).max(0) as u32, oy + y, (0, 0, 255));
            }
        }
        for (i, (_, k)) in f.keys.iter().enumerate() {
            let c = match k.as_str() {
                "down space" => (255, 0, 0),
                "up space" => (255, 150, 200),
                "down down" => (0, 0, 255),
                "up down" => (0, 220, 255),
                _ => (255, 140, 0),
            };
            for y in 0..6 {
                for x in 0..6 {
                    put(&mut b, ox + 2 + i as u32 * 8 + x, oy + 2 + y, c);
                }
            }
        }
    }
    crate::png::encode(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: i32, h: i32, bg: u32) -> Vec<u32> {
        vec![bg; (w * h) as usize]
    }

    fn fill(px: &mut [u32], w: i32, r: [i32; 4], c: u32) {
        for y in r[1]..r[3] {
            for x in r[0]..r[2] {
                px[(y * w + x) as usize] = c;
            }
        }
    }

    #[test]
    fn a_frame_shows_the_t_rex_its_height_and_the_obstacles() {
        // Scale 1, dark theme: the T-rex at 60 (canvas), feet on row 145.
        let g = Geo::new([1060, 500, 1104, 547], 1.0, 25, [0, 0, 4000, 4000], [1000, 1600]);
        assert_eq!((g.rex_x, g.foot), (60, 145));
        let (w, h) = (g.canvas[2], g.canvas[3]);
        let mut px = frame(w, h, 0x202124);
        fill(&mut px, w, [0, 145, w, 147], 0x535353); // ground line
        fill(&mut px, w, [60, 98, 104, 145], 0x535353); // standing T-rex
        fill(&mut px, w, [300, 110, 317, 145], 0x535353); // a small cactus
        fill(&mut px, w, [330, 95, 355, 145], 0x535353); // a large one close behind
        fill(&mut px, w, [500, 40, 546, 60], 0x535353); // a high bird
        let s = sense(&g, w, h, &px, 0.0);
        assert_eq!(s.bg, 0x202124);
        assert!(s.on_ground(), "{s:?}");
        assert_eq!(s.obs.len(), 3, "{s:?}");
        assert_eq!((s.obs[0].x0, s.obs[0].x1), (300, 317));
        // Gaps over 4 game pixels separate obstacles.
        assert_eq!(s.obs[1].x0, 330);
        // The T-rex in the air.
        let mut px = frame(w, h, 0x202124);
        fill(&mut px, w, [0, 145, w, 147], 0x535353);
        fill(&mut px, w, [60, 58, 104, 105], 0x535353);
        let s = sense(&g, w, h, &px, 30.0);
        assert!(!s.on_ground());
        assert!((s.lift - 40.0).abs() < 0.5, "{}", s.lift);
        // High over a cactus group passing under it, and on the ground under a bird.
        fill(&mut px, w, [50, 112, 110, 145], 0x535353);
        let s = sense(&g, w, h, &px, 39.0);
        assert!((s.lift - 40.0).abs() < 0.5, "{}", s.lift);
        let mut px = frame(w, h, 0x202124);
        fill(&mut px, w, [0, 145, w, 147], 0x535353);
        fill(&mut px, w, [60, 98, 104, 145], 0x535353);
        fill(&mut px, w, [55, 30, 100, 60], 0x535353);
        assert!(sense(&g, w, h, &px, 0.0).on_ground());
    }
}
