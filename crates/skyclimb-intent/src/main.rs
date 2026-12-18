#![forbid(unsafe_code)]
use skyclimb_intent::*;
use skyclimb_winops as ops;
use std::{
    collections::BTreeMap,
    io::{self, BufRead},
    process::{Child, Command},
    time::{Duration, Instant},
};
/// The evaluation context. `SKYCLIMB_TEXT_FOCUSED=1` evaluates as if a text field had focus
/// (one-shot "type X" dictates only then).
fn base_ctx() -> Context {
    Context {
        text_focused: std::env::var_os("SKYCLIMB_TEXT_FOCUSED").is_some(),
        ..Context::default()
    }
}
fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mut ctx = base_ctx();
    match args.first().map(String::as_str) {
        Some("parse") if args.len() == 2 => println!("{}", serde_json::to_string(&parse(&args[1], &ctx)).map_err(|e| e.to_string())?),
        Some("repl") if args.len() == 1 || args.get(1).is_some_and(|s| s == "--execute") => {
            let mut session = Session::default();
            for line in io::stdin().lock().lines() {
                let text = line.map_err(|e| e.to_string())?;
                ctx.last_layout = session.last_layout();
                let start = Instant::now();
                let parsed = parse(&text, &ctx);
                let us = start.elapsed().as_secs_f64() * 1e6;
                println!("{us:.2} us  {parsed:?}");
                if args.len() > 1
                    && let Parsed::Intent { intent, .. } = parsed
                {
                    println!("{:?}", execute(&intent, &mut session))
                }
            }
        }
        Some("stream-eval") if args.len() >= 2 => {
            let pause = match &args[2..] {
                [] => None,
                [flag, n] if flag == "--hesitate" => Some(n.parse().map_err(|_| "invalid hesitation")?),
                _ => return Err("expected [--hesitate MS]".into()),
            };
            stream_eval(&std::fs::read_to_string(&args[1]).map_err(|e| e.to_string())?, pause)?;
        }
        Some("eval") if args.len() == 2 => eval(&std::fs::read_to_string(&args[1]).map_err(|e| e.to_string())?)?,
        Some("selftest") => selftest()?,
        Some("helper") if args.len() == 2 => ops::testwindow(&args[1])?,
        _ => return Err("parse TEXT | repl [--execute] | eval FILE | stream-eval FILE [--hesitate MS] | selftest".into()),
    }
    Ok(())
}
// Evaluator format uses unquoted, lowercase JSON fragments. Compare
// complete values (e.g. left must not match left_third).
fn params(intent: &Intent, spec: &str) -> bool {
    if spec.is_empty() {
        return true;
    }
    let canon = serde_json::to_string(intent).unwrap().replace('"', "").to_lowercase();
    spec.split('|').any(|alt| {
        let alt = alt.trim();
        if let Some(app) = alt.strip_prefix("app:") {
            let app = match app {
                "calc" => "calculator",
                "task" => "task manager",
                a => a,
            };
            return matches!(intent,Intent::Launch{app:a} if a==app);
        }
        // A multiword target (e.g. named:file explorer) is one constraint.
        let mut terms = Vec::<&str>::new();
        let mut start = 0;
        for (i, _) in alt.match_indices(' ') {
            if alt[i + 1..].split_whitespace().next().is_some_and(|t| t.contains(':')) {
                terms.push(alt[start..i].trim());
                start = i + 1;
            }
        }
        terms.push(alt[start..].trim());
        terms.into_iter().all(|token| {
            canon.match_indices(token).any(|(i, _)| {
                let tail = &canon[i + token.len()..];
                (i == 0 || canon[..i].ends_with(['{', ',', '[', ':']))
                    && (token.ends_with(':') || tail.is_empty() || tail.starts_with([',', '}', ']', ':']))
            })
        })
    })
}
fn stream_eval(data: &str, pause: Option<u32>) -> Result<(usize, usize, usize), String> {
    let ctx = base_ctx();
    let (mut cases, mut lost, mut errors, mut partials) = (0, 0, 0, 0);
    let (mut reverted, mut left, mut extended, mut timing) = (0, 0, 0, 0);
    for line in data.lines().filter(|s| !s.is_empty() && !s.starts_with('#')) {
        let fields = line.split('\t').collect::<Vec<_>>();
        let [id, class, spec, min, text, extra @ ..] = fields.as_slice() else {
            return Err("expected ID CLASS PARAMS EARLIEST TEXT [SILENCES]".into());
        };
        let (class, text) = (*class, *text);
        let min = min.parse::<usize>().map_err(|e| e.to_string())?;
        let n = text.split_whitespace().count();
        let pauses = match extra {
            [] => {
                let mut values = vec![0; n];
                if let Some(last) = values.last_mut() {
                    *last = 500;
                }
                values
            }
            [values] => values
                .split(',')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("{id}: {e}"))?,
            _ => return Err(format!("{id}: extra fields")),
        };
        if n == 0 || pauses.len() != n {
            return Err(format!("{id}: expected {n} word pauses"));
        }
        cases += 1;
        let mut stream = Stream::default();
        let mut fired = None;
        let mut now = 0u64;
        let mut end = 0;
        for (index, word) in text.split_whitespace().enumerate() {
            end = text.len() - text[end..].trim_start().len() + word.len();
            now += 80;
            let silence = pause.unwrap_or(pauses[index]);
            for tick in [0, silence] {
                if let Some(Parsed::Intent { intent, .. }) =
                    parse_stream(&mut stream, &text[..end], &ctx, now + u64::from(tick), tick, false)
                {
                    partials += 1;
                    fired = Some((index + 1, intent));
                }
            }
            now += u64::from(silence);
        }
        let last = pause.unwrap_or(pauses[n - 1]);
        let final_result = parse_stream(
            &mut stream,
            text,
            &ctx,
            now + u64::from(500u32.saturating_sub(last)),
            last.max(500),
            true,
        );
        let final_parse = parse(text, &ctx);
        let matches_label = |i: &Intent| i.class() == class && params(i, spec);
        let mut label = "final";
        let got = if let Some((at, intent)) = &fired {
            let decision = plan(intent, &final_parse);
            let delivered = matches!(&final_result,Some(Parsed::Handoff{transcript,fired,..}) if transcript==text && fired==intent);
            if (*at < n || decision != Plan::Keep) && !delivered {
                lost += 1;
            }
            // Model an unchanged desktop with successful native operations.
            // Only actions with a supported inverse can clear the applied slot.
            let mut applied = Some(intent);
            match decision {
                Plan::Keep => {
                    if !matches_label(intent) {
                        left += 1;
                        label = "LEFT"
                    } else if *at < min {
                        timing += 1;
                        label = "same before minimum"
                    } else {
                        label = "correct early"
                    }
                }
                Plan::Extend if delivered => {
                    if let Parsed::Intent { intent: i, .. } = &final_parse {
                        applied = Some(i);
                        if matches_label(i) {
                            extended += 1;
                            label = "extended";
                        } else {
                            left += 1;
                            label = "LEFT";
                        }
                    }
                }
                _ => {
                    if delivered && intent.can_speculate() {
                        applied = None;
                        reverted += 1;
                        label = "reverted";
                        if decision != Plan::Forward
                            && let Parsed::Intent { intent: i, .. } = &final_parse
                        {
                            applied = Some(i)
                        }
                    } else {
                        left += 1;
                        label = "LEFT"
                    }
                }
            }
            applied
        } else if let Some(Parsed::Intent {
            intent,
            remainder,
            transcript,
            ..
        }) = &final_result
        {
            if remainder.is_some() && transcript.as_deref() != Some(text) {
                lost += 1;
            }
            Some(intent)
        } else {
            None
        };
        let ok = got.map_or(class == "-", matches_label);
        errors += usize::from(!ok);
        let at = fired.as_ref().map_or(n, |f| f.0);
        println!("{id} {label}@{at} {} {got:?} | {text}", if ok { "ok" } else { "MISMATCH" });
    }
    if cases == 0 {
        return Err("empty file".into());
    }
    let early = reverted + left;
    println!(
        "{cases} cases, {partials} partial fires, {reverted} wrong reverted, {left} wrong left applied, {} correct early (including {extended} extended, {timing} identical before minimum), {lost} lost texts, {errors} final mismatches",
        partials - early
    );
    Ok((reverted, left, lost))
}
fn rate(n: usize, d: usize) -> String {
    if d == 0 {
        "-".into()
    } else {
        format!("{:.2}%", 100. * n as f64 / d as f64)
    }
}
fn allowed(intent: &Intent, spec: &str) -> bool {
    spec.strip_prefix("allow ")
        .and_then(|s| s.split_once(' '))
        .is_some_and(|(class, params_spec)| intent.class() == class && params(intent, params_spec))
}
fn eval(data: &str) -> Result<(), String> {
    let ctx = base_ctx();
    let mut counts = BTreeMap::<&str, [usize; 3]>::new();
    let mut rows = vec![];
    let (mut negatives, mut fp) = (0, 0);
    for line in data.lines().filter(|s| !s.is_empty() && !s.starts_with('#')) {
        let mut parts = line.splitn(3, '\t');
        let want = parts.next().unwrap();
        let phrase = parts.next().ok_or("expected CLASS<TAB>TEXT")?;
        let spec = parts.next().unwrap_or("");
        rows.push(phrase);
        let parsed = parse(phrase, &ctx);
        let (got, ok) = match &parsed {
            Parsed::Intent { intent, .. } => (intent.class(), params(intent, spec)),
            _ => ("-", true),
        };
        if want == "-" {
            negatives += 1;
            if let Parsed::Intent { intent, .. } = &parsed
                && allowed(intent, spec)
            {
                println!("accepted alternative {intent:?}: {phrase}");
                continue;
            }
            if got != "-" {
                fp += 1
            }
        } else {
            counts.entry(want).or_default()[1] += 1
        }
        if got != "-" {
            counts.entry(got).or_default()[2] += 1
        }
        if got != want || !ok {
            println!("expected {want} {spec}, got {parsed:?}: {phrase}")
        } else if got != "-" {
            counts.entry(got).or_default()[0] += 1
        }
    }
    if rows.is_empty() {
        return Err("empty file".into());
    }
    let mut totals = [0; 3];
    println!("class         hits expected predicted precision recall");
    for (class, values) in counts {
        for i in 0..3 {
            totals[i] += values[i]
        }
        let [hit, want, got] = values;
        println!("{class:12} {hit:5} {want:8} {got:9} {:>9} {:>7}", rate(hit, got), rate(hit, want))
    }
    let [hit, want, got] = totals;
    println!(
        "overall {hit}/{want}, precision {}, recall {}, negative false positives {fp}/{negatives}",
        rate(hit, got),
        rate(hit, want)
    );
    let n = rows.len() * 100;
    let start = Instant::now();
    for _ in 0..100 {
        for text in &rows {
            std::hint::black_box(parse(std::hint::black_box(text), &ctx));
        }
    }
    println!("{n} parses, mean {:.3} us", start.elapsed().as_secs_f64() * 1e6 / n as f64);
    Ok(())
}

