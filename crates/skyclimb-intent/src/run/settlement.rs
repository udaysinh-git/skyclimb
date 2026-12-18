use super::*;

type Id = (Hwnd, u32);
fn id(w: &WindowInfo) -> Id {
    (w.hwnd, w.pid)
}
fn foreground(v: &[WindowInfo]) -> Option<Id> {
    v.iter().find(|w| w.is_foreground).map(id)
}

pub(super) struct Pending {
    fired: Intent,
    line: String,
    depth: usize,
    pub(super) undone: Option<(Instant, Vec<Saved>)>,
    pub(super) inverse: Vec<Saved>,
    pub(super) focus: Option<Id>,
    prior: Option<Id>,
    after: Vec<WindowInfo>,
    done: bool,
}

pub(super) fn foreground_unchanged(p: &Pending) -> bool {
    p.prior.is_some() && foreground(&ops::list_windows().value) == p.prior
}

#[derive(Debug, Serialize)]
pub struct Handoff {
    pub transcript: String,
    pub fired: Intent,
    pub reverted: bool,
    pub remaining: Option<String>,
    /// Current observed placement and focus on failed rollback, if still visible.
    pub affected: Vec<WindowInfo>,
}
#[derive(Debug, Serialize)]
pub struct Settlement {
    pub line: String,
    pub handoff: Option<Handoff>,
    /// A replacement was dispatched once. Handle approval/engine results as usual.
    pub replacement: Option<(Intent, Outcome)>,
    /// The speculation was reverted and the final words are an intent this session must not run
    /// locally (not a reversible layout command, or the window in front is not the one the user
    /// saw): route it through the normal dispatcher, which applies the engine's policy.
    pub forward: Option<Intent>,
    pub revert_us: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    Keep,
    Extend,
    Replace,
    Forward,
}

/// Pure decision shared with replay. Extension still requires live identity and geometry checks.
pub fn plan(fired: &Intent, parsed: &Parsed) -> Plan {
    let Parsed::Intent {
        intent, remainder: None, ..
    } = parsed
    else {
        return Plan::Forward;
    };
    if fired == intent {
        return Plan::Keep;
    }
    if let (
        Intent::Snap { window, zone },
        Intent::Tile {
            windows: Windows::Pair(left, right),
            layout: Layout::SideBySide,
        },
    ) = (fired, intent)
        && ((*zone == Zone::Left && window == left) || (*zone == Zone::Right && window == right))
    {
        return Plan::Extend;
    }
    Plan::Replace
}

impl Session {
    /// Execute one early desktop release. Pair every accepted call with settle.
    pub fn speculate(&mut self, intent: &Intent) -> Outcome {
        if self.pending.is_some() || !intent.can_speculate() {
            return Outcome {
                result: ResultKind::Refused,
                line: "Cannot speculate".into(),
                elapsed_us: 0,
            };
        }
        let start = Instant::now();
        let prior = if matches!(intent, Intent::Focus { .. }) {
            foreground(&ops::list_windows().value).filter(|&(h, p)| self.allows(h, p))
        } else {
            None
        };
        self.pending = Some(Pending {
            fired: intent.clone(),
            line: String::new(),
            depth: self.undo.len(),
            undone: None,
            inverse: vec![],
            focus: None,
            prior,
            after: vec![],
            done: false,
        });
        let mut out = if matches!(intent, Intent::Focus { .. }) && prior.is_none() {
            Outcome {
                result: ResultKind::Refused,
                line: "No restorable foreground window".into(),
                elapsed_us: 0,
            }
        } else {
            perform(intent, self, Options::default())
        };
        let p = self.pending.as_mut().unwrap();
        p.done = matches!(out.result, ResultKind::Done);
        p.line = out.line.clone();
        if self.undo.len() > p.depth {
            p.inverse = self.undo.last().unwrap().1.clone();
        }
        if !p.inverse.is_empty() {
            p.after = ops::list_windows()
                .value
                .into_iter()
                .filter(|w| p.inverse.iter().any(|s| id(w) == (s.hwnd, s.pid)))
                .collect();
        }
        out.elapsed_us = start.elapsed().as_micros() as u64;
        out
    }

    /// A speculation that the caller cancelled (a stop, a cancel): forgotten without settling. What
    /// it changed stays, with its undo entry, so "undo" still reverts it.
    pub fn cancel_pending(&mut self) {
        self.pending = None;
    }

