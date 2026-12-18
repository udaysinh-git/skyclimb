//! `skyclimb worker-bench`: what running UI Automation in a worker process costs compared with the
//! in-process thread. Drives only windows it launches: the crate's test window and, with `--charmap`,
//! stock Character Map (skipped if one is already open).

use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crate::act::{self, LIMITS};
use crate::apps;
use crate::link::{Link, Mode};
use crate::outline::Key;
use crate::sys::uia::{Node, Pattern};
use crate::sys::win32::{self, Hwnd};
use crate::wire::{self, Resp, W};

const T: Duration = Duration::from_secs(5);

fn pct(v: &mut [Duration], p: f64) -> f64 {
    v.sort();
    let i = ((v.len() as f64 - 1.0) * p).round() as usize;
    v.get(i).map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

fn row(label: &str, thread: &mut [Duration], proc: &mut [Duration]) {
    let (t50, t95, p50, p95) = (pct(thread, 0.5), pct(thread, 0.95), pct(proc, 0.5), pct(proc, 0.95));
    println!(
        "  {label:<34} in-process p50 {t50:>7.3} p95 {t95:>7.3} | worker p50 {p50:>7.3} p95 {p95:>7.3} | added p50 {:>+7.3} p95 {:>+7.3} ms",
        p50 - t50,
        p95 - t95
    );
}

/// Times `f` on both links, alternating so drift hits both alike.
fn both(n: usize, links: &mut [Link; 2], mut f: impl FnMut(&mut Link) -> Result<(), String>) -> Result<[Vec<Duration>; 2], String> {
    let mut out = [Vec::with_capacity(n), Vec::with_capacity(n)];
    for _ in 0..3 {
        for l in links.iter_mut() {
            f(l)?;
        }
    }
    for _ in 0..n {
        for (i, l) in links.iter_mut().enumerate() {
            let t = Instant::now();
            f(l)?;
            out[i].push(t.elapsed());
        }
    }
    Ok(out)
}

fn read(l: &mut Link, h: Hwnd) -> Result<usize, String> {
    let pid = win32::window_pid(h);
    let a = l
        .read_window(h, act::surfaces(h, pid, None), LIMITS, T)
        .map_err(|e| format!("{e:?}"))??;
    Ok(a.nodes.len())
}

fn act_once(l: &mut Link, h: Hwnd, key: &Key, p: Pattern) -> Result<(), String> {
    let sent = act::dispatch_key(
        l,
        h,
        Vec::new(),
        key.clone(),
        None,
        crate::stopcell::word().unwrap_or(1),
        move |_: &Node, _| Ok(p.clone()),
    )
    .map_err(|e| format!("{e:?}"))??;
    match sent.dispatch {
        crate::sys::uia::Dispatch::Sent { result: Ok(()), .. } => Ok(()),
        d => Err(format!("act: {d:?}")),
    }
}

fn window_of(pid: u32, class: &str) -> Option<Hwnd> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) {
        if let Some(h) = win32::top_level_windows()
            .into_iter()
            .find(|&h| win32::window_pid(h) == pid && win32::class_name(h) == class && win32::info(h).visible)
        {
            return Some(h);
        }
        thread::sleep(Duration::from_millis(50));
    }
    None
}

/// Snapshot and act timings on one window. `target`: (name, control type, pattern, acts per round).
fn window(n: usize, links: &mut [Link; 2], h: Hwnd, label: &str, target: (&str, i32, Pattern, usize)) -> Result<(), String> {
    let nodes = read(&mut links[0], h)?;
    println!("{label}: {nodes} nodes");
    let [mut a, mut b] = both(n, links, |l| read(l, h).map(|_| ()))?;
    row("snapshot (full read)", &mut a, &mut b);
    let pid = win32::window_pid(h);
    let acq = links[0]
        .read_window(h, act::surfaces(h, pid, None), LIMITS, T)
        .map_err(|e| format!("{e:?}"))??;
    let node = acq
        .nodes
        .iter()
        .find(|x| x.name == target.0 && x.control_type == target.1)
        .ok_or_else(|| format!("no {} in {label}", target.0))?;
    let key: Key = (node.runtime_id.clone(), node.control_type);
    // Both links must have read the window so the act takes the remembered-element path.
    read(&mut links[1], h)?;
    let reps = target.3;
    let [mut a, mut b] = both(n / reps.max(1), links, |l| {
        for _ in 0..reps {
            act_once(l, h, &key, target.2.clone())?;
        }
        Ok(())
    })?;
    let per = |v: &mut Vec<Duration>| v.iter_mut().for_each(|d| *d /= reps as u32);
    per(&mut a);
    per(&mut b);
    row(
        &format!("act {:?} on {:?} (resolve + dispatch)", target.2, target.0),
        &mut a,
        &mut b,
    );
    Ok(())
}

