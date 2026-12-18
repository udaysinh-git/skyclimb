//! skyclimb-ramble: clean, match, eval, stream-eval, bench.

use serde_json::json;
use skyclimb_intent::{Context, Intent, Parsed, parse};
use skyclimb_ramble::embed::{self, Matcher, Model};
use skyclimb_ramble::replay::{self, Mode};
use skyclimb_ramble::{Kind, Rambler, Target, canon, clean, understand};
use std::alloc::{GlobalAlloc, Layout, System};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

/// Counts live and peak heap bytes so `bench` can report added memory.
struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
// SAFETY: forwards to the system allocator and only updates two counters.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let now = LIVE.fetch_add(l.size(), Ordering::Relaxed) + l.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
    }
}
#[global_allocator]
static ALLOC: Counting = Counting;

#[derive(Debug, Clone)]
struct Row {
    id: String,
    utterance: String,
    clean: String,
    canonical: Option<String>,
    expected: Option<Intent>,
    kind: Option<Kind>,
    target: Option<Target>,
}

fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus")
}

fn parse_kind(s: &str) -> Option<Kind> {
    Some(match s {
        "command" => Kind::Command,
        "control" => Kind::Control,
        "question" => Kind::Question,
        "guide" => Kind::Guide,
        "dictation" => Kind::Dictation,
        "task" => Kind::Task,
        _ => return None,
    })
}

fn parse_target(s: &str) -> Option<Target> {
    Some(match s {
        "-" | "" => return None,
        "focused" => Target::Focused,
        "pointer" => Target::Pointer,
        "selection" => Target::Selection,
        app => Target::App(app.to_string()),
    })
}

