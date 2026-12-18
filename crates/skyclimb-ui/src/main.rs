//! skyclimb-ui: offscreen renders and a demo of the settings window.

#![deny(unsafe_code)]

use std::path::PathBuf;
use std::time::Duration;

use skyclimb_ui::{FakeHost, OpenOpts, Settings, Show, sys, window};

const USAGE: &str = "\
skyclimb-ui: the skyclimb settings window

USAGE
  skyclimb-ui shots <dir>       render every section and widget state to PNG, dark and light,
                                at 100% and 150% (offscreen; nothing is shown)
  skyclimb-ui demo              open the window with a fake host (no microphone, no sound,
                                settings kept in memory only); on the monitor at x=2560 if
                                there is one
  skyclimb-ui demo --measure    open it without focus, measure memory and idle CPU, close it";

fn mb(b: usize) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}

fn mem_line(what: &str) {
    if let Some((ws, private)) = sys::mem() {
        println!("{what:<34} working set {:>8}   private {:>8}", mb(ws), mb(private));
    }
}

fn demo(measure: bool) -> Result<(), String> {
    let mut o = OpenOpts::new(Settings::default(), Box::new(FakeHost::default()));
    if window::monitor_at(2560 + 200, 200) {
        o.at = Some((2560 + 120, 120));
    }
    o.on_change = Box::new(|s, f| {
        let keys: Vec<&str> = f.iter().map(|x| x.key()).collect();
        println!("changed: {} (approvals {})", keys.join(", "), s.approvals.as_str());
    });
    if !measure {
        return window::run(o);
    }
    // Measure: open without taking focus, let it paint, sit idle, close.
    o.show = Show::NoActivate;
    o.exclude_from_capture = true;
    mem_line("before open");
    sys::trim();
    std::thread::sleep(Duration::from_millis(300));
    mem_line("before open, after trimming");
    let handle = window::open(o)?;
    let h2 = handle.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        let a = (sys::mem(), sys::cpu_ms());
        std::thread::sleep(Duration::from_millis(5000));
        let b = (sys::mem(), sys::cpu_ms());
        let _ = tx.send((a, b));
        h2.close();
    });
    // Pump until the window is gone.
    skyclimb_ui::window::pump_until_closed(&handle);
    let _ = t.join();
    if let Ok(((Some(m1), Some(c1)), (Some(_), Some(c2)))) = rx.recv() {
        println!("{:<34} working set {:>8}   private {:>8}", "open, painted", mb(m1.0), mb(m1.1));
        println!("idle CPU over 5 s with the window open: {} ms", c2.saturating_sub(c1));
    }
    mem_line("closed");
    sys::trim();
    std::thread::sleep(Duration::from_millis(300));
    mem_line("closed, after trimming");
    Ok(())
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("shots") => {
            let dir = PathBuf::from(args.get(1).ok_or("usage: skyclimb-ui shots <dir>")?);
            let names = skyclimb_ui::shots::render_all(&dir)?;
            println!("{} images in {}", names.len(), dir.display());
            Ok(())
        }
        Some("demo") => demo(args.iter().any(|a| a == "--measure")),
        _ => {
            println!("{USAGE}");
            Ok(())
        }
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("skyclimb-ui: {e}");
        std::process::exit(1);
    }
}