#[derive(Default)]
struct Helpers(Vec<(Child, String)>);
impl Drop for Helpers {
    fn drop(&mut self) {
        for (child, _) in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
impl Helpers {
    fn windows(&mut self) -> Result<Vec<ops::WindowInfo>, String> {
        let start = Instant::now();
        loop {
            let r = ops::list_windows();
            let mut windows = r.value;
            for (child, _) in &mut self.0 {
                if child.try_wait().map_err(|e| e.to_string())?.is_some() {
                    return Err("Helper exited".into());
                }
            }
            windows.retain(|w| self.0.iter().any(|(child, title)| child.id() == w.pid && *title == w.title));
            if windows.len() == 2 && windows[0].pid != windows[1].pid {
                return Ok(windows);
            }
            if start.elapsed() > Duration::from_secs(4) {
                return Err(format!("Helpers unavailable: {:?}", r.status));
            }
            std::thread::sleep(Duration::from_millis(15))
        }
    }
}
fn selftest() -> Result<(), String> {
    let mut helpers = Helpers::default();
    for i in 1..=2 {
        let title = format!(
            "Skyclimb intent test {} {}",
            std::process::id(),
            if i == 1 { "amber" } else { "indigo" }
        );
        let child = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .args(["helper", &title])
            .env_remove("SKYCLIMB_TEST_DESKTOP")
            .spawn()
            .map_err(|e| e.to_string())?;
        helpers.0.push((child, title))
    }
    let mut session = Session::default();
    let ids = |ws: &[ops::WindowInfo]| ws.iter().map(|w| (w.hwnd, w.pid)).collect::<Vec<_>>();
    let owned = ids(&helpers.windows()?);
    session.allowed = Some(owned.clone());
    let monitors = ops::monitors().value;
    let mut ctx = Context::default();
    ctx.add_title("amber");
    ctx.add_title("indigo");
    let mut exercise = |prefix: &str, text: &str| -> Result<Settlement, String> {
        let mut stream = Stream::default();
        let Some(Parsed::Intent { intent, .. }) = parse_stream(&mut stream, prefix, &ctx, 320, 320, false) else {
            return Err(prefix.into());
        };
        let early = session.speculate(&intent);
        if !matches!(early.result, ResultKind::Done) {
            return Err(early.line);
        }
        let settled = session.settle(text, &ctx, &|_| true).ok_or("missing settlement")?;
        println!(
            "{prefix} -> {text}: {} (early {} us, revert {} us, redo/extend {} us)",
            settled.line,
            early.elapsed_us,
            settled.revert_us,
            settled.replacement.as_ref().map_or(0, |(_, o)| o.elapsed_us)
        );
        Ok(settled)
    };
    let tile = exercise("put amber on the left", "put amber on the left and indigo on the right")?;
    let tiled = helpers.windows()?;
    if !matches!(
        tile.replacement,
        Some((
            Intent::Tile { .. },
            Outcome {
                result: ResultKind::Done,
                ..
            }
        ))
    ) || !tiled.iter().all(|w| {
        let zone = if w.title.ends_with("amber") { Zone::Left } else { Zone::Right };
        w.monitor == tiled[0].monitor && w.state == ops::Show::Normal && w.frame == zone.rect(monitors[w.monitor].work)
    }) {
        return Err(format!("incorrect tile {tiled:?}"));
    }
    let cancel = exercise("maximize amber", "maximize amber actually leave it")?;
    if !cancel
        .handoff
        .is_some_and(|h| h.reverted && h.remaining.is_none() && h.transcript == "maximize amber actually leave it")
        || !helpers
            .windows()?
            .iter()
            .all(|w| tiled.iter().any(|a| w.hwnd == a.hwnd && w.frame == a.frame && w.state == a.state))
    {
        return Err("maximize rollback failed".into());
    }
    let undo = exercise("undo the last layout", "undo the last layout actually leave it")?;
    if !undo.handoff.is_some_and(|h| h.reverted)
        || !helpers
            .windows()?
            .iter()
            .all(|w| tiled.iter().any(|a| w.hwnd == a.hwnd && w.frame == a.frame && w.state == a.state))
    {
        return Err("undo rollback failed".into());
    }
    let redo = exercise("maximize amber", "maximize indigo")?;
    if !matches!(
        redo.replacement,
        Some((
            Intent::State { .. },
            Outcome {
                result: ResultKind::Done,
                ..
            }
        ))
    ) || !helpers
        .windows()?
        .iter()
        .all(|w| (w.state == ops::Show::Maximized) == w.title.ends_with("indigo"))
    {
        return Err("redo failed".into());
    }
    for _ in 0..2 {
        if !matches!(execute(&Intent::UndoLayout, &mut session).result, ResultKind::Done) {
            return Err("undo failed".into());
        }
    }
    if session.undo_depth() != 0 {
        return Err("unexpected undo depth".into());
    }
    let mut split = vec![];
    for (step, phrase) in ["split these two", "maximize this", "put it back", "move this to the other monitor"]
        .iter()
        .enumerate()
    {
        let before = helpers.windows()?;
        if !ids(&before).iter().all(|id| owned.contains(id)) {
            return Err("Helper identity changed".into());
        }
        let Parsed::Intent { intent, .. } = parse(phrase, &Context::default()) else {
            return Err(phrase.to_string());
        };
        let out = execute(&intent, &mut session);
        println!("{phrase}: {:?} · {} · {} us", out.result, out.line, out.elapsed_us);
        if !matches!(out.result, ResultKind::Done | ResultKind::NoChange) {
            return Err(out.line);
        }
        let start = Instant::now();
        loop {
            let ws = helpers.windows()?;
            let current = ws.iter().find(|w| w.hwnd == before[0].hwnd).ok_or("Lost helper")?;
            let ok = match step {
                0 => monitors.get(current.monitor).is_some_and(|m| {
                    ws.iter().all(|w| {
                        let expected = if w.hwnd == current.hwnd { Zone::Left } else { Zone::Right }.rect(m.work);
                        let r = w.frame;
                        [
                            r.left.abs_diff(expected.left),
                            r.top.abs_diff(expected.top),
                            r.right.abs_diff(expected.right),
                            r.bottom.abs_diff(expected.bottom),
                        ]
                        .into_iter()
                        .all(|d| d <= 1)
                    })
                }),
                1 => current.state == ops::Show::Maximized,
                2 => ws
                    .iter()
                    .all(|w| w.state == ops::Show::Normal && split.contains(&(w.hwnd, w.frame))),
                _ => {
                    if monitors.len() == 1 {
                        matches!(out.result, ResultKind::NoChange)
                    } else {
                        current.monitor != before[0].monitor
                    }
                }
            };
            if ok {
                if step == 0 {
                    split = ws.iter().map(|w| (w.hwnd, w.frame)).collect()
                }
                break;
            }
            if start.elapsed() > Duration::from_millis(500) {
                return Err(format!("Verification failed: {phrase} {ws:?}"));
            }
            std::thread::sleep(Duration::from_millis(10))
        }
    }
    println!("PASS · {} monitor(s)", monitors.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_params() {
        for (phrase, good, bad) in [
            ("snap chrome left third", "named:chrome zone:left_third", "named:chrome zone:left"),
            ("switch to file explorer", "named:file explorer", "named:file"),
            (
                "scroll down a little",
                "direction:down amount:little",
                "direction:down amount:normal",
            ),
            ("open notepad++", "app:notepad plus plus", "app:notepad"),
            (
                "split chrome and excel",
                "pair:[{named:chrome},{named:excel}]",
                "pair:[{named:excel},{named:chrome}]",
            ),
        ] {
            let Parsed::Intent { intent, .. } = parse(phrase, &Context::default()) else {
                panic!("{phrase}")
            };
            assert!(params(&intent, good));
            assert!(!params(&intent, bad));
        }
    }
    #[test]
    fn evaluator_params() {
        for line in include_str!("../evaluator.tsv")
            .lines()
            .filter(|l| !l.starts_with(['#', '-']) && !l.is_empty())
        {
            let fields = line.split('\t').collect::<Vec<_>>();
            let Parsed::Intent { intent, .. } = parse(fields[1], &Context::default()) else {
                panic!("{line}")
            };
            assert!(params(&intent, fields[2]), "{line}");
        }
    }

    #[test]
    fn round_two_commands() {
        // The labels assume a focused text field for one-shot "type X".
        let c = Context {
            text_focused: true,
            ..Context::default()
        };
        let mut misses = Vec::new();
        for line in include_str!("../round2.tsv").lines() {
            let mut fields = line.split('\t');
            let class = fields.next().unwrap();
            let text = fields.next().unwrap();
            let spec = fields.next().unwrap_or("");
            match parse(text, &c) {
                Parsed::Intent { intent, .. } if class == "-" => assert!(allowed(&intent, spec), "{text}"),
                Parsed::Intent { intent, .. } => assert!(intent.class() == class && params(&intent, spec), "{text}"),
                _ if class != "-" => misses.push(text),
                _ => {}
            }
        }
        assert!(
            misses.iter().all(|s| matches!(
                *s,
                "move the second window to the left"
                    | "left side pe daalo chrome ko"
                    | "minimize kar do"
                    | "show the paint window"
                    | "close the second window"
                    | "thoda scroll down karo"
            )),
            "{misses:?}"
        );
    }
    #[test]
    fn round_two_compounds() {
        for line in include_str!("../round2-compounds.txt").lines().filter(|s| !s.starts_with('#')) {
            let mut fields = line.split(" ## ");
            let text = fields.next().unwrap();
            if let Parsed::Intent {
                intent,
                remainder,
                transcript,
                ..
            } = parse(text, &Context::default())
            {
                assert_eq!(fields.next(), Some("ok"), "{text}");
                let (class, spec) = fields.next().unwrap().split_once(' ').unwrap();
                assert_eq!(intent.class(), class);
                assert!(params(&intent, spec), "{text}");
                if class != "tile" {
                    assert_eq!(transcript.as_deref(), Some(text));
                    assert!(remainder.is_some(), "{text}");
                }
            }
        }
    }

    #[test]
    fn hands_free_hesitations() {
        for pause in [180, 320, 400, 650] {
            let (_, left, lost) = stream_eval(include_str!("../hands-stream.tsv"), Some(pause)).unwrap();
            assert_eq!((left, lost), (0, 0));
        }
    }
    #[test]
    fn hesitation_settlements() {
        for (ms, round2, untuned) in [(150, 0, 0), (200, 12, 5), (300, 12, 5), (400, 30, 9)] {
            assert_eq!(stream_eval(include_str!("../round2-stream.txt"), Some(ms)).unwrap(), (round2, 0, 0));
            assert_eq!(
                stream_eval(include_str!("../round3-stream.txt"), Some(ms)).unwrap(),
                (untuned, 0, 0)
            );
        }
    }
    #[test]
    fn uninterrupted_round_two() {
        assert_eq!(stream_eval(include_str!("../round2-stream.txt"), None).unwrap(), (0, 0, 0));
        let custom = "x\t-\t\t99\tfocus chrome tomorrow\t0,180,0";
        assert_eq!(stream_eval(custom, None).unwrap(), (1, 0, 0));
        assert_eq!(stream_eval(custom, Some(179)).unwrap(), (0, 0, 0));
    }
}
