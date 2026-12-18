//! `bench`: launch each target fresh, read it N times per strategy, diff consecutive reads, close it.

use std::time::{Duration, Instant};

use crate::apps::{self, Scratch, Target};
use crate::diff;
use crate::log::{RunLog, V};
use crate::mutate;
use crate::outline;
use crate::session::RefTable;
use crate::sys::uia::{Limits, RunError, Strategy, Worker};
use crate::sys::win32;

pub struct BenchOpts {
    pub n: usize,
    pub strategies: Vec<Strategy>,
    pub only: Vec<String>,
    pub limits: Limits,
    pub job_timeout: Duration,
}

#[derive(Default)]
struct Row {
    app: String,
    strategy: &'static str,
    nodes: usize,
    lines: usize,
    bytes: usize,
    uia_calls: u32,
    cold_ms: Option<f64>,
    warm_ms: Vec<f64>,
    render_ms: Vec<f64>,
    diff_ms: Vec<f64>,
    failures: u32,
    timeouts: u32,
    truncated: u32,
    nodes_min: usize,
    nodes_max: usize,
    diffs_nonempty: u32,
    max_changed_lines: usize,
    min_rid_match: Option<f64>,
    dup_keys: usize,
}

pub fn pct(v: &[f64], p: f64) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let idx = ((p / 100.0) * s.len() as f64).ceil() as usize;
    Some(s[idx.clamp(1, s.len()) - 1])
}

fn f(x: Option<f64>) -> String {
    match x {
        Some(v) if v >= 100.0 => format!("{v:.0}"),
        Some(v) => format!("{v:.1}"),
        None => "-".into(),
    }
}

