//! skyclimb-perceive: benchmarks and offline checks for the live screen store.
//!
//! ```text
//! skyclimb-perceive bench [--detector] [--uia]   synthetic sequences, timings, tokens, memory, threads
//! skyclimb-perceive scene                        prints the scenes and deltas of the synthetic sequences
//! skyclimb-perceive selftest                     short capture self-test on a window of its own (x >= 2560)
//! skyclimb-perceive torture [--partial] [--gdi] [--overlap] [--odd] [--secs N]
//!                                                capture torture test: a moving scene of its own (x >= 2560)
//! skyclimb-perceive models status|fetch|import <file>
//! ```
//!
//! Benchmarks and scenes use synthetic frames only. The self-test captures nothing but the small
//! window it creates, for under 10 s, and never saves or prints pixels.

mod torture;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use skyclimb_perceive::feed::{FeedEvent, UiaElement, UiaWindow};
use skyclimb_perceive::frame::Update;
use skyclimb_perceive::ocr::{FakeOcr, TextReader, WinOcr};
use skyclimb_perceive::perceive::Perceiver;
use skyclimb_perceive::query::{Pred, Region, WatchSpec};
use skyclimb_perceive::store::{Store, Target};
use skyclimb_perceive::{Rect, Settings, models, synth, sysinfo};