pub fn run(n: usize, charmap: bool) -> Result<(), String> {
    let n = n.max(10);
    // The workers read this process's stop cell before each mutating call.
    crate::stopcell::create();
    println!("worker-bench: {n} rounds each, in-process thread vs worker process (no standby)");
    let mut links = [
        Link::start(Mode::Thread, None)?,
        Link::start(Mode::Process { standby: false }, None)?,
    ];

    // The wire alone.
    let [mut a, mut b] = both(n, &mut links, |l| l.ping(T).map_err(|e| format!("{e:?}")))?;
    row("round trip, no UIA work", &mut a, &mut b);
    for k in [200u32, 2000, 5000] {
        let mut w = W::default();
        w.resp(&Resp::Acq(Ok(wire::synthetic(k))));
        let [mut a, mut b] = both(n, &mut links, |l| l.synthetic(k, T).map(|_| ()).map_err(|e| format!("{e:?}")))?;
        row(&format!("{k} made-up nodes ({} KB)", w.0.len() / 1024), &mut a, &mut b);
    }
    let mut enc = Vec::new();
    let mut dec = Vec::new();
    let big = wire::synthetic(2000);
    for _ in 0..n {
        let t = Instant::now();
        let mut w = W::default();
        w.resp(&Resp::Acq(Ok(big.clone())));
        enc.push(t.elapsed());
        let t = Instant::now();
        let _ = wire::decode_resp(&w.0)?;
        dec.push(t.elapsed());
    }
    println!(
        "  2000 nodes: encode p50 {:.3} ms, decode p50 {:.3} ms",
        pct(&mut enc, 0.5),
        pct(&mut dec, 0.5)
    );

    // The test window.
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(&exe)
        .args(["test-window", "--title", "skyclimb bench window", "--at", "60,60"])
        .spawn()
        .map_err(|e| format!("spawn test-window: {e}"))?;
    let r = match window_of(child.id(), crate::sys::testwin::MAIN_CLASS) {
        Some(h) => window(n, &mut links, h, "test window", ("Dup", 50000, Pattern::Invoke, 1)),
        None => Err("test window did not appear".into()),
    };
    let _ = child.kill();
    let _ = child.wait();
    r?;

    if charmap {
        match apps::launch(&apps::charmap()) {
            Err(e) => println!("charmap: not run: {e}"),
            Ok(l) => {
                thread::sleep(Duration::from_millis(800));
                // Two toggles per round leave Advanced view as it was.
                let r = window(n, &mut links, l.hwnd, "Character Map", ("Advanced view", 50002, Pattern::Toggle, 2));
                let c = l.close(|_| {});
                println!("charmap closed: {}", c.closed);
                r?;
            }
        }
    }

    // Memory.
    let wpid = links[1].worker_pid().unwrap_or(0);
    let mb = |m: Option<win32::Memory>| {
        m.map_or("?".into(), |m| {
            format!(
                "{:.1} MB (private {:.1} MB)",
                m.working_set as f64 / 1048576.0,
                m.private_bytes as f64 / 1048576.0
            )
        })
    };
    println!("memory: worker process {} after the reads", mb(win32::process_memory(wpid)));
    drop(links);

    // Recovery: kill the active worker and serve the next request, with and without a standby.
    for standby in [true, false] {
        let mut l = Link::start(Mode::Process { standby }, None)?;
        thread::sleep(Duration::from_millis(500));
        if standby {
            let pids = l.pids();
            let sb = pids.get(1).copied().unwrap_or(0);
            println!("memory: idle standby worker {}", mb(win32::process_memory(sb)));
        }
        let mut kill = Vec::new();
        let mut first = Vec::new();
        for _ in 0..5 {
            let k = l.force_recover().unwrap_or_default();
            let t = Instant::now();
            l.ping(Duration::from_secs(10)).map_err(|e| format!("{e:?}"))?;
            kill.push(k);
            first.push(k + t.elapsed());
            thread::sleep(Duration::from_millis(400));
        }
        println!(
            "recovery {}: kill and swap p50 {:.2} ms, until the next request is answered p50 {:.2} ms (max {:.2})",
            if standby { "with warm standby" } else { "without standby" },
            pct(&mut kill, 0.5),
            pct(&mut first, 0.5),
            pct(&mut first, 1.0)
        );
    }
    Ok(())
}
