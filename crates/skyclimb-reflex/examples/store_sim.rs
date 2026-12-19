//! Runs the worked examples against the real screen store fed with synthetic frames, in real
//! time, and prints reaction latency through both crates. Never captures the screen or sends
//! input.
//!
//! cargo run --release -p skyclimb-reflex --example store_sim -- [dino|fire|button|all] [--secs N] [--seeds N] [--ocr-ms N]

use skyclimb_reflex::perceive::sim::{CASES, StoreSimConfig, line, run_case};
use std::time::Duration;

fn arg(args: &[String], name: &str) -> Option<u64> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let which = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| "all".into());
    let cfg = StoreSimConfig {
        duration: Duration::from_secs(arg(&args, "--secs").unwrap_or(30)),
        slow_ocr_ms: arg(&args, "--ocr-ms").unwrap_or(30),
        ..StoreSimConfig::default()
    };
    let seeds = arg(&args, "--seeds").unwrap_or(1);
    let mut screen = Vec::new();
    let mut change = Vec::new();
    for name in CASES.iter().filter(|c| which == "all" || **c == which) {
        for seed in 1..=seeds {
            if let Some(r) = run_case(name, seed, &cfg) {
                println!("{}", line(name, &r));
                screen.extend(r.screen_us.iter().copied());
                change.extend(r.change_us.iter().copied());
            }
        }
    }
    let p = |v: &[u64], q: f64| skyclimb_reflex::sim::ms(skyclimb_reflex::sim::percentile(v, q));
    println!(
        "all: screen->input p50 {} p90 {} max {} ms; change->input p50 {} p90 {} ms; {} reactions",
        p(&screen, 0.5),
        p(&screen, 0.9),
        p(&screen, 1.0),
        p(&change, 0.5),
        p(&change, 0.9),
        screen.len()
    );
}
