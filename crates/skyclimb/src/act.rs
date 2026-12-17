//! The MCP tools' engine: window listing, snapshots and verified actions.
//!
//! Synchronous on purpose: every UIA call goes to the worker thread with a bounded timeout,
//! and `serve.rs` runs these methods on a blocking task with its own outer deadline.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::thread;
use std::time::{Duration, Instant};

use crate::diff::{self, RefLine};
use crate::log::{RunLog, V};
use crate::outline::{self, Key, Line, quote};
use crate::pointer::{self, ActPointer, Pointer};
use crate::session::{Lookup, Session, Win, WinId, parse_ref, ref_lines};
use crate::sys::uia::{Acquired, Dispatch, Limits, Node, Pattern, RunError, Strategy, Worker, normalize_newlines};
use crate::sys::win32::{self, Hwnd};

/// A single read or act job on the UIA thread may take this long before we give up on it.
pub const JOB_TIMEOUT: Duration = Duration::from_secs(5);
/// Re-read offsets after dispatch, in ms. Stop at two equal consecutive reads or the last offset.
const SETTLE_MS: &[u64] = &[25, 60, 120, 250, 500, 750, 1000];
/// More changed lines than this and the act result is a full outline.
const MAX_DIFF_LINES: usize = 40;

const LIMITS: Limits = Limits {
    node_budget: 5000,
    deadline: Duration::from_millis(3000),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Click,
    SetValue,
    Toggle,
    Select,
    Expand,
    Collapse,
    Focus,
}

impl Op {
    pub fn parse(s: &str) -> Result<Op, String> {
        Ok(match s {
            "click" => Op::Click,
            "set_value" => Op::SetValue,
            "toggle" => Op::Toggle,
            "select" => Op::Select,
            "expand" => Op::Expand,
            "collapse" => Op::Collapse,
            "focus" => Op::Focus,
            _ => return Err(format!("unknown op {s:?}")),
        })
    }
}

const CHECKBOX: i32 = 50002;
const COMBOBOX: i32 = 50003;
const LISTITEM: i32 = 50007;
const MENUITEM: i32 = 50011;
const RADIO: i32 = 50013;
const TAB: i32 = 50019;
const TREEITEM: i32 = 50024;
const DATAITEM: i32 = 50029;
const SPLITBUTTON: i32 = 50031;

/// Picks the one pattern call for `op` from the element's current state. No fallbacks after dispatch.
pub fn choose(op: Op, value: Option<&str>, n: &Node) -> Result<Pattern, String> {
    let need = |ok: bool, what: &str| {
        if ok {
            Ok(())
        } else {
            Err(format!("no {what} pattern on this element"))
        }
    };
    Ok(match op {
        Op::Click => {
            let ct = n.control_type;
            if ct == CHECKBOX && n.has_toggle {
                Pattern::Toggle
            } else if matches!(ct, RADIO | LISTITEM | TAB | TREEITEM | DATAITEM) && n.has_selection_item {
                Pattern::Select
            } else if matches!(ct, COMBOBOX | MENUITEM | SPLITBUTTON) && n.has_expand && !n.has_invoke {
                if n.expand == Some(1) { Pattern::Collapse } else { Pattern::Expand }
            } else if n.has_invoke {
                Pattern::Invoke
            } else if n.has_toggle {
                Pattern::Toggle
            } else if n.has_selection_item {
                Pattern::Select
            } else if n.has_expand {
                if n.expand == Some(1) { Pattern::Collapse } else { Pattern::Expand }
            } else {
                return Err("no Invoke, Toggle, SelectionItem or ExpandCollapse pattern on this element".into());
            }
        }
        Op::SetValue => {
            need(n.has_value, "Value")?;
            Pattern::SetValue(value.ok_or("set_value needs value")?.to_string())
        }
        Op::Toggle => {
            need(n.has_toggle, "Toggle")?;
            Pattern::Toggle
        }
        Op::Select => {
            need(n.has_selection_item, "SelectionItem")?;
            Pattern::Select
        }
        Op::Expand => {
            need(n.has_expand, "ExpandCollapse")?;
            Pattern::Expand
        }
        Op::Collapse => {
            need(n.has_expand, "ExpandCollapse")?;
            Pattern::Collapse
        }
        Op::Focus => Pattern::Focus,
    })
}