fn main() {
    // SAFETY: process-wide DPI awareness, set before any window or capture.
    unsafe {
        let _ =
            windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("bench") => bench(&args[1..]),
        Some("scene") => scenes(),
        Some("selftest") => selftest(),
        Some("torture") => torture::run(&args[1..]),
        Some("models") => models_cmd(&args[1..]),
        _ => Err(
            "usage: skyclimb-perceive bench [--detector] [--uia] | scene | selftest | torture [--partial] [--gdi] [--overlap] [--odd] [--secs N] | models status|fetch|import <file>"
                .into(),
        ),
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn mb(b: u64) -> f64 {
    b as f64 / 1_048_576.0
}

fn models_cmd(a: &[String]) -> Result<(), String> {
    match a.first().map(String::as_str) {
        Some("fetch") => {
            println!(
                "fetching {} ({:.1} MB) from {}",
                models::FP32.file,
                mb(models::FP32.size),
                models::FP32.url
            );
            let p = models::fetch()?;
            println!("ok: {} (sha256 {})", p.display(), models::FP32.sha256);
            Ok(())
        }
        Some("import") => {
            let src = a.get(1).ok_or("models import <file>")?;
            let p = models::import(std::path::Path::new(src))?;
            println!("ok: {} (sha256 {})", p.display(), models::INT8.sha256);
            Ok(())
        }
        _ => {
            println!("dir: {}", models::dir().display());
            for p in [&models::INT8, &models::FP32] {
                let path = models::dir().join(p.file);
                let st = if !path.is_file() {
                    "missing".to_string()
                } else {
                    match models::verify(&path, p) {
                        Ok(()) => "ok".into(),
                        Err(e) => e,
                    }
                };
                println!("{}: {st} ({})", p.file, p.note);
            }
            #[cfg(feature = "detector")]
            println!("onnx runtime: {}", skyclimb_perceive::detector::runtime_version());
            Ok(())
        }
    }
}

fn app_window(n: u32, title: &str, app: &str) -> UiaWindow {
    UiaWindow {
        n,
        hwnd: n as isize,
        pid: 100 + n,
        title: title.into(),
        app: app.into(),
        rect: Rect::new(0, 0, synth::W, synth::H),
        own: false,
        z: 0,
        minimized: false,
    }
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    if v.is_empty() { 0.0 } else { v[v.len() / 2] }
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    if v.is_empty() {
        0.0
    } else {
        v[((v.len() - 1) as f64 * p).round() as usize]
    }
}

fn stats(name: &str, v: &mut [f64], target: f64) {
    let (m, p9, mx) = (median(v), pct(v, 0.9), pct(v, 1.0));
    println!(
        "{name:<34} median {m:7.2} ms  p90 {p9:7.2}  max {mx:7.2}  (n={}, target < {target} ms: {})",
        v.len(),
        if p9 < target { "met" } else { "MISSED" }
    );
}

/// The UIA elements the synthetic app would have if it were a UIA app (for `--uia`).
fn app_uia() -> Vec<UiaElement> {
    let mut v = Vec::new();
    let mut add = |r: u64, role: &str, name: &str, value: Option<&str>, rect: Rect| {
        v.push(UiaElement {
            r,
            role: role.into(),
            name: name.into(),
            value: value.map(str::to_string),
            rect,
            enabled: true,
            ..UiaElement::default()
        });
    };
    add(1, "edit", "Location", Some("Mumbai office"), synth::FIELD);
    add(2, "checkbox", "Allow editing", None, synth::CHECK);
    add(3, "button", "Copy link", None, Rect::new(1300, 520, 110, 34));
    add(4, "button", "Share", None, Rect::new(1430, 520, 110, 34));
    add(5, "button", "Cancel", None, Rect::new(1560, 520, 110, 34));
    v
}

fn new_perceiver(ocr: Box<dyn TextReader + Send>, settings: Settings) -> Perceiver {
    let mut p = Perceiver::new(Store::new(settings));
    p.set_ocr(Some(ocr));
    p
}

fn bench(a: &[String]) -> Result<(), String> {
    let with_det = a.iter().any(|x| x == "--detector");
    let uia = a.iter().any(|x| x == "--uia");
    println!("threads at start: {}", sysinfo::threads());
    let m0 = sysinfo::mem();
    // Synthetic frames first, so their memory is not counted as the store's.
    let typing = synth::typing(" 2nd floor, desk 14");
    let scroll = synth::scrolling(15);
    let toggle = synth::toggle();
    let game = synth::gaming(25);
    let (app0, _) = synth::app(&synth::App::default());
    let m_frames = sysinfo::mem();
    println!(
        "synthetic frames held by the bench: {:.1} MB (not part of the store)",
        mb(m_frames.working_set.saturating_sub(m0.working_set))
    );

    let ocr = WinOcr::new()?;
    println!("ocr language: {}", ocr.lang);
    let settings = Settings {
        detector: with_det,
        ..Settings::default()
    };
    let mut p = new_perceiver(Box::new(ocr), settings.clone());
    p.feed(FeedEvent::Windows(vec![app_window(
        1,
        "Contoso Files - Shared Documents",
        "explorer.exe",
    )]));
    p.feed(FeedEvent::Foreground(1));
    if uia {
        p.feed(FeedEvent::Elements {
            win: 1,
            elements: app_uia(),
            complete: true,
        });
    }

    // First look (OCR of the whole frame, boxes). Warm once, then measure fresh looks.
    p.look(0, (0, 0), &app0);
    let mut fl = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        p.look(0, (0, 0), &app0);
        fl.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let first = p.store.scene(Target::Foreground, 0);
    let full = p.store.scene(Target::Foreground, usize::MAX);
    stats("first look, app 1920x1080", &mut fl, 120.0);
    println!(
        "  scene: {} tokens (budget 1100, truncated {}), unbounded {} tokens, {} pixel elements",
        first.tokens,
        first.truncated,
        full.tokens,
        p.store.elements().count()
    );
    let st = p.stats.clone();
    println!(
        "  per look: ocr {:.1} ms, classic {:.1} ms",
        st.ocr_us as f64 / 1000.0 / st.ocr_calls.max(1) as f64,
        st.classic_us as f64 / 1000.0 / 6.0
    );

    // Typing.
    let mut since = p.store.scene(Target::Foreground, 0).seq;
    let mut ty = Vec::new();
    let mut toks = Vec::new();
    p.look(0, (0, 0), &typing[0].frame);
    since = p.store.delta(since, 0).seq;
    for s in &typing[1..] {
        let t = Instant::now();
        p.update(0, (0, 0), &s.frame, &s.update);
        ty.push(t.elapsed().as_secs_f64() * 1000.0);
        let d = p.store.delta(since, 0);
        toks.push(d.tokens as f64);
        since = d.seq;
    }
    stats("typing, one character", &mut ty, 5.0);
    println!(
        "  delta tokens per keystroke: median {:.0}, max {:.0}",
        median(&mut toks.clone()),
        pct(&mut toks, 1.0)
    );
    let last = p.store.scene(Target::Foreground, usize::MAX);
    let field_line = last.text.lines().find(|l| l.contains("Mumbai")).unwrap_or("").to_string();
    println!("  field now: {field_line}");

    // Scroll.
    p.look(0, (0, 0), &scroll[0].frame);
    since = p.store.scene(Target::Foreground, 0).seq;
    let mut sc = Vec::new();
    let mut stoks = Vec::new();
    for s in &scroll[1..] {
        let t = Instant::now();
        p.update(0, (0, 0), &s.frame, &s.update);
        sc.push(t.elapsed().as_secs_f64() * 1000.0);
        let d = p.store.delta(since, 0);
        stoks.push(d.tokens as f64);
        since = d.seq;
    }
    stats("scroll one row (move rect)", &mut sc, 35.0);
    println!("  delta tokens per scroll: median {:.0}", median(&mut stoks));
    // The same scroll without move rects (GDI fallback: tile diff, everything re-read).
    let mut sc2 = Vec::new();
    p.look(0, (0, 0), &scroll[0].frame);
    for w in scroll.windows(2) {
        let dirty = skyclimb_perceive::frame::tile_diff(&w[0].frame, &w[1].frame, 32);
        let u = skyclimb_perceive::capture::scrolls(&w[0].frame, &w[1].frame, dirty);
        let t = Instant::now();
        p.update(0, (0, 0), &w[1].frame, &u);
        sc2.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    stats("scroll one row (tile diff + scroll find)", &mut sc2, 35.0);

    // Toggle.
    p.look(0, (0, 0), &toggle[0].frame);
    since = p.store.scene(Target::Foreground, 0).seq;
    let t = Instant::now();
    p.update(0, (0, 0), &toggle[1].frame, &toggle[1].update);
    let tg = t.elapsed().as_secs_f64() * 1000.0;
    let d = p.store.delta(since, 0);
    println!(
        "checkbox toggle                    {tg:7.2} ms, delta {} tokens: {}",
        d.tokens,
        one_line(&d.text)
    );

    // Game.
    let mut g = new_perceiver(Box::new(WinOcr::new()?), settings.clone());
    g.feed(FeedEvent::Windows(vec![app_window(1, "Coin Run - Play online", "chrome.exe")]));
    g.feed(FeedEvent::Foreground(1));
    g.feed(FeedEvent::Canvas {
        win: 1,
        rect: Some(synth::GAME_CANVAS),
    });
    let t = Instant::now();
    g.look(0, (0, 0), &game[0].0.frame);
    let gl = t.elapsed().as_secs_f64() * 1000.0;
    let gs = g.store.scene(Target::Foreground, 0);
    println!("first look, game                   {gl:7.2} ms, scene {} tokens", gs.tokens);
    let player = g.watch(WatchSpec {
        region: Region::Rect(Rect::new(560, 700, 200, 300)),
        pred: Pred::SpriteEnters(Some("red".into())),
    });
    let mut since = gs.seq;
    let mut gt = Vec::new();
    let mut rects = Vec::new();
    let mut gtoks = Vec::new();
    for (s, _) in &game[1..] {
        rects.push(s.update.dirty.len() as f64);
        let t = Instant::now();
        g.update(0, (0, 0), &s.frame, &s.update);
        gt.push(t.elapsed().as_secs_f64() * 1000.0);
        let d = g.store.delta(since, 0);
        gtoks.push(d.tokens as f64);
        since = d.seq;
    }
    stats(
        &format!("game frame (~{:.0} changed regions)", median(&mut rects.clone())),
        &mut gt,
        17.0,
    );
    println!(
        "  delta tokens per frame: median {:.0}; watch 'red sprite enters' fired {} times",
        median(&mut gtoks),
        player.state().fired
    );

    // Idle: the analysis side does nothing without a change.
    let c0 = sysinfo::cpu_us();
    let t = Instant::now();
    let empty = Update::default();
    while t.elapsed() < Duration::from_secs(2) {
        p.update(0, (0, 0), &app0, &empty);
        std::thread::sleep(Duration::from_millis(100));
    }
    let idle = (sysinfo::cpu_us() - c0) as f64 / 1000.0;
    println!("idle, 2 s with empty updates at 10 Hz: {idle:.2} ms CPU (capture idle is measured by `selftest`)");

    let m1 = sysinfo::mem();
    println!(
        "memory added without detector: working set {:.1} MB, private {:.1} MB (peak working set {:.1} MB total)",
        mb(m1.working_set.saturating_sub(m_frames.working_set)),
        mb(m1.private.saturating_sub(m_frames.private)),
        mb(m1.peak_working_set)
    );

    if with_det {
        let t = Instant::now();
        let det = skyclimb_perceive::load_detector(4)?;
        let load = t.elapsed().as_secs_f64() * 1000.0;
        p.set_detector(Some(det));
        let m2 = sysinfo::mem();
        let mut dt = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            p.look(0, (0, 0), &app0);
            dt.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let m3 = sysinfo::mem();
        let icons = p.store.elements().filter(|e| e.src == skyclimb_perceive::store::Src::Det).count();
        println!(
            "detector: {} loaded in {load:.0} ms",
            models::best().map(|p| p.display().to_string()).unwrap_or_default()
        );
        stats("first look with detector", &mut dt, 400.0);
        println!(
            "  detector runs {} total {:.0} ms ({:.0} ms each), {} icon elements from it",
            p.stats.det_runs,
            p.stats.det_us as f64 / 1000.0,
            p.stats.det_us as f64 / 1000.0 / p.stats.det_runs.max(1) as f64,
            icons
        );
        println!(
            "memory added with detector: working set {:.1} MB after load, {:.1} MB after runs; private {:.1} MB",
            mb(m2.working_set.saturating_sub(m_frames.working_set)),
            mb(m3.working_set.saturating_sub(m_frames.working_set)),
            mb(m3.private.saturating_sub(m_frames.private))
        );
    }
    println!(
        "threads at end: {} (the bench runs analysis on its main thread)",
        sysinfo::threads()
    );
    Ok(())
}

fn one_line(s: &str) -> String {
    s.lines()
        .filter(|l| !l.starts_with("<") && !l.starts_with("</"))
        .collect::<Vec<_>>()
        .join(" | ")
}

fn scenes() -> Result<(), String> {
    let ocr = WinOcr::new()?;
    let mut p = new_perceiver(Box::new(ocr), Settings::default());
    p.feed(FeedEvent::Windows(vec![app_window(
        1,
        "Contoso Files - Shared Documents",
        "explorer.exe",
    )]));
    p.feed(FeedEvent::Foreground(1));
    p.feed(FeedEvent::Elements {
        win: 1,
        elements: app_uia(),
        complete: true,
    });
    let typing = synth::typing(" 2nd f");
    p.look(0, (0, 0), &typing[0].frame);
    let s = p.store.scene(Target::Foreground, 0);
    println!(
        "== first look, app (Windows OCR, UIA for five controls), {} tokens\n{}",
        s.tokens, s.text
    );
    let mut since = s.seq;
    for st in &typing[1..] {
        p.update(0, (0, 0), &st.frame, &st.update);
    }
    // In a UIA app the engine feeds the new value; here only pixels change, so OCR has it.
    let d = p.store.delta(since, 0);
    println!(
        "== delta after typing \" 2nd f\" (pixel-only field), {} tokens\n{}",
        d.tokens, d.text
    );
    since = d.seq;
    let scroll = synth::scrolling(1);
    p.update(0, (0, 0), &scroll[1].frame, &scroll[1].update);
    let d = p.store.delta(since, 0);
    println!("== delta after scrolling one row, {} tokens\n{}", d.tokens, d.text);

    let mut g = new_perceiver(Box::new(WinOcr::new()?), Settings::default());
    g.feed(FeedEvent::Windows(vec![app_window(1, "Coin Run - Play online", "chrome.exe")]));
    g.feed(FeedEvent::Foreground(1));
    g.feed(FeedEvent::Canvas {
        win: 1,
        rect: Some(synth::GAME_CANVAS),
    });
    let game = synth::gaming(10);
    g.look(0, (0, 0), &game[0].0.frame);
    let s = g.store.scene(Target::Foreground, 0);
    println!("== first look, game, {} tokens\n{}", s.tokens, s.text);
    for (st, _) in &game[1..] {
        g.update(0, (0, 0), &st.frame, &st.update);
    }
    let d = g.store.delta(s.seq, 0);
    println!("== game delta over 10 frames, {} tokens\n{}", d.tokens, d.text);
    let _ = FakeOcr::default();
    Ok(())
}

// ---- Capture self-test: one small window of our own, on the second display, under 10 s.

mod selfwin {
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, EndPaint, FillRect, GetStockObject, HBRUSH, InvalidateRect, PAINTSTRUCT, SetBkMode, TRANSPARENT, TextOutW, WHITE_BRUSH,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    pub static TEXT: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

    extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: standard window procedure.
        unsafe {
            if m == WM_PAINT {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                let mut r = RECT::default();
                let _ = GetClientRect(h, &mut r);
                FillRect(dc, &r, HBRUSH(GetStockObject(WHITE_BRUSH).0));
                SetBkMode(dc, TRANSPARENT);
                let t: Vec<u16> = TEXT.lock().map(|t| t.clone()).unwrap_or_default().encode_utf16().collect();
                let _ = TextOutW(dc, 16, 40, &t);
                let _ = EndPaint(h, &ps);
                return LRESULT(0);
            }
            DefWindowProcW(h, m, wp, lp)
        }
    }

    pub fn create(x: i32, y: i32, w: i32, h: i32) -> HWND {
        // SAFETY: a plain topmost tool window that never takes focus.
        unsafe {
            let inst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: inst.into(),
                lpszClassName: w!("SkyclimbPerceiveSelfTest"),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassW(&wc);
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                w!("SkyclimbPerceiveSelfTest"),
                w!("skyclimb-perceive self-test"),
                WS_POPUP | WS_VISIBLE | WS_BORDER,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(inst.into()),
                None,
            )
            .unwrap_or_default()
        }
    }

    pub fn set(h: HWND, t: &str) {
        if let Ok(mut s) = TEXT.lock() {
            *s = t.to_string();
        }
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(Some(h), None, true);
        }
    }

    /// Pumps messages for `d`.
    pub fn pump(d: std::time::Duration) {
        let end = std::time::Instant::now() + d;
        // SAFETY: message loop of this thread.
        unsafe {
            let mut msg = MSG::default();
            while std::time::Instant::now() < end {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    pub fn destroy(h: HWND) {
        // SAFETY: our own window.
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

fn selftest() -> Result<(), String> {
    let outs = skyclimb_perceive::capture::outputs();
    for o in &outs {
        println!(
            "output {}.{} {} on \"{}\" at {:?} rotation {}",
            o.adapter, o.output, o.device, o.adapter_name, o.rect, o.rotation
        );
    }
    let second = outs
        .iter()
        .find(|o| o.rect.x >= 2560)
        .ok_or("no display at x >= 2560: self-test skipped")?;
    let (w, h) = (420, 120);
    let x = second.rect.right() - w - 24;
    let y = second.rect.y + 24;
    let win = Rect::new(x, y, w, h);
    println!("self-test window at {win:?} for about 6 s");
    let started = Instant::now();
    let hwnd = selfwin::create(x, y, w, h);
    selfwin::set(hwnd, "Self test ready");
    selfwin::pump(Duration::from_millis(300));

    let st = Settings {
        detector: false,
        ..Settings::default()
    };
    let mut p = Perceiver::new(Store::new(st));
    p.set_ocr(Some(Box::new(WinOcr::new()?)));
    p.feed(FeedEvent::Windows(vec![UiaWindow {
        n: 1,
        hwnd: 1,
        pid: std::process::id(),
        title: "skyclimb-perceive self-test".into(),
        app: "skyclimb-perceive.exe".into(),
        rect: win,
        own: false,
        z: 0,
        minimized: false,
    }]));
    let watch = p.watch(WatchSpec {
        region: Region::Rect(win),
        pred: Pred::TextAppears("ready 5".into()),
    });
    let p = Arc::new(Mutex::new(p));
    let threads_before = sysinfo::threads();
    let svc = skyclimb_perceive::service::Service::start(
        p.clone(),
        skyclimb_perceive::service::Options {
            limit: Some(win),
            ..Default::default()
        },
    );
    selfwin::pump(Duration::from_millis(600));
    // "Typing": the text changes five times.
    for i in 1..=5 {
        selfwin::set(hwnd, &format!("Self test ready {i}"));
        selfwin::pump(Duration::from_millis(300));
    }
    selfwin::pump(Duration::from_millis(300));
    let c = svc.counters.clone();
    let frames_busy = c.frames.load(std::sync::atomic::Ordering::Relaxed);
    // Idle: nothing changes for 2 s.
    let cpu0 = sysinfo::cpu_us();
    let f0 = c.frames.load(std::sync::atomic::Ordering::Relaxed);
    selfwin::pump(Duration::from_secs(2));
    let cpu_idle = (sysinfo::cpu_us() - cpu0) as f64 / 1000.0;
    let f1 = c.frames.load(std::sync::atomic::Ordering::Relaxed);
    let threads_running = sysinfo::threads();
    let gdi = c.gdi.load(std::sync::atomic::Ordering::Relaxed);
    svc.stop();
    selfwin::destroy(hwnd);
    let pp = p.lock().map_err(|e| e.to_string())?;
    let matched = pp.store.elements().any(|e| e.text.contains("Self test ready 5"));
    println!("capture path: {}", if gdi { "GDI fallback" } else { "DXGI duplication" });
    println!(
        "frames with changes in our window: {frames_busy}; copy {:.2} ms/frame, analysis {:.2} ms/frame",
        c.copy_us.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1000.0 / frames_busy.max(1) as f64,
        c.analyse_us.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1000.0 / frames_busy.max(1) as f64
    );
    println!(
        "idle 2 s: {} frames analysed, {cpu_idle:.1} ms CPU for the whole process ({:.2}% of one core); idle waits {}, pointer-only {}, lost {}",
        f1 - f0,
        cpu_idle / 20.0,
        c.idle_waits.load(std::sync::atomic::Ordering::Relaxed),
        c.pointer_only.load(std::sync::atomic::Ordering::Relaxed),
        c.lost.load(std::sync::atomic::Ordering::Relaxed)
    );
    println!(
        "OCR read the last text drawn: {matched}; watch fired {} time(s)",
        watch.state().fired
    );
    println!("threads: {threads_before} before the service, {threads_running} while it ran (one capture thread per output in use)");
    println!(
        "self-test took {:.1} s; no pixels were saved or printed",
        started.elapsed().as_secs_f64()
    );
    Ok(())
}