    /// Supply the full final text, including unchanged or empty hypotheses. `may_run` is asked,
    /// after the rollback, whether a replacement may run here; it runs only when it is itself a
    /// reversible layout command (`can_speculate`) and `may_run` agrees. Otherwise it comes back in
    /// `forward`.
    pub fn settle(&mut self, text: &str, ctx: &Context, may_run: &dyn Fn(&Intent) -> bool) -> Option<Settlement> {
        let p = self.pending.take()?;
        let parsed = parse(text, ctx);
        let decision = plan(&p.fired, &parsed);
        let mut result = Settlement {
            line: p.line.clone(),
            handoff: None,
            replacement: None,
            forward: None,
            revert_us: 0,
        };
        if decision == Plan::Keep {
            return Some(result);
        }
        if decision == Plan::Extend
            && p.done
            && let Parsed::Intent { intent, .. } = &parsed
            && intent.can_speculate()
            && may_run(intent)
            && let Some(out) = self.extend_pair(&p, intent)
        {
            result.line = out.line.clone();
            result.replacement = Some((intent.clone(), out));
            return Some(result);
        }
        let start = Instant::now();
        let rollback = self.rollback(&p);
        result.revert_us = start.elapsed().as_micros() as u64;
        if rollback.is_ok()
            && decision != Plan::Forward
            && let Parsed::Intent { intent, .. } = parsed
        {
            // R3-1: only a reversible layout command runs here, and only while the caller still
            // agrees (the window in front is the one the user saw). Anything else, a launch or a
            // close among them, goes back to the normal dispatcher and its policy.
            if intent.can_speculate() && may_run(&intent) {
                let out = execute(&intent, self);
                result.line = out.line.clone();
                result.replacement = Some((intent, out));
            } else {
                result.line = "Nothing remains applied".into();
                result.forward = Some(intent);
            }
        } else {
            let remaining = rollback.err().map(|why| format!("{} ({why})", p.line));
            result.line = remaining
                .as_ref()
                .map_or_else(|| "Nothing remains applied".into(), |s| format!("Could not fully revert: {s}"));
            let affected = if remaining.is_some() {
                ops::list_windows()
                    .value
                    .into_iter()
                    .filter(|w| Some(id(w)) == p.focus || p.inverse.iter().any(|s| (s.hwnd, s.pid) == id(w)))
                    .collect()
            } else {
                vec![]
            };
            result.handoff = Some(Handoff {
                affected,
                transcript: text.into(),
                fired: p.fired,
                reverted: remaining.is_none(),
                remaining,
            });
        }
        Some(result)
    }

    fn preflight(&self, p: &Pending, live: &[WindowInfo]) -> Result<(), String> {
        if let Some(target) = p.focus.filter(|_| p.done) {
            if !self.allows(target.0, target.1) || foreground(live) != Some(target) {
                return Err("focus changed".into());
            }
            if !live
                .iter()
                .any(|w| Some(id(w)) == p.prior && self.allows(w.hwnd, w.pid) && w.state != ops::Show::Minimized)
            {
                return Err("previous foreground unavailable".into());
            }
        }
        for s in &p.inverse {
            let key = (s.hwnd, s.pid);
            if !self.allows(s.hwnd, s.pid)
                || !p.after.iter().any(|a| {
                    id(a) == key
                        && live
                            .iter()
                            .any(|w| id(w) == key && w.frame == a.frame && w.state == a.state && w.monitor == a.monitor)
                })
            {
                return Err(format!("window {} changed or unavailable", s.hwnd));
            }
        }
        Ok(())
    }

