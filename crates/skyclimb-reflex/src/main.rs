//! `skyclimb-reflex`: check a program, print the worked examples, run them in the simulator, or
//! measure the runtime thread. Never captures the screen or sends input.

use skyclimb_reflex::examples::{self, Report};
use skyclimb_reflex::sim::{self, SimConfig};
use std::io::Read;

const USAGE: &str = "skyclimb-reflex: reflex programs, offline

  check PROGRAM|-        parse a program (- reads stdin) and print its rules or the error
  examples               print the worked examples
  sim [NAME|all] [--seeds N] [--tick-only] [--hz N] [--delay MS] [--extra MS]
                         run examples in the simulator and print reaction latency and success
  bench [--n N]          wall-clock latency of the runtime thread (synthetic feed, no input)";

fn arg<T: std::str::FromStr>(args: &[String], name: &str) -> Option<T> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("check") => {
            let src = match args.get(1).map(|s| s.as_str()) {
                Some("-") | None => {
                    let mut s = String::new();
                    let _ = std::io::stdin().read_to_string(&mut s);
                    s
                }
                Some(p) => p.to_string(),
            };
            match skyclimb_reflex::lang::parse(&src) {
                Ok(p) => {
                    println!(
                        "ok: {} rule(s), {} variable(s){}",
                        p.rules.len(),
                        p.slots.len(),
                        p.header.name.as_ref().map(|n| format!(", name {n}")).unwrap_or_default()
                    );
                    for (i, r) in p.rules.iter().enumerate() {
                        println!("  rule {}: {}", i + 1, r.src);
                    }
                }
                Err(e) => {
                    println!("error: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some("examples") => {
            for e in examples::all() {
                println!("## {} ({})\n{}\n\n{}\n", e.title, e.name, e.why, e.program);
            }
        }
        Some("sim") => {
            let which = args
                .get(1)
                .filter(|a| !a.starts_with("--"))
                .cloned()
                .unwrap_or_else(|| "all".into());
            let seeds: u64 = arg(&args, "--seeds").unwrap_or(20);
            let cfg = SimConfig {
                tick_hz: arg(&args, "--hz").unwrap_or(60),
                event_wake: !args.iter().any(|a| a == "--tick-only"),
                sensor_delay_us: arg::<f64>(&args, "--delay").map(|m| (m * 1000.0) as u64),
                extra_delay_us: arg::<f64>(&args, "--extra").map(|m| (m * 1000.0) as u64).unwrap_or(0),
                ..SimConfig::default()
            };
            println!(
                "simulated: tick {} Hz, event wake {}, injection {} us, extra delay {} ms, {} seed(s)",
                cfg.tick_hz,
                if cfg.event_wake { "on" } else { "off" },
                cfg.inject_us,
                cfg.extra_delay_us / 1000,
                seeds
            );
            println!("{}", Report::header());
            let mut all_lat = Vec::new();
            let mut evals = Vec::new();
            for e in examples::all().iter().filter(|e| which == "all" || e.name == which) {
                let r = examples::evaluate(e, seeds, &cfg);
                println!("{}", r.row());
                all_lat.extend(r.latencies_us.iter().copied());
                evals.extend(r.eval_ns.iter().copied());
            }
            println!(
                "all reactions: p50 {} ms, p90 {} ms, max {} ms over {} reactions; evaluation cost p50 {} us, p99 {} us (real CPU)",
                sim::ms(sim::percentile(&all_lat, 0.5)),
                sim::ms(sim::percentile(&all_lat, 0.9)),
                sim::ms(all_lat.iter().max().copied()),
                all_lat.len(),
                sim::percentile(&evals, 0.5)
                    .map(|n| format!("{:.1}", n as f64 / 1e3))
                    .unwrap_or("-".into()),
                sim::percentile(&evals, 0.99)
                    .map(|n| format!("{:.1}", n as f64 / 1e3))
                    .unwrap_or("-".into()),
            );
        }
        Some("bench") => {
            let n: usize = arg(&args, "--n").unwrap_or(200);
            for (poke, label) in [(true, "event wake (feed pokes)"), (false, "tick only, 60 Hz")] {
                let v = skyclimb_reflex::bench::thread_latency(n, poke, 60);
                println!(
                    "{label}: {} of {n} answered; p50 {} us, p90 {} us, max {} us",
                    v.len(),
                    sim::percentile(&v, 0.5).unwrap_or(0),
                    sim::percentile(&v, 0.9).unwrap_or(0),
                    v.iter().max().copied().unwrap_or(0)
                );
            }
        }
        _ => {
            println!("{USAGE}");
        }
    }
}