pub fn run(opts: &BenchOpts, log: &mut RunLog) -> Result<(), String> {
    let mut worker = Worker::spawn(2000, 5000)?;
    let mut rows: Vec<Row> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    for target in apps::targets() {
        let target: Target = match target {
            Ok(t) => t,
            Err((key, why)) => {
                if opts.only.is_empty() || opts.only.contains(&key) {
                    println!("[skip] {key}: {why}");
                    notes.push(format!("{key}: skipped, {why}"));
                    log.record(&[("op", V::S("skip")), ("app", V::S(&key)), ("reason", V::S(&why))]);
                }
                continue;
            }
        };
        if !opts.only.is_empty() && !opts.only.iter().any(|k| k == target.key) {
            continue;
        }
        println!("[launch] {} ...", target.label);
        // Notepad restores the previous session into a new window; open a scratch file so the selected tab is ours.
        let scratch = if target.key == "notepad" {
            Some(Scratch::create("bench").map_err(|e| e.to_string())?)
        } else {
            None
        };
        let target = match &scratch {
            Some(s) => target.with_scratch(s),
            None => target,
        };
        let launched = match apps::launch(&target) {
            Ok(l) => l,
            Err(why) => {
                if let Some(s) = &scratch {
                    s.remove();
                }
                println!("[skip] {}: {why}", target.label);
                notes.push(format!("{}: skipped, {why}", target.label));
                log.record(&[("op", V::S("skip")), ("app", V::S(target.key)), ("reason", V::S(&why))]);
                continue;
            }
        };
        println!(
            "  window 0x{:x} pid {} {} class {} after {} ms; settling {} ms",
            launched.hwnd,
            launched.pid,
            launched.process,
            launched.class,
            launched.window_wait.as_millis(),
            target.settle.as_millis()
        );
        log.record(&[
            ("op", V::S("launch")),
            ("app", V::S(target.key)),
            ("window_wait_us", V::U(launched.window_wait.as_micros() as u64)),
            ("process", V::S(&launched.process)),
            ("class", V::S(&launched.class)),
            ("settle_us", V::U(target.settle.as_micros() as u64)),
        ]);
        std::thread::sleep(target.settle);

        let fg_at_start = win32::foreground() == launched.hwnd;
        for &strategy in &opts.strategies {
            let mut row = Row {
                app: target.key.to_string(),
                strategy: strategy.name(),
                nodes_min: usize::MAX,
                ..Default::default()
            };
            let mut prev: Option<Vec<diff::RefLine>> = None;
            let mut refs_table = RefTable::default();
            let mut consecutive_timeouts = 0;
            for i in 0..opts.n {
                let h = launched.hwnd;
                let limits = opts.limits;
                let t0 = Instant::now();
                let res = worker.run(opts.job_timeout, move |u| u.acquire(h, strategy, limits));
                let wall_us = t0.elapsed().as_micros() as u64;
                let acq = match res {
                    Err(RunError::Timeout | RunError::WorkerGone | RunError::Stopped) => {
                        row.timeouts += 1;
                        consecutive_timeouts += 1;
                        log.record(&[
                            ("op", V::S("read")),
                            ("app", V::S(target.key)),
                            ("strategy", V::S(strategy.name())),
                            ("iter", V::U(i as u64)),
                            ("ok", V::B(false)),
                            ("error", V::S("job timeout; worker replaced")),
                            ("wall_us", V::U(wall_us)),
                        ]);
                        worker = Worker::spawn(2000, 5000)?;
                        prev = None;
                        refs_table = RefTable::default();
                        if consecutive_timeouts >= 3 {
                            notes.push(format!(
                                "{} {}: 3 consecutive job timeouts, strategy abandoned",
                                target.key,
                                strategy.name()
                            ));
                            break;
                        }
                        continue;
                    }
                    Ok(Err(e)) => {
                        row.failures += 1;
                        log.record(&[
                            ("op", V::S("read")),
                            ("app", V::S(target.key)),
                            ("strategy", V::S(strategy.name())),
                            ("iter", V::U(i as u64)),
                            ("ok", V::B(false)),
                            ("error", V::S(&e)),
                            ("wall_us", V::U(wall_us)),
                        ]);
                        if i == 0 {
                            notes.push(format!("{} {}: first read failed: {e}", target.key, strategy.name()));
                        }
                        continue;
                    }
                    Ok(Ok(a)) => a,
                };
                consecutive_timeouts = 0;
                let tr = Instant::now();
                let lines = outline::lines(&acq.nodes);
                let (refs, stats) = refs_table.assign(&lines, !acq.partial);
                let text = outline::render_refs(&lines, &refs);
                let render_us = tr.elapsed().as_micros() as u64;

                let mut diff_us = None;
                let mut diff_fields: Option<diff::Diff> = None;
                let td = Instant::now();
                let cur = crate::session::ref_lines(&lines, &refs);
                if let Some(p) = &prev {
                    let d = diff::diff(p, &cur, !acq.partial);
                    diff_us = Some(td.elapsed().as_micros() as u64);
                    diff_fields = Some(d);
                }

                let acquire_ms = acq.total_us as f64 / 1000.0;
                if i == 0 {
                    row.cold_ms = Some(acquire_ms);
                } else {
                    row.warm_ms.push(acquire_ms);
                }
                row.render_ms.push(render_us as f64 / 1000.0);
                row.nodes = acq.nodes.len();
                row.nodes_min = row.nodes_min.min(acq.nodes.len());
                row.nodes_max = row.nodes_max.max(acq.nodes.len());
                row.lines = lines.len();
                row.bytes = text.len();
                row.uia_calls = acq.uia_calls;
                if acq.truncated.is_some() {
                    row.truncated += 1;
                }
                if let (Some(us), Some(d)) = (diff_us, &diff_fields) {
                    row.diff_ms.push(us as f64 / 1000.0);
                    if !d.is_empty() {
                        row.diffs_nonempty += 1;
                    }
                    row.max_changed_lines = row.max_changed_lines.max(d.len());
                    let matched = (d.unchanged + d.changed.len()) as f64 / lines.len().max(1) as f64;
                    row.min_rid_match = Some(row.min_rid_match.map_or(matched, |m: f64| m.min(matched)));
                    row.dup_keys = row.dup_keys.max(stats.duplicate);
                }

                let d = diff_fields.as_ref();
                log.record(&[
                    ("op", V::S("read")),
                    ("app", V::S(target.key)),
                    ("strategy", V::S(strategy.name())),
                    ("iter", V::U(i as u64)),
                    ("ok", V::B(true)),
                    ("nodes", V::U(acq.nodes.len() as u64)),
                    ("lines", V::U(lines.len() as u64)),
                    ("bytes", V::U(text.len() as u64)),
                    ("partial", V::B(acq.partial)),
                    ("uia_calls", V::U(acq.uia_calls as u64)),
                    ("node_errors", V::U(acq.node_errors as u64)),
                    ("truncated", acq.truncated.map_or(V::Null, V::S)),
                    ("acquire_us", V::U(acq.total_us)),
                    ("uia_call_us", V::U(acq.call_us)),
                    ("render_us", V::U(render_us)),
                    ("diff_us", diff_us.map_or(V::Null, V::U)),
                    ("diff_added", d.map_or(V::Null, |d| V::U(d.added.len() as u64))),
                    ("diff_removed", d.map_or(V::Null, |d| V::U(d.removed.len() as u64))),
                    ("diff_changed", d.map_or(V::Null, |d| V::U(d.changed.len() as u64))),
                    ("unkeyed", V::U(stats.unkeyed as u64)),
                    ("wall_us", V::U(wall_us)),
                ]);
                prev = Some(cur);
            }
            if row.nodes_min == usize::MAX {
                row.nodes_min = 0;
            }
            log.flush();
            println!(
                "  {:<8} nodes {:>5} lines {:>5} cold {:>7} ms  warm p50 {:>7} p95 {:>7} max {:>7} ms  fail {} timeout {}",
                strategy.name(),
                row.nodes,
                row.lines,
                f(row.cold_ms),
                f(pct(&row.warm_ms, 50.0)),
                f(pct(&row.warm_ms, 95.0)),
                f(pct(&row.warm_ms, 100.0)),
                row.failures,
                row.timeouts
            );
            rows.push(row);
        }

        let fg_at_end = win32::foreground() == launched.hwnd;
        if let Some(s) = &scratch {
            let (h, p) = (launched.hwnd, s.tab_prefix.clone());
            if let Ok(Ok((tabs, ours, selected))) = worker.run(opts.job_timeout, move |u| u.notepad_tab_state(h, &p)) {
                println!("  notepad window held {tabs} tab(s); our scratch tab present {ours}, selected {selected}");
                notes.push(format!(
                    "notepad: window held {tabs} tab(s) (session restore); node counts include them"
                ));
            }
        }
        let cr = match &scratch {
            Some(s) => {
                let c = mutate::finish_notepad(&worker, launched, s);
                if let Some(n) = c.other_tabs {
                    notes.push(format!("notepad: window left open, it holds {n} tab(s) this run did not create"));
                }
                if !c.tab_closed {
                    notes.push(format!(
                        "notepad: scratch tab did not close cleanly; file left at {}",
                        s.path.display()
                    ));
                }
                apps::CloseReport {
                    closed: c.window_closed,
                    waited: Duration::ZERO,
                    stray_new_windows: 0,
                }
            }
            None => launched.close(|_| {}),
        };
        println!(
            "  close: {} after {} ms{}; window was foreground at start/end of reads: {}/{}",
            if cr.closed { "closed" } else { "STILL OPEN" },
            cr.waited.as_millis(),
            if cr.stray_new_windows > 0 {
                format!(", {} other new window(s) of this app remain", cr.stray_new_windows)
            } else {
                String::new()
            },
            fg_at_start,
            fg_at_end
        );
        if !cr.closed && scratch.is_none() {
            notes.push(format!("{}: window did not close after WM_CLOSE", target.key));
        }
        if cr.stray_new_windows > 0 {
            notes.push(format!(
                "{}: {} extra new window(s) of the app still open after close",
                target.key, cr.stray_new_windows
            ));
        }
        log.record(&[
            ("op", V::S("close")),
            ("app", V::S(target.key)),
            ("closed", V::B(cr.closed)),
            ("close_us", V::U(cr.waited.as_micros() as u64)),
            ("stray_windows", V::U(cr.stray_new_windows as u64)),
        ]);
    }

    println!();
    println!("== results (acquire = UIA calls + extraction; times in ms; tokens = bytes/4) ==");
    println!(
        "{:<14} {:<8} {:>6} {:>6} {:>7} {:>6} {:>6} {:>8} {:>8} {:>8} {:>8} {:>7} {:>7} {:>5} {:>5} {:>6} {:>6}",
        "app",
        "strategy",
        "nodes",
        "lines",
        "bytes",
        "~tok",
        "calls",
        "cold",
        "p50",
        "p95",
        "max",
        "render",
        "diff",
        "fail",
        "t/o",
        "trunc",
        "rid%"
    );
    for r in &rows {
        println!(
            "{:<14} {:<8} {:>6} {:>6} {:>7} {:>6} {:>6} {:>8} {:>8} {:>8} {:>8} {:>7} {:>7} {:>5} {:>5} {:>6} {:>6}",
            r.app,
            r.strategy,
            r.nodes,
            r.lines,
            r.bytes,
            r.bytes / 4,
            r.uia_calls,
            f(r.cold_ms),
            f(pct(&r.warm_ms, 50.0)),
            f(pct(&r.warm_ms, 95.0)),
            f(pct(&r.warm_ms, 100.0)),
            f(pct(&r.render_ms, 50.0)),
            f(pct(&r.diff_ms, 50.0)),
            r.failures,
            r.timeouts,
            r.truncated,
            r.min_rid_match.map_or("-".into(), |m| format!("{:.0}", m * 100.0)),
        );
    }
    println!();
    println!("node count range per row, non-empty consecutive diffs, max churn lines, duplicate RuntimeIds:");
    for r in &rows {
        println!(
            "  {:<14} {:<8} nodes {}..{}  non-empty diffs {}/{}  max churn {}  dup rid {}",
            r.app,
            r.strategy,
            r.nodes_min,
            r.nodes_max,
            r.diffs_nonempty,
            r.diff_ms.len(),
            r.max_changed_lines,
            r.dup_keys
        );
    }
    if !notes.is_empty() {
        println!();
        println!("notes:");
        for n in &notes {
            println!("  - {n}");
        }
    }
    drop(worker);
    Ok(())
}