fn load(name: &str, ctx: &Context) -> Vec<Row> {
    let path = corpus_dir().join(format!("{name}.tsv"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut rows = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        assert!(f.len() >= 6, "{name}.tsv line {}: expected 6 fields", n + 1);
        // "=" means: whatever the grammar makes of the clean words (it may be nothing).
        let (canonical, expected) = match f[3] {
            "-" => (None, None),
            "=" => match parse(f[2], ctx) {
                Parsed::Intent { intent, .. } => (Some(f[2].to_string()), Some(intent)),
                _ => (None, None),
            },
            c => match parse(c, ctx) {
                Parsed::Intent { intent, .. } => (Some(c.to_string()), Some(intent)),
                other => panic!("{name}.tsv line {}: canonical {c:?} does not parse: {other:?}", n + 1),
            },
        };
        rows.push(Row {
            id: f[0].to_string(),
            utterance: f[1].to_string(),
            clean: f[2].to_string(),
            canonical,
            expected,
            kind: parse_kind(f[4]),
            target: parse_target(f[5]),
        });
    }
    rows
}

fn norm(s: &str) -> String {
    clean_words(s)
}

fn clean_words(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '\'' {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn ctx() -> Context {
    Context::default()
}

fn sets(arg: Option<&str>) -> Vec<&'static str> {
    match arg {
        Some("tuned") => vec!["tuned"],
        Some("heldout") => vec!["heldout"],
        _ => vec!["tuned", "heldout"],
    }
}

fn median(v: &mut [i64]) -> Option<i64> {
    if v.is_empty() {
        return None;
    }
    v.sort();
    Some(v[v.len() / 2])
}

fn pct(a: usize, b: usize) -> String {
    if b == 0 {
        "n/a".into()
    } else {
        format!("{a}/{b} ({:.1}%)", 100.0 * a as f64 / b as f64)
    }
}

struct Scores {
    tp: usize,
    wrong: usize,
    fp: usize,
    pos: usize,
    neg: usize,
}

fn score(rows: &[Row], mut f: impl FnMut(&Row) -> Option<Intent>) -> (Scores, Vec<String>) {
    let mut s = Scores {
        tp: 0,
        wrong: 0,
        fp: 0,
        pos: 0,
        neg: 0,
    };
    let mut misses = Vec::new();
    for r in rows {
        let got = f(r);
        match (&r.expected, &got) {
            (Some(e), Some(g)) if e == g => {
                s.pos += 1;
                s.tp += 1
            }
            (Some(_), Some(g)) => {
                s.pos += 1;
                s.wrong += 1;
                misses.push(format!("WRONG {} {:?} -> {:?}", r.id, r.utterance, g));
            }
            (Some(_), None) => {
                s.pos += 1;
                misses.push(format!("miss  {} {:?}", r.id, r.utterance));
            }
            (None, Some(g)) => {
                s.neg += 1;
                s.fp += 1;
                misses.push(format!("FP    {} {:?} -> {:?}", r.id, r.utterance, g));
            }
            (None, None) => s.neg += 1,
        }
    }
    (s, misses)
}

fn line(name: &str, s: &Scores) {
    println!(
        "  {name:<22} recall {:<18} wrong-slot {:<14} false-positive {}",
        pct(s.tp, s.pos),
        pct(s.wrong, s.pos),
        pct(s.fp, s.neg)
    );
}

fn eval(args: &[String]) {
    let ctx = ctx();
    let verbose = args.iter().any(|a| a == "-v");
    let embed_dir = args.iter().position(|a| a == "--embed").and_then(|i| args.get(i + 1));
    let matcher = embed_dir.map(|d| build_matcher(Path::new(d), &ctx, 0.0, 0.0));
    for set in sets(args.first().map(String::as_str)) {
        let rows = load(set, &ctx);
        println!("== {set} ({} utterances)", rows.len());
        // Repair accuracy.
        let mut exact = 0;
        let mut fails = Vec::new();
        for r in &rows {
            let c = clean(&r.utterance, &[]);
            if norm(&c.text) == norm(&r.clean) {
                exact += 1;
            } else {
                fails.push(format!(
                    "clean {} {:?}\n      want {:?}\n      got  {:?}",
                    r.id, r.utterance, r.clean, c.text
                ));
            }
        }
        let rambling = rows.iter().filter(|r| norm(&r.utterance) != norm(&r.clean)).count();
        let raw_exact = rows.iter().filter(|r| norm(&r.utterance) == norm(&r.clean)).count();
        println!(
            "  cleaned text exact    {}  (raw already clean: {})",
            pct(exact, rows.len()),
            pct(raw_exact, rows.len())
        );
        println!("  utterances with disfluency or repair: {rambling}");
        let (plain, _) = score(&rows, |r| canon::plain(&r.utterance, &ctx).map(|c| c.intent));
        let (ramble, misses) = score(&rows, |r| {
            let f = understand(&r.utterance, &ctx);
            f.update.command.filter(|_| f.update.settled).map(|c| c.intent)
        });
        line("plain grammar", &plain);
        line("ramble (rules)", &ramble);
        if let Some(m) = &matcher {
            let (e, emiss) = score(&rows, |r| {
                let f = understand(&r.utterance, &ctx);
                canon::plain(&r.utterance, &ctx)
                    .map(|c| c.intent)
                    .or_else(|| m.matched(&f.update.cleaned, &ctx).map(|c| c.intent))
            });
            line("ramble (embedding)", &e);
            if verbose {
                emiss
                    .iter()
                    .filter(|m| !m.starts_with("miss"))
                    .for_each(|m| println!("    emb {m}"));
            }
        }
        // Kind and target.
        let mut kind_ok = 0;
        let mut kind_n = 0;
        let mut tgt_ok = 0;
        let mut tgt_n = 0;
        let mut kmiss = Vec::new();
        let mut shorter = Vec::new();
        for r in &rows {
            let f = understand(&r.utterance, &ctx);
            if let Some(k) = r.kind {
                kind_n += 1;
                // A command the grammar cannot take is a task for the model.
                let want = if k == Kind::Command && f.update.command.is_none() {
                    Kind::Task
                } else {
                    k
                };
                if f.update.hints.kind == want || f.update.hints.kind == k {
                    kind_ok += 1;
                } else {
                    kmiss.push(format!(
                        "kind {} {:?} want {:?} got {:?}",
                        r.id, r.utterance, k, f.update.hints.kind
                    ));
                }
            }
            if r.target.is_some() {
                tgt_n += 1;
                if f.update.hints.target == r.target {
                    tgt_ok += 1;
                } else {
                    kmiss.push(format!(
                        "target {} {:?} want {:?} got {:?}",
                        r.id, r.utterance, r.target, f.update.hints.target
                    ));
                }
            }
            // Condensing is measured on rambling handoffs: clean ones have nothing to drop.
            if r.expected.is_none() && norm(&r.utterance) != norm(&r.clean) {
                let raw = norm(&r.utterance).len().max(1);
                shorter.push((
                    f.condensed.instruction.len() as f64 / raw as f64,
                    f.condensed.prompt().len() as f64 / raw as f64,
                ));
            }
        }
        println!("  kind                  {}", pct(kind_ok, kind_n));
        println!("  target                {}", pct(tgt_ok, tgt_n));
        if !shorter.is_empty() {
            let mut a: Vec<f64> = shorter.iter().map(|x| x.0).collect();
            let mut b: Vec<f64> = shorter.iter().map(|x| x.1).collect();
            a.sort_by(f64::total_cmp);
            b.sort_by(f64::total_cmp);
            println!(
                "  condensed (rambling handoffs)  instruction {:.0}% of raw chars (median), full prompt {:.0}% (median), n={}",
                100.0 * a[a.len() / 2],
                100.0 * b[b.len() / 2],
                a.len()
            );
        }
        if verbose {
            fails.iter().for_each(|f| println!("    {f}"));
            misses.iter().for_each(|m| println!("    {m}"));
            kmiss.iter().for_each(|m| println!("    {m}"));
        }
    }
    external(&ctx, verbose);
}

/// The earlier held-out sets (natural phrasing, not rambling), read-only.
fn external(ctx: &Context, verbose: bool) {
    let sets = [
        ("eval1 positives", "E:/tmp/skyclimb-intent-eval/positives.tsv", true),
        ("eval1 negatives", "E:/tmp/skyclimb-intent-eval/negatives.tsv", false),
        ("eval2 positives", "E:/tmp/skyclimb-intent-eval2/positives.tsv", true),
        ("eval2 negatives", "E:/tmp/skyclimb-intent-eval2/negatives.tsv", false),
    ];
    println!("== earlier held-out sets (natural phrasing)");
    for (name, path, positive) in sets {
        let Ok(text) = std::fs::read_to_string(path) else {
            println!("  {name}: not found");
            continue;
        };
        let mut n = 0;
        let mut plain_ok = 0;
        let mut ramble_ok = 0;
        let mut only = Vec::new();
        let mut resolved = Vec::new();
        for l in text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() < 2 {
                continue;
            }
            n += 1;
            let phrase = f[1];
            let check = |i: Option<Intent>| -> bool {
                match (positive, i) {
                    (false, None) => true,
                    (false, Some(_)) | (true, None) => false,
                    (true, Some(i)) => {
                        if i.class() != f[0] && !(f[0] == "undo" && i.class() == "undo_layout") {
                            return false;
                        }
                        let js = serde_json::to_string(&i).unwrap_or_default().to_lowercase().replace('"', "");
                        f.get(2)
                            .is_none_or(|c| c.split_whitespace().all(|t| t.split('|').any(|a| js.contains(a))))
                    }
                }
            };
            let p = canon::plain(phrase, ctx).map(|c| c.intent);
            let u = understand(phrase, ctx);
            let r = u.update.command.filter(|_| u.update.settled).map(|c| c.intent);
            let pok = check(p.clone());
            if pok {
                plain_ok += 1;
            }
            let rok = check(r.clone());
            if rok {
                ramble_ok += 1;
            } else if pok && r.is_some() {
                // An action the plain grammar would not have taken.
                if !u.update.cleaned.repairs.is_empty() {
                    resolved.push(format!("{phrase:?} -> {:?}", r.as_ref().map(|i| i.class())));
                } else {
                    only.push(format!("{phrase:?} -> {r:?}"));
                }
            }
        }
        let what = if positive { "correct" } else { "handed off" };
        println!(
            "  {name:<16} {what}: plain {}  ramble {}  ramble-only wrong actions {}  self-corrections resolved {}",
            pct(plain_ok, n),
            pct(ramble_ok, n),
            only.len(),
            resolved.len()
        );
        if verbose {
            only.iter().for_each(|m| println!("    ramble-only: {m}"));
            resolved.iter().for_each(|m| println!("    resolved: {m}"));
        }
    }
}

fn stream_eval(args: &[String]) {
    let ctx = ctx();
    let verbose = args.iter().any(|a| a == "-v");
    for set in sets(args.first().map(String::as_str)) {
        let rows = load(set, &ctx);
        println!("== {set}: {} utterances replayed as partial streams", rows.len());
        for mode in [Mode::Plain, Mode::Ramble] {
            let mut wrong = 0;
            let mut transient = 0;
            let mut reverts = 0;
            let mut correct = 0;
            let mut known = Vec::new();
            let mut action = Vec::new();
            let mut kind_early = Vec::new();
            let mut target_early = Vec::new();
            let mut feeds = 0;
            let mut trailing_known = Vec::new();
            let mut trailing_action = Vec::new();
            let mut trailing_n = 0;
            let mut caused = 0;
            for (k, r) in rows.iter().enumerate() {
                let words = replay::timeline(&r.utterance, k as u64);
                let o = replay::replay(&words, &ctx, mode, r.expected.as_ref(), r.kind, r.target.as_ref());
                feeds += o.feed_us.len();
                // Speech that goes on after the command words ("..., thanks", "... na", "... uh").
                let last = norm(&r.clean).split(' ').next_back().unwrap_or_default().to_string();
                let trailing = r.expected.is_some() && !norm(&r.utterance).ends_with(&last);
                if trailing {
                    trailing_n += 1;
                    if !o.wrong_left {
                        if let Some(k) = o.known_before_end {
                            trailing_known.push(k);
                        }
                        // Only layout commands may act before the clause ends.
                        if let Some(a) = o.action_at
                            && r.expected.as_ref().is_some_and(|e| e.can_speculate())
                        {
                            trailing_action.push(a);
                        }
                    }
                }
                if o.wrong_left && o.applied.is_some() && mode == Mode::Ramble {
                    let plain = replay::replay(&words, &ctx, Mode::Plain, r.expected.as_ref(), None, None);
                    if plain.applied != o.applied {
                        caused += 1;
                    }
                }
                if o.wrong_left {
                    if o.applied.is_some() {
                        wrong += 1;
                        if verbose {
                            println!("    {mode:?} WRONG LEFT {} {:?} -> {:?}", r.id, r.utterance, o.applied);
                        }
                    }
                } else if r.expected.is_some() {
                    correct += 1;
                }
                transient += o.transient;
                reverts += o.reverts;
                if verbose && o.transient > 0 {
                    println!("    {mode:?} transient {} {:?}", r.id, r.utterance);
                }
                if r.expected.is_some() && !o.wrong_left {
                    if let Some(k) = o.known_before_end {
                        known.push(k);
                    }
                    if let Some(a) = o.action_at {
                        action.push(a);
                    }
                }
                // Hints matter on the slow path: utterances that go to the model.
                if r.expected.is_none() {
                    if let Some(k) = o.kind_before_end {
                        kind_early.push(k);
                    }
                    if let Some(k) = o.target_before_end {
                        target_early.push(k);
                    }
                }
            }
            let pos = rows.iter().filter(|r| r.expected.is_some()).count();
            println!("  {mode:?}:");
            println!("    instant commands correct     {}", pct(correct, pos));
            println!(
                "    wrong actions left applied   {wrong}{}",
                if mode == Mode::Ramble {
                    format!(" (differing from plain: {caused})")
                } else {
                    String::new()
                }
            );
            println!(
                "    with trailing words after the command (n={trailing_n}): correct and known {} ms before end (median, n={}), layout action at {:?} ms vs end (median, n={})",
                median(&mut trailing_known.clone()).map_or("-".into(), |v| v.to_string()),
                trailing_known.len(),
                median(&mut trailing_action.clone()),
                trailing_action.len()
            );
            println!("    wrong early actions (reverted) {transient}, reverts {reverts}");
            println!(
                "    command known before end of speech: median {:?} ms (n={})",
                median(&mut known.clone()),
                known.len()
            );
            println!(
                "    action time vs end of speech: median {:?} ms (n={})",
                median(&mut action.clone()),
                action.len()
            );
            if mode == Mode::Ramble {
                println!(
                    "    handoffs: kind known before end: median {:?} ms (n={}); target known before end: median {:?} ms (n={}); partials fed {feeds}",
                    median(&mut kind_early),
                    kind_early.len(),
                    median(&mut target_early),
                    target_early.len()
                );
            }
        }
    }
}

fn bench(args: &[String]) {
    let ctx = ctx();
    let mut rows = load("tuned", &ctx);
    rows.extend(load("heldout", &ctx));
    // Every partial of every utterance, word by word.
    let mut partials = Vec::new();
    for r in &rows {
        let words: Vec<&str> = r.utterance.split_whitespace().collect();
        for k in 1..=words.len() {
            partials.push(words[..k].join(" "));
        }
    }
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let mut us = Vec::with_capacity(partials.len());
    let mut r = Rambler::default();
    for _ in 0..3 {
        for (k, p) in partials.iter().enumerate() {
            let t = Instant::now();
            let u = r.feed(p, k as u64 * 50, &ctx);
            us.push(t.elapsed().as_secs_f64() * 1e6);
            std::hint::black_box(u);
        }
    }
    let peak = PEAK.load(Ordering::Relaxed) - before;
    let mut worst: Vec<(f64, usize)> = us.iter().enumerate().map(|(k, &v)| (v, k % partials.len())).collect();
    worst.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (v, k) in worst.iter().take(3) {
        println!("  slowest: {v:.0} us {:?}", partials[*k]);
    }
    us.sort_by(f64::total_cmp);
    let q = |f: f64| us[((us.len() as f64 * f) as usize).min(us.len() - 1)];
    println!(
        "rules: {} partials, per feed p50 {:.1} us, p99 {:.1} us, max {:.1} us; peak extra heap during feeds {} KB; static tables are in the binary",
        us.len(),
        q(0.5),
        q(0.99),
        us[us.len() - 1],
        peak / 1024
    );
    if let Some(dir) = args.iter().position(|a| a == "--embed").and_then(|i| args.get(i + 1)) {
        let live0 = LIVE.load(Ordering::Relaxed);
        PEAK.store(live0, Ordering::Relaxed);
        let t = Instant::now();
        let m = build_matcher(Path::new(dir), &ctx, 0.0, 0.0);
        let load_ms = t.elapsed().as_millis();
        let held = LIVE.load(Ordering::Relaxed) - live0;
        let peak = PEAK.load(Ordering::Relaxed) - live0;
        let mut eus = Vec::new();
        for p in &partials {
            let t = Instant::now();
            std::hint::black_box(m.nearest(p));
            eus.push(t.elapsed().as_secs_f64() * 1e6);
        }
        eus.sort_by(f64::total_cmp);
        println!(
            "embedding {dir}: load {load_ms} ms, held {} KB (peak while loading {} KB), {} exemplars, per partial p50 {:.1} us, p99 {:.1} us",
            held / 1024,
            peak / 1024,
            m.exemplars.len(),
            eus[eus.len() / 2],
            eus[eus.len() * 99 / 100]
        );
    }
}

fn build_matcher(dir: &Path, ctx: &Context, min_cos: f32, min_margin: f32) -> Matcher {
    let model = Model::load(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    // Exemplars come from the tuned set only.
    let rows = load("tuned", ctx);
    let mut ex: Vec<(String, String)> = rows
        .iter()
        .map(|r| {
            let words: Vec<String> = clean(&r.utterance, &[]).toks.iter().map(|t| t.w.clone()).collect();
            let w: Vec<&str> = words.iter().map(String::as_str).collect();
            (canon::strip_frames(&w).join(" "), embed::label(r.expected.as_ref()))
        })
        .collect();
    ex.extend(
        rows.iter()
            .filter_map(|r| r.canonical.clone().map(|c| (c, embed::label(r.expected.as_ref())))),
    );
    Matcher::new(model, &ex, min_cos, min_margin)
}

fn tune_embed(args: &[String]) {
    let ctx = ctx();
    let Some(dir) = args.iter().position(|a| a == "--embed").and_then(|i| args.get(i + 1)) else {
        eprintln!("tune-embed --embed DIR");
        return;
    };
    let mut m = build_matcher(Path::new(dir), &ctx, 0.0, 0.0);
    let tuned = load("tuned", &ctx);
    let held = load("heldout", &ctx);
    let run = |m: &Matcher, rows: &[Row]| {
        score(rows, |r| {
            let f = understand(&r.utterance, &ctx);
            canon::plain(&r.utterance, &ctx)
                .map(|c| c.intent)
                .or_else(|| m.matched(&f.update.cleaned, &ctx).map(|c| c.intent))
        })
        .0
    };
    // Pick the setting with the fewest tuned errors (false positives plus wrong
    // slots), then the most recall. Held-out results are only printed.
    let mut best = (0.0, 0.0, usize::MAX, 0usize);
    println!("  sweep (tuned | heldout): cos margin  recall wrong fp | recall wrong fp");
    for c in [0.5f32, 0.6, 0.7, 0.75, 0.8, 0.85, 0.9, 0.95] {
        for g in [0.0f32, 0.02, 0.05, 0.1, 0.15, 0.2] {
            m.min_cos = c;
            m.min_margin = g;
            let s = run(&m, &tuned);
            let h = run(&m, &held);
            if g == 0.05 || g == 0.2 {
                println!(
                    "    {c:.2} {g:.2}   {:>3} {:>3} {:>3} | {:>3} {:>3} {:>3}",
                    s.tp, s.wrong, s.fp, h.tp, h.wrong, h.fp
                );
            }
            let err = s.fp + s.wrong;
            if err < best.2 || (err == best.2 && s.tp > best.3) {
                best = (c, g, err, s.tp);
            }
        }
    }
    m.min_cos = best.0;
    m.min_margin = best.1;
    println!("embedding {dir}: chosen min cosine {} margin {} on tuned", best.0, best.1);
    line("tuned", &run(&m, &tuned));
    line("heldout", &run(&m, &held));
    // Also the loosest setting, to show what tolerance costs.
    m.min_cos = 0.5;
    m.min_margin = 0.0;
    line("heldout (loose 0.5/0)", &run(&m, &held));
}

fn show(text: &str, ctx: &Context) {
    let f = understand(text, ctx);
    let out = json!({
        "cleaned": f.update.cleaned.text,
        "repairs": f.update.cleaned.repairs,
        "settled": f.update.settled,
        "open_repair": f.update.cleaned.open_repair,
        "uncertain": f.update.cleaned.uncertain,
        "command": f.update.command,
        "grammar_text": f.update.grammar_text,
        "hints": f.update.hints,
        "condensed": f.condensed.instruction,
        "refs": f.condensed.refs,
        "prompt": f.condensed.prompt(),
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    let ctx = ctx();
    match args.first().map(String::as_str) {
        Some("clean") => {
            let c = clean(&rest.join(" "), &[]);
            println!("{}", serde_json::to_string_pretty(&c).unwrap_or_default());
        }
        Some("match") => show(&rest.join(" "), &ctx),
        Some("eval") => eval(rest),
        Some("stream-eval") => stream_eval(rest),
        Some("bench") => bench(rest),
        Some("tune-embed") => tune_embed(rest),
        _ => {
            eprintln!(
                "usage: skyclimb-ramble clean TEXT | match TEXT | eval [tuned|heldout] [-v] [--embed DIR] | stream-eval [tuned|heldout] [-v] | bench [--embed DIR] | tune-embed --embed DIR"
            );
            std::process::exit(2);
        }
    }
}