/// Some(true/false) when the pattern has a readable postcondition, None when it has none
/// (Invoke) or it cannot be read (password field).
pub fn postcondition(p: &Pattern, pre: &Node, now: &Node) -> Option<bool> {
    match p {
        Pattern::Invoke => None,
        Pattern::SetValue(_) if now.password => None,
        Pattern::SetValue(v) => Some(now.value.as_deref().map(normalize_newlines) == Some(normalize_newlines(v))),
        Pattern::Toggle => Some(now.toggle.is_some() && now.toggle != pre.toggle),
        Pattern::Select => Some(now.selected),
        Pattern::Expand => Some(now.expand == Some(1)),
        Pattern::Collapse => Some(now.expand == Some(0)),
        Pattern::Focus => Some(now.focused),
    }
}

/// The node with this identity, only if exactly one matches.
fn find<'a>(nodes: &'a [Node], key: &Key) -> Option<&'a Node> {
    let mut it = nodes.iter().filter(|n| n.control_type == key.1 && n.runtime_id == key.0);
    let first = it.next()?;
    it.next().is_none().then_some(first)
}

/// What settle compares between consecutive reads.
fn signature(a: &Acquired, lines: &[Line]) -> (bool, Vec<(Key, usize, String)>) {
    (a.partial, lines.iter().map(|l| (l.key.clone(), l.depth, l.body.clone())).collect())
}

pub struct Engine {
    session: Session,
    worker: Worker,
    log: Option<RunLog>,
    pointer: Pointer,
}

/// Patterns that read as a click get the pointer's click ring; set_value and focus do not.
fn click_like(p: &Pattern) -> bool {
    matches!(
        p,
        Pattern::Invoke | Pattern::Toggle | Pattern::Select | Pattern::Expand | Pattern::Collapse
    )
}

/// ` +ptr 140ms` when the pointer moved for this act: its animation time, for information only.
fn ptr_note(ap: &ActPointer) -> String {
    match (ap.used && ap.calls > 0, ap.anim_ms) {
        (false, _) => String::new(),
        (true, Some(a)) => format!(" +ptr {}ms", a.round() as u64),
        (true, None) => " +ptr moving".into(),
    }
}

fn respawn(worker: &mut Worker) -> String {
    match Worker::spawn(2000, 5000) {
        Ok(w) => {
            *worker = w;
            String::new()
        }
        Err(e) => format!("; UIA thread restart failed: {e}"),
    }
}

/// One subtree read with the job timeout. On timeout the stuck UIA thread is abandoned.
fn read(worker: &mut Worker, h: Hwnd) -> Result<Acquired, String> {
    match worker.run(JOB_TIMEOUT, move |u| u.acquire(h, Strategy::Subtree, LIMITS)) {
        Ok(r) => r,
        Err(RunError::Timeout) => Err(format!("read timed out after {} s{}", JOB_TIMEOUT.as_secs(), respawn(worker))),
        Err(RunError::WorkerGone) => Err(format!("UIA thread gone{}", respawn(worker))),
    }
}

fn header(w: &Win, title: &str, partial: bool) -> String {
    format!("w{} r{} {}{}\n", w.n, w.rev, quote(title), if partial { " partial" } else { "" })
}

fn ms(d: Duration) -> u128 {
    d.as_millis()
}

impl Engine {
    pub fn new(log: Option<RunLog>, pointer: pointer::Settings) -> Result<Engine, String> {
        Ok(Engine {
            session: Session::default(),
            worker: Worker::spawn(2000, 5000)?,
            log,
            pointer: Pointer::new(pointer),
        })
    }

    fn record(&mut self, fields: &[(&str, V)]) {
        if let Some(l) = self.log.as_mut() {
            l.record(fields);
            l.flush();
        }
    }

    pub fn windows(&mut self, filter: Option<&str>) -> String {
        let t = Instant::now();
        let f = filter.map(|s| s.to_lowercase()).filter(|s| !s.is_empty());
        let mut out = String::new();
        let mut count = 0u64;
        for h in win32::top_level_windows() {
            let w = win32::info(h);
            if !w.is_app_window() || w.title_len == 0 {
                continue;
            }
            let title = win32::title(h);
            let process = win32::app_process(&w);
            if let Some(f) = &f
                && !title.to_lowercase().contains(f)
                && !process.to_lowercase().contains(f)
            {
                continue;
            }
            let n = self.session.register(WinId::of(h));
            let _ = writeln!(out, "w{n} {} {process}", quote(&title));
            count += 1;
        }
        if out.is_empty() {
            out.push_str("no windows\n");
        }
        self.record(&[
            ("op", V::S("windows")),
            ("lines", V::U(count)),
            ("us", V::U(t.elapsed().as_micros() as u64)),
        ]);
        out
    }

