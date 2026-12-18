use super::*;
use skyclimb_winops::{self as ops, Hwnd, Report, Saved, Status, WindowInfo};
use std::time::Instant;

pub mod settlement;
#[derive(Default)]
pub struct Session {
    pub exclude_hwnds: Vec<Hwnd>,
    pub exclude_pids: Vec<u32>,
    /// When present, restrict every window operation (including undo) to
    /// these exact handle/owner pairs and disallow launches.
    pub allowed: Option<Vec<(Hwnd, u32)>>,
    pending: Option<settlement::Pending>,
    undo: Vec<(Instant, Vec<Saved>)>,
}
#[derive(Default, Copy, Clone)]
pub struct Options {
    pub approved: bool,
}
#[derive(Debug, Serialize)]
pub enum ResultKind {
    Done,
    NoChange,
    NeedsApproval,
    NotFound,
    Refused,
    AmbiguousWindows(Vec<WindowInfo>),
    AmbiguousApps(Vec<ops::App>),
    RouteToEngine,
}
#[derive(Debug, Serialize)]
pub struct Outcome {
    pub result: ResultKind,
    pub line: String,
    pub elapsed_us: u64,
}
type Failure = (ResultKind, String);
type Action = Result<String, Failure>;
fn refused(s: impl Into<String>) -> Failure {
    (ResultKind::Refused, s.into())
}
fn missing() -> Failure {
    (ResultKind::NotFound, "Window not found".into())
}
fn finish(status: Status, line: String) -> Action {
    match status {
        Status::Done => Ok(line),
        Status::NoChange => Err((ResultKind::NoChange, format!("No change · {line}"))),
        Status::Refused(e) => Err(refused(e)),
        Status::NotFound => Err((ResultKind::NotFound, "Target not found".into())),
        Status::Ambiguous(v) => Err((ResultKind::AmbiguousApps(v), "Which app?".into())),
    }
}
fn label(w: &WindowInfo) -> String {
    let s = w.process.strip_suffix(".exe").unwrap_or(&w.process);
    if s.is_empty() {
        w.title.chars().take(28).collect()
    } else {
        s.into()
    }
}
fn zone_name(z: Zone) -> &'static str {
    use Zone::*;
    match z {
        Left => "left half",
        Right => "right half",
        Top => "top half",
        Bottom => "bottom half",
        TopLeft => "top left",
        TopRight => "top right",
        BottomLeft => "bottom left",
        BottomRight => "bottom right",
        LeftThird => "left third",
        RightThird => "right third",
        CenterThird => "center third",
        LeftTwoThirds => "left two-thirds",
        RightTwoThirds => "right two-thirds",
        Full => "full",
        Center => "center",
    }
}
impl Session {
    pub fn last_layout(&self) -> Option<Instant> {
        self.undo.last().map(|entry| entry.0)
    }
    pub fn undo_depth(&self) -> usize {
        self.undo.len()
    }
    fn allows(&self, id: Hwnd, pid: u32) -> bool {
        pid != std::process::id()
            && !self.exclude_hwnds.contains(&id)
            && !self.exclude_pids.contains(&pid)
            && self.allowed.as_ref().is_none_or(|v| v.contains(&(id, pid)))
    }
    fn windows(&self) -> Result<Vec<WindowInfo>, Failure> {
        let r = ops::list_windows();
        finish(r.status, String::new())?;
        let mut v = r.value;
        let foreground_known = v.iter().any(|w| w.is_foreground);
        v.retain(|w| self.allows(w.hwnd, w.pid));
        if let Some(i) = v.iter().position(|w| w.is_foreground) {
            let fg = v.remove(i);
            v.insert(0, fg)
        } else if foreground_known || self.allowed.is_some() {
            // A caller-excluded pop-up owns focus, or this is a restricted desktop.
            if let Some(first) = v.first_mut() {
                first.is_foreground = true;
            }
        }
        Ok(v)
    }
    fn record(&mut self, r: Report, line: String) -> Action {
        // A refused multi-window operation can still have changed some windows.
        if !r.saved.is_empty() && !matches!(r.status, Status::NoChange) {
            self.undo.push((Instant::now(), r.saved))
        }
        finish(r.status, line)
    }
    fn restore(&mut self) -> Action {
        let (_, saved) = self.undo.last().ok_or_else(|| refused("No layout to undo"))?;
        if saved.iter().any(|s| !self.allows(s.hwnd, s.pid)) {
            return Err(refused("Excluded window"));
        }
        let r = ops::restore_placements(saved);
        // Winops captures all inverses before the first write. A failed restore
        // can still have moved a prefix of the windows.
        if let Some(p) = &mut self.pending
            && r.saved.len() == saved.len()
            && r.saved.iter().zip(saved).all(|(a, b)| (a.hwnd, a.pid) == (b.hwnd, b.pid))
        {
            p.inverse = r.saved;
        }
        if matches!(r.status, Status::Done | Status::NoChange) {
            let entry = self.undo.pop();
            if let Some(p) = &mut self.pending {
                p.undone = entry;
            }
        }
        finish(r.status, "Restored previous layout".into())
    }
    fn run(&mut self, intent: &Intent, opts: Options) -> Action {
        use Intent::*;
        if matches!(intent, Hint { .. } | Edit { .. } | Configure { .. }) {
            return Err((ResultKind::RouteToEngine, "Route to dispatcher".into()));
        }
        if intent.safety() == Safety::Consequential && !opts.approved {
            return Err((ResultKind::NeedsApproval, "Approval required".into()));
        }
        match intent {
            Launch { app } => {
                if self.allowed.is_some() {
                    return Err(refused("Launch disabled in restricted session"));
                }
                let r = ops::launch(app);
                return finish(r.status, format!("Opened {}", r.value.as_ref().map_or(app, |a| &a.name)));
            }
            UndoLayout => return self.restore(),
            Key { .. } | Scroll { .. } | Control { .. } => return Err((ResultKind::RouteToEngine, "Route to engine".into())),
            _ => {}
        }
        let v = self.windows()?;
        let get = |w: &Window| resolve(w, &v);
        match intent {
            Snap { window, zone } => {
                let w = get(window)?;
                self.record(ops::snap(w.hwnd, *zone), format!("{} → {}", label(w), zone_name(*zone)))
            }
            State { window, state } => {
                let w = get(window)?;
                self.record(ops::set_state(w.hwnd, *state), format!("{} → {state:?}", label(w)))
            }
            Move { window, monitor } => {
                let w = get(window)?;
                let dest = match monitor {
                    Monitor::Next => ops::Target::Next,
                    Monitor::Previous => ops::Target::Previous,
                    Monitor::Number(n) => ops::Target::Index(n.checked_sub(1).ok_or_else(|| refused("Invalid monitor"))?),
                };
                let name = match monitor {
                    Monitor::Next => "next monitor".into(),
                    Monitor::Previous => "previous monitor".into(),
                    Monitor::Number(n) => format!("monitor {n}"),
                };
                self.record(ops::move_to_monitor(w.hwnd, dest), format!("{} → {name}", label(w)))
            }
            Focus { window } => {
                let w = get(window)?;
                if let Some(p) = &mut self.pending {
                    if !settlement::foreground_unchanged(p) {
                        return Err(refused("Foreground changed during resolution"));
                    }
                    p.focus = Some((w.hwnd, w.pid));
                }
                let r = ops::focus(w.hwnd);
                let line = format!("Focused {}", label(w));
                if w.state == ops::Show::Minimized {
                    self.record(r, line)
                } else {
                    finish(r.status, line)
                }
            }
            Close { window } => {
                let w = get(window)?;
                let r = ops::close(w.hwnd);
                finish(
                    r.status,
                    format!("{} {}", if r.value { "Closed" } else { "Requested close for" }, label(w)),
                )
            }
            Tile { windows, layout } => {
                let targets = match windows {
                    Windows::Recent(n) => v.get(..*n).ok_or_else(missing)?.iter().collect::<Vec<_>>(),
                    Windows::All => v.iter().collect(),
                    Windows::Pair(a, b) => vec![get(a)?, get(b)?],
                };
                if layout.rects(ops::Rect::default(), targets.len()).is_none() {
                    return Err(refused("Unsupported window count"));
                }
                let ids: Vec<_> = targets.iter().map(|w| w.hwnd).collect();
                if ids[0] == ids[1] {
                    return Err(refused("Choose distinct windows"));
                }
                let line = match (layout, targets.as_slice()) {
                    (Layout::SideBySide, [a, b]) => format!("{} → left half, {} → right half", label(a), label(b)),
                    _ => format!("{} windows → {layout:?}", ids.len()),
                };
                self.record(ops::tile(&ids, *layout), line)
            }
            Swap { first, second } => {
                let (a, b) = (get(first)?, get(second)?);
                if a.hwnd == b.hwnd {
                    return Err(refused("Choose distinct windows"));
                }
                // A move to the current monitor returns the native placement without
                // changing the window. Abort if the monitor changed during enumeration.
                let mut snapshot = |w: &WindowInfo| -> Result<Saved, Failure> {
                    let mut r = ops::move_to_monitor(w.hwnd, ops::Target::Index(w.monitor));
                    if !matches!(r.status, Status::NoChange) {
                        self.record(r, "Monitor changed".into())?;
                        return Err(refused("Monitor changed during swap"));
                    }
                    r.saved.pop().filter(|s| s.pid == w.pid).ok_or_else(missing)
                };
                let (mut x, mut y) = (snapshot(a)?, snapshot(b)?);
                std::mem::swap(&mut x.hwnd, &mut y.hwnd);
                std::mem::swap(&mut x.pid, &mut y.pid);
                self.record(ops::restore_placements(&[x, y]), format!("Swapped {} and {}", label(a), label(b)))
            }
            _ => unreachable!(),
        }
    }
}
fn resolve<'a>(w: &Window, v: &'a [WindowInfo]) -> Result<&'a WindowInfo, Failure> {
    match w {
        Window::Current => v.first().filter(|w| w.is_foreground),
        Window::Previous => v.get(1),
        Window::Ordinal(i) => i.checked_sub(1).and_then(|n| v.get(n)),
        Window::Named(name) => {
            let r = ops::resolve(name);
            finish(r.status, String::new())?;
            return choose(r.value, v);
        }
    }
    .ok_or_else(missing)
}
fn choose(mut hits: Vec<WindowInfo>, v: &[WindowInfo]) -> Result<&WindowInfo, Failure> {
    hits.retain(|h| v.iter().any(|w| w.hwnd == h.hwnd && w.pid == h.pid));
    let best = hits.first().ok_or_else(missing)?;
    if best.score < 85 || hits.get(1).is_some_and(|next| best.score.saturating_sub(next.score) < 6) {
        return Err((ResultKind::AmbiguousWindows(hits), "Which window?".into()));
    }
    v.iter().find(|w| w.hwnd == best.hwnd).ok_or_else(missing)
}
/// Unapproved by default. Approval is per call, never sticky.
pub fn execute(intent: &Intent, session: &mut Session) -> Outcome {
    execute_with(intent, session, Options::default())
}
pub fn execute_with(intent: &Intent, session: &mut Session, opts: Options) -> Outcome {
    if session.pending.is_some() {
        return Outcome {
            result: ResultKind::Refused,
            line: "Settle the pending command first".into(),
            elapsed_us: 0,
        };
    }
    perform(intent, session, opts)
}
fn perform(intent: &Intent, session: &mut Session, opts: Options) -> Outcome {
    let start = Instant::now();
    let (result, line) = match session.run(intent, opts) {
        Ok(s) => (ResultKind::Done, s),
        Err(e) => e,
    };
    Outcome {
        result,
        line: line.replace(['\n', '\r'], " "),
        elapsed_us: start.elapsed().as_micros() as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fake(hwnd: Hwnd, score: u8) -> WindowInfo {
        WindowInfo {
            hwnd,
            pid: hwnd as u32,
            score,
            title: String::new(),
            process: "chrome.exe".into(),
            is_foreground: false,
            state: ops::Show::Normal,
            monitor: 0,
            frame: ops::Rect::default(),
        }
    }
    #[test]
    fn refuses_ties_weak_matches_and_stale_handles() {
        let v = [fake(1, 100), fake(2, 100)];
        assert!(matches!(choose(v.to_vec(),&v),Err((ResultKind::AmbiguousWindows(hits),_)) if hits.len()==2));
        assert!(matches!(choose(vec![fake(1, 73)], &v), Err((ResultKind::AmbiguousWindows(_), _))));
        let mut stale = fake(1, 100);
        stale.pid = 3;
        assert!(choose(vec![stale], &v).is_err());
        assert!(resolve(&Window::Current, &v).is_err());
        assert_eq!(choose(v.to_vec(), &v[1..]).unwrap().hwnd, 2);
    }
    #[test]
    fn restrictions_intersect() {
        let session = Session {
            allowed: Some(vec![(1, 1), (2, 2), (3, 3)]),
            exclude_hwnds: vec![2],
            exclude_pids: vec![3],
            ..Session::default()
        };
        assert!(session.allows(1, 1));
        assert!(!session.allows(2, 2));
        assert!(!session.allows(3, 3));
        assert!(!session.allows(4, 4));
        assert!(!session.allows(1, 2));
    }
}