    fn rollback(&mut self, p: &Pending) -> Result<(), String> {
        let focus = p.focus.filter(|_| p.done);
        if p.inverse.is_empty() && focus.is_none() {
            return if p.done { Err("missing saved placement".into()) } else { Ok(()) };
        }
        // Never use windows() here. It can synthesize a foreground for restricted sessions.
        let live = ops::list_windows().value;
        self.preflight(p, &live)?;
        if !p.inverse.is_empty() {
            let r = ops::restore_placements(&p.inverse);
            if !matches!(r.status, Status::Done | Status::NoChange) {
                return Err(format!("placement restore {:?}", r.status));
            }
            if let Some(entry) = &p.undone {
                self.undo.push(entry.clone())
            } else {
                self.undo.truncate(p.depth)
            }
        }
        if focus.is_some() {
            let (hwnd, _) = p.prior.unwrap();
            // Restoring a minimized target may already have activated the prior window.
            let latest = ops::list_windows().value;
            let current = foreground(&latest);
            if current == p.prior {
                return Ok(());
            }
            if current != focus || !latest.iter().any(|w| Some(id(w)) == p.prior && w.state != ops::Show::Minimized) {
                return Err("focus changed".into());
            }
            if !matches!(ops::focus(hwnd).status, Status::Done | Status::NoChange) {
                return Err("foreground restore refused".into());
            }
        }
        Ok(())
    }

    fn extend_pair(&mut self, p: &Pending, intent: &Intent) -> Option<Outcome> {
        let start = Instant::now();
        let Intent::Tile {
            windows: Windows::Pair(left, right),
            ..
        } = intent
        else {
            return None;
        };
        let Intent::Snap { zone, .. } = p.fired else { return None };
        let [saved] = p.inverse.as_slice() else { return None };
        let live = self.windows().ok()?;
        let a = resolve(left, &live).ok()?;
        let b = resolve(right, &live).ok()?;
        let (held, other, missing) = if zone == Zone::Left {
            (a, b, Zone::Right)
        } else {
            (b, a, Zone::Left)
        };
        let work = ops::monitors().value.get(a.monitor)?.work;
        if id(held) != (saved.hwnd, saved.pid)
            || a.hwnd == b.hwnd
            || a.monitor != b.monitor
            || held.state != ops::Show::Normal
            || held.frame != zone.rect(work)
        {
            return None;
        }
        let line = format!("{} -> left half, {} -> right half", label(a), label(b));
        let r = ops::snap(other.hwnd, missing);
        // Combine both placements into one undo, even on a constrained second snap.
        if !matches!(r.status, Status::NoChange) {
            let entry = self.undo.last_mut().unwrap();
            entry.0 = Instant::now();
            entry.1.extend(r.saved);
        }
        let (result, line) = match finish(r.status, line.clone()) {
            Ok(line) => (ResultKind::Done, line),
            Err((ResultKind::NoChange, _)) => (ResultKind::Done, line),
            Err((kind, reason)) => (kind, format!("{}; {reason}", p.line)),
        };
        Some(Outcome {
            result,
            line: line.replace(['\r', '\n'], " "),
            elapsed_us: start.elapsed().as_micros() as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_requires_same_owners_and_real_foreground() {
        let session = Session::default();
        let mut live = [1, 2, 3].map(|hwnd| WindowInfo {
            hwnd,
            pid: hwnd as u32,
            score: 100,
            title: String::new(),
            process: String::new(),
            is_foreground: hwnd == 2,
            state: ops::Show::Normal,
            monitor: 0,
            frame: ops::Rect::default(),
        });
        let pending = Pending {
            fired: Intent::Focus { window: Window::Previous },
            line: "Focused helper".into(),
            depth: 0,
            undone: None,
            inverse: vec![],
            focus: Some(id(&live[1])),
            prior: Some(id(&live[0])),
            after: vec![],
            done: true,
        };
        assert!(session.preflight(&pending, &live).is_ok());
        live[1].is_foreground = false;
        assert!(session.preflight(&pending, &live).is_err());
        live[2].is_foreground = true;
        assert!(session.preflight(&pending, &live).is_err());
        live[2].is_foreground = false;
        live[1].is_foreground = true;
        live[0].pid = 4;
        assert!(session.preflight(&pending, &live).is_err());
        live[0].pid = 1;
        live[1].pid = 5;
        assert!(session.preflight(&pending, &live).is_err());
    }

    #[test]
    fn missing_inverse_blocks_replacement_and_preserves_transcript() {
        let mut session = Session::default();
        session.speculate(&Intent::UndoLayout);
        let p = session.pending.as_mut().unwrap();
        p.done = true;
        p.line = "Restored previous layout".into();
        let text = "  copy  ";
        let s = session.settle(text, &Context::default(), &|_| true).unwrap();
        assert!(s.replacement.is_none());
        let h = s.handoff.unwrap();
        assert!(!h.reverted && h.transcript == text && h.remaining.unwrap().contains("Restored previous layout"));
    }
}