    pub fn snapshot(&mut self, window: &str) -> Result<String, String> {
        let t = Instant::now();
        let Engine { session, worker, .. } = self;
        let win = session.win(window)?;
        if !win.id.alive() {
            return Err(format!("w{} is gone", win.n));
        }
        let acq = read(worker, win.id.hwnd)?;
        let lines = outline::lines(&acq.nodes);
        let (refs, _) = win.refs.assign(&lines, !acq.partial);
        win.rev += 1;
        win.last = Some(ref_lines(&lines, &refs));
        win.revalidate = false;
        let mut out = header(win, &win32::title(win.id.hwnd), acq.partial);
        out.push_str(&outline::render_refs(&lines, &refs));
        let (n_lines, partial) = (lines.len() as u64, acq.partial);
        self.record(&[
            ("op", V::S("snapshot")),
            ("nodes", V::U(acq.nodes.len() as u64)),
            ("lines", V::U(n_lines)),
            ("partial", V::B(partial)),
            ("acquire_us", V::U(acq.total_us)),
            ("us", V::U(t.elapsed().as_micros() as u64)),
        ]);
        Ok(out)
    }

    pub fn act(&mut self, window: &str, eref: &str, op: &str, value: Option<String>) -> Result<String, String> {
        let t0 = Instant::now();
        let op = Op::parse(op)?;
        let r = parse_ref(eref)?;
        let Engine {
            session, worker, pointer, ..
        } = self;
        let win = session.win(window)?;
        let wn = win.n;
        if !win.id.alive() {
            return Err(format!("w{wn} is gone"));
        }
        if win.revalidate {
            return Err(format!(
                "refs in w{wn} need re-validation after a timed-out act: snapshot w{wn} first"
            ));
        }
        let key = match win.refs.lookup(r) {
            Lookup::Live(k) => k.clone(),
            Lookup::Retired => return Err(format!("stale e{r}")),
            Lookup::Unknown => return Err(format!("unknown e{r} in w{wn}: snapshot first")),
        };
        if key.0.is_empty() {
            return Err(format!("e{r} has no RuntimeId, so it cannot be re-found safely"));
        }
        let h = win.id.hwnd;
        let pid = win.id.pid;
        let windows_before: HashSet<Hwnd> = win32::top_level_windows().into_iter().collect();
        let rev0 = win.rev;

        // The pointer starts toward the last known rect now, in parallel with the fresh read below.
        let (plan, mut ap) = match win.refs.meta(r) {
            Some(m) => pointer.begin(Some(m.rect), &m.label),
            None => pointer.begin(None, ""),
        };
        // Engine time excludes anything the pointer held the act up for (first start, deliberate wait).
        let eng = |ap: &ActPointer| ms(t0.elapsed().saturating_sub(ap.block));

        let (rid, ct) = key.clone();
        let v = value.clone();
        let job = worker.run(JOB_TIMEOUT, move |u| {
            u.act(
                h,
                &rid,
                ct,
                LIMITS,
                move |n| choose(op, v.as_deref(), n),
                move |n: &Node| plan.map(|p| p.before_dispatch(n.rect, n.offscreen)),
            )
        });
        let ar = match job {
            Ok(Ok(mut ar)) => {
                let pulse = matches!(&ar.dispatch, Dispatch::Sent { pattern, result, .. }
                    if click_like(pattern) && !matches!(result, Err((_, true))));
                pointer.after(&mut ap, ar.hook.take().flatten(), pulse);
                ar
            }
            Ok(Err(e)) => {
                pointer.after(&mut ap, None, false);
                return Err(e);
            }
            Err(e) => {
                pointer.after(&mut ap, None, false);
                let note = respawn(worker);
                win.revalidate = true;
                let why = match e {
                    RunError::Timeout => format!("act timed out after {} s", JOB_TIMEOUT.as_secs()),
                    RunError::WorkerGone => "UIA thread gone".into(),
                };
                return Ok(format!(
                    "w{wn} r{rev0} unknown {}ms\n{why}; the call may still take effect{note}. Refs in w{wn} need re-validation: snapshot before the next act.\n",
                    eng(&ap)
                ));
            }
        };
        // The fresh read also refreshes the ref table.
        let pre_lines = outline::lines(&ar.pre.nodes);
        win.refs.assign(&pre_lines, !ar.pre.partial);

        let (pattern, sent_err, dispatch_us) = match ar.dispatch {
            Dispatch::Stale => return Err(format!("stale e{r}")),
            Dispatch::Ambiguous(k) => return Err(format!("e{r} is ambiguous now ({k} elements match); snapshot again")),
            Dispatch::NotSent(why) => return Ok(format!("w{wn} r{rev0} failed {}ms\n{why}; nothing was sent\n", eng(&ap))),
            Dispatch::Sent {
                pattern,
                result: Err((msg, true)),
                ..
            } => {
                return Ok(format!("w{wn} r{rev0} failed {}ms\n{} refused: {msg}\n", eng(&ap), pattern.route()));
            }
            Dispatch::Sent {
                pattern,
                result,
                dispatch_us,
            } => (pattern, result.err().map(|(m, _)| m), dispatch_us),
        };
        let pre_node = ar.node.unwrap_or_default();
        let t_dispatch = Instant::now();

        // Settle: bounded re-reads; stop at two equal consecutive reads (and the postcondition, if any, holds).
        let mut notes: Vec<String> = Vec::new();
        let mut last: Option<(Acquired, Vec<Line>)> = None;
        let mut prev_sig = None;
        let mut reads = 0u64;
        for &off in SETTLE_MS {
            let due = Duration::from_millis(off);
            if let Some(wait) = due.checked_sub(t_dispatch.elapsed()) {
                thread::sleep(wait);
            }
            if !win32::is_window(h) {
                break;
            }
            let acq = match read(worker, h) {
                Ok(a) => a,
                Err(e) => {
                    notes.push(format!("settle read failed: {e}"));
                    break;
                }
            };
            reads += 1;
            let lines = outline::lines(&acq.nodes);
            let sig = signature(&acq, &lines);
            let post_ok = find(&acq.nodes, &key).and_then(|n| postcondition(&pattern, &pre_node, n)) != Some(false);
            let stable = prev_sig.as_ref() == Some(&sig);
            prev_sig = Some(sig);
            last = Some((acq, lines));
            if stable && post_ok {
                break;
            }
        }
        let settle = t_dispatch.elapsed();
        pointer.finish(&mut ap);

        if !win.id.alive() {
            let status = if sent_err.is_some() { "unknown" } else { "dispatched" };
            return Ok(format!(
                "w{wn} r{rev0} {status} {}ms{} closed\nthe window closed after {}\n",
                eng(&ap),
                ptr_note(&ap),
                pattern.route()
            ));
        }
        let Some((acq, lines)) = last else {
            notes.push("no read after dispatch".into());
            return Ok(format!("w{wn} r{rev0} unknown {}ms\n{}\n", eng(&ap), notes.join("\n")));
        };

        let now = find(&acq.nodes, &key);
        let status = match (&sent_err, now.and_then(|n| postcondition(&pattern, &pre_node, n))) {
            (Some(e), _) => {
                notes.push(format!("{} returned an error: {e}", pattern.route()));
                "unknown"
            }
            (None, Some(true)) => "verified",
            (None, Some(false)) => "failed",
            (None, None) => {
                if now.is_none() && pattern != Pattern::Invoke {
                    notes.push(format!("e{r} is gone after the action; postcondition not checked"));
                }
                "dispatched"
            }
        };

        let (refs, _) = win.refs.assign(&lines, !acq.partial);
        let cur = ref_lines(&lines, &refs);
        let prev: Option<Vec<RefLine>> = win.last.take();
        win.rev += 1;
        let rev1 = win.rev;
        let d = prev.as_ref().map(|p| diff::diff(p, &cur, !acq.partial));
        win.last = Some(cur);

        let full = d.as_ref().is_none_or(|d| d.len() > MAX_DIFF_LINES);
        let mut out = format!(
            "w{wn} r{rev0}\u{2192}r{rev1} {status} {}ms{}{}{}\n",
            eng(&ap),
            ptr_note(&ap),
            if acq.partial { " partial" } else { "" },
            if full { " full" } else { "" }
        );
        let changed = d.as_ref().map_or(lines.len(), |d| d.len());
        match (&d, full) {
            (Some(d), false) => {
                let mut marks: Vec<(usize, char)> = d.added.iter().map(|&i| (i, '+')).collect();
                marks.extend(d.changed.iter().map(|&i| (i, '~')));
                marks.sort_unstable();
                for (i, m) in marks {
                    let _ = writeln!(out, "{m} e{} {}", refs[i], lines[i].shown);
                }
                for r in &d.removed {
                    let _ = writeln!(out, "- e{r}");
                }
            }
            _ => out.push_str(&outline::render_refs(&lines, &refs)),
        }
        // New top-level windows of the same process (a dialog opened by the action).
        for nh in win32::top_level_windows() {
            if windows_before.contains(&nh) || win32::window_pid(nh) != pid {
                continue;
            }
            let info = win32::info(nh);
            if !info.visible || info.cloaked || info.tool || info.title_len == 0 {
                continue;
            }
            let title = win32::title(nh);
            let process = win32::app_process(&info);
            let n = session.register(WinId::of(nh));
            let _ = writeln!(out, "+ w{n} {} {process} (new window)", quote(&title));
        }
        for n in &notes {
            let _ = writeln!(out, "note: {n}");
        }
        self.record(&[
            ("op", V::S("act")),
            ("pattern", V::S(pattern.route())),
            ("status", V::S(status)),
            ("changed", V::U(changed as u64)),
            ("full", V::B(full)),
            ("dispatch_us", V::U(dispatch_us)),
            ("settle_reads", V::U(reads)),
            ("settle_us", V::U(settle.as_micros() as u64)),
            // Engine time (pointer holds excluded) and the whole call, so engine latency stays comparable.
            ("us", V::U(t0.elapsed().saturating_sub(ap.block).as_micros() as u64)),
            ("wall_us", V::U(t0.elapsed().as_micros() as u64)),
            ("ptr", V::S(self.pointer.mode().name())),
            ("ptr_calls", V::U(ap.calls)),
            ("ptr_block_us", V::U(ap.block.as_micros() as u64)),
            ("ptr_anim_us", ap.anim_ms.map_or(V::Null, |a| V::U((a * 1000.0) as u64))),
            ("ptr_superseded", V::B(ap.superseded)),
            ("ptr_corrected", V::B(ap.corrected)),
            ("ptr_wait_timeout", V::B(ap.wait_timed_out)),
            ("ptr_hit", ap.hit.map_or(V::Null, V::B)),
            ("ptr_off_px", ap.off_px.map_or(V::Null, V::U)),
            ("ptr_errors", V::U(ap.errors)),
            ("ptr_errors_total", V::U(self.pointer.errors)),
        ]);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(ct: i32) -> Node {
        Node {
            control_type: ct,
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn click_picks_proper_pattern() {
        let mut cb = node(CHECKBOX);
        cb.has_toggle = true;
        cb.has_invoke = true;
        assert_eq!(choose(Op::Click, None, &cb), Ok(Pattern::Toggle));
        let mut b = node(50000);
        b.has_invoke = true;
        assert_eq!(choose(Op::Click, None, &b), Ok(Pattern::Invoke));
        let mut li = node(LISTITEM);
        li.has_selection_item = true;
        assert_eq!(choose(Op::Click, None, &li), Ok(Pattern::Select));
        let mut combo = node(COMBOBOX);
        combo.has_expand = true;
        combo.expand = Some(0);
        assert_eq!(choose(Op::Click, None, &combo), Ok(Pattern::Expand));
        assert!(choose(Op::Click, None, &node(50020)).is_err());
        assert!(choose(Op::SetValue, Some("x"), &b).is_err());
    }

    #[test]
    fn postconditions() {
        let mut pre = node(CHECKBOX);
        pre.toggle = Some(0);
        let mut now = pre.clone();
        assert_eq!(postcondition(&Pattern::Toggle, &pre, &now), Some(false));
        now.toggle = Some(1);
        assert_eq!(postcondition(&Pattern::Toggle, &pre, &now), Some(true));
        assert_eq!(postcondition(&Pattern::Invoke, &pre, &now), None);
        let mut e = node(50004);
        e.value = Some("a\r\nb".into());
        assert_eq!(postcondition(&Pattern::SetValue("a\nb".into()), &pre, &e), Some(true));
        e.password = true;
        assert_eq!(postcondition(&Pattern::SetValue("a\nb".into()), &pre, &e), None);
    }
}
