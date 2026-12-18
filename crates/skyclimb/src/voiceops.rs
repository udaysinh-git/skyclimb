//! What the user runs by voice through the control pipe beyond a key or a scroll: number hints
//! ("show numbers", "click 12"), the pointing grid ("show grid", "3 5", "click") and dictation into
//! the focused field ("type ...", "scratch that").
//!
//! Nothing here sends input of its own. Hints and the grid only choose an element; dictation only
//! chooses the focused field. Every effect is one call of the engine's act path (`Engine::act` or
//! `Engine::batch`) on a ref from a fresh read, so the approval gate, the owner and hit rules of a
//! mouse click, password refusal, the strict-mode rules and the focus checks of typing all apply as
//! for any tool call. The pipe handlers in `serve` add the stop, foreground and own-window checks.

use std::fmt::Write as _;

use serde_json::json;
use skyclimb_hints::{EngineOp, Filter, Frame, Grid, HintAction, HintNode, Hints, Monitor, Options, Patterns, Resolution, Update};
use skyclimb_overlay::{AnnotId, AnnotOptions, Clear, Geom, HintTag};

use crate::act::{self, Engine, JOB_TIMEOUT};
use crate::outline::{self, Key};
use crate::sys::uia::Node;
use crate::sys::win32::{self, Hwnd};

const HINTS_GROUP: &str = "hints";
const GRID_GROUP: &str = "grid";

/// The voice state the engine keeps between pipe messages.
#[derive(Default)]
pub struct Voice {
    hints: Option<HintRun>,
    grid: Option<GridRun>,
    typed: Option<Typed>,
}

struct HintRun {
    wn: u32,
    /// The window the tags are on: they go when another window comes to the front.
    h: Hwnd,
    hints: Hints,
    id: Option<AnnotId>,
}

struct GridRun {
    wn: u32,
    h: Hwnd,
    grid: Grid,
    id: Option<AnnotId>,
}

/// The field dictation last typed into, and the length of each chunk typed there: what "scratch
/// that" may erase. Any other field, or focus anywhere else, ends it.
struct Typed {
    wn: u32,
    key: Key,
    /// The dictated chunks, as typed, oldest first.
    chunks: Vec<String>,
}

/// Text as a field may give it back: line ends in one form.
fn plain_lines(t: &str) -> String {
    t.replace("\r\n", "\n").replace('\r', "\n")
}

fn hrect(r: [i32; 4]) -> skyclimb_hints::Rect {
    skyclimb_hints::Rect::from_array(r)
}

fn orect(r: skyclimb_hints::Rect) -> skyclimb_overlay::Rect {
    skyclimb_overlay::Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

/// The hint crate's form of one read, in document order.
fn hint_nodes(nodes: &[Node]) -> Vec<HintNode> {
    let depths: Vec<u16> = nodes.iter().map(|n| n.depth).collect();
    let parents = skyclimb_hints::parents_from_depths(&depths);
    nodes
        .iter()
        .zip(parents)
        .map(|(n, parent)| HintNode {
            key: (n.runtime_id.clone(), n.control_type),
            parent,
            rect: hrect(n.rect),
            control_type: n.control_type,
            name: n.name.clone(),
            patterns: Patterns {
                invoke: n.has_invoke,
                toggle: n.has_toggle,
                selection_item: n.has_selection_item,
                expand: n.has_expand,
                value: n.has_value,
                scroll: n.has_scroll,
            },
            enabled: n.enabled,
            offscreen: n.offscreen,
            password: n.password,
            focusable: n.focusable,
            caps_ok: n.caps_ok,
            props_failed: n.props_failed,
        })
        .collect()
}

fn monitors() -> Vec<Monitor> {
    skyclimb_winops::monitors()
        .value
        .iter()
        .map(|m| Monitor {
            rect: skyclimb_hints::Rect::new(m.bounds.left, m.bounds.top, m.bounds.right, m.bounds.bottom),
            dpi: m.dpi.max(96),
        })
        .collect()
}

/// The window's frame: its rect, the monitors, and what covers it (windows above it in z-order,
/// the pop-up included; never the engine's own click-through overlay).
fn frame_of(h: Hwnd, pid: u32) -> Result<Frame, String> {
    let rect = win32::window_rect(h).ok_or("the window has no rectangle")?;
    let mut f = Frame::new(hrect(rect), monitors());
    let me = std::process::id();
    for w in win32::top_level_windows() {
        if w == h {
            break;
        }
        let wpid = win32::window_pid(w);
        if wpid == me || wpid == pid {
            continue;
        }
        let info = win32::info(w);
        if !info.visible || info.cloaked {
            continue;
        }
        if let Some(r) = win32::window_rect(w) {
            f.occluders.push(hrect(r));
        }
    }
    Ok(f)
}

impl Engine {
    /// The window's number and handle, refusing one that is gone.
    fn voice_win(&mut self, window: &str) -> Result<(u32, Hwnd, u32), String> {
        let win = self.session.win(window)?;
        if !win.id.alive() {
            return Err(format!("w{} is gone", win.n));
        }
        Ok((win.n, win.id.hwnd, win.id.pid))
    }

    /// The element with keyboard focus in `window` and its ref from a fresh read.
    fn focused_ref(&mut self, window: &str) -> Result<(u64, Node), String> {
        let (_, h, _) = self.voice_win(window)?;
        let shared = self.worker.clone();
        let focused = {
            let mut l = crate::link::lock(&shared)?;
            match l.focused(h, JOB_TIMEOUT) {
                Ok(Some(n)) => n,
                Ok(None) => {
                    return Err("refused: no field of this window has keyboard focus that skyclimb can see; nothing was typed".into());
                }
                Err(e) => return Err(format!("refused: {}; nothing was typed", act::why_unanswered(&e, "focus read"))),
            }
        };
        if focused.runtime_id.is_empty() {
            return Err("refused: the focused element cannot be told apart from others; nothing was typed".into());
        }
        // A fresh read gives the element its ref, as a snapshot would.
        self.snapshot(window)?;
        let key: Key = (focused.runtime_id.clone(), focused.control_type);
        let r = self
            .session
            .win(window)?
            .refs
            .key_map()
            .get(&key)
            .copied()
            .ok_or("refused: the focused element is not in the window's read; nothing was typed")?;
        Ok((r, focused))
    }

    // ------------------------------------------------------------------ number hints

    /// `hints show [WORDS]`: number the controls of `window` (all of them, or the kinds and place the
    /// words name: "buttons", "links in the toolbar").
    pub fn hints_show(&mut self, window: &str, words: &str) -> Result<String, String> {
        let (wn, h, pid) = self.voice_win(window)?;
        let filter = if words.trim().is_empty() {
            Filter::all()
        } else {
            Filter::parse(words).ok_or_else(|| format!("bad hint filter {:?}", words.trim()))?
        };
        let shared = self.worker.clone();
        let acq = {
            let mut l = crate::link::lock(&shared)?;
            act::read_ready(&mut l, h, pid)?.0
        };
        let nodes = hint_nodes(&acq.nodes);
        let frame = frame_of(h, pid)?;
        let now = crate::paths::wall_ms();
        self.hints_clear();
        let mut hints = Hints::show(&nodes, &frame, filter, Options::default(), now);
        let n = hints.tags().len();
        if n == 0 {
            return Ok("hints: nothing here to number".into());
        }
        let ov = self.pointer.annotations().ok_or("the overlay is not available")?;
        let id = ov
            .hints(HintTag::from_hints(hints.tags()), AnnotOptions::group(HINTS_GROUP))
            .map_err(|e| format!("overlay: {e:?}"))?;
        hints.set_shown_at(crate::paths::wall_ms());
        let hidden = hints.hidden();
        self.voice.hints = Some(HintRun {
            wn,
            h,
            hints,
            id: Some(id),
        });
        Ok(if hidden > 0 {
            format!("hints shown: {n} in w{wn} ({hidden} more not shown)")
        } else {
            format!("hints shown: {n} in w{wn}")
        })
    }

    /// V-6: called about twice a second. Number tags go after their idle time or once their window
    /// is no longer in front; the grid goes when its window is no longer in front. True when
    /// something was taken away.
    pub fn voice_expiry(&mut self) -> bool {
        let fg = win32::foreground();
        let mut cleared = false;
        if let Some(run) = self.voice.hints.as_mut() {
            let idle = matches!(run.hints.tick(crate::paths::wall_ms()), Update::Cleared(_));
            let moved = run.h != fg && matches!(run.hints.window_changed(), Update::Cleared(_));
            if idle || moved {
                cleared |= self.hints_clear();
            }
        }
        if self.voice.grid.as_ref().is_some_and(|g| g.h != fg) {
            cleared |= self.grid_clear();
        }
        cleared
    }

    /// Removes the number tags, if any.
    pub fn hints_clear(&mut self) -> bool {
        let had = self.voice.hints.take().is_some();
        if had && let Some(ov) = self.pointer.annotations() {
            let _ = ov.clear(Clear::Group(HINTS_GROUP.into()));
        }
        had
    }

    /// `hints pick VERB : LABEL`: what the user said about a tag (`heard_ms`: wall-clock time the
    /// speech began). The tag only picks the element; the act path does the rest.
    pub fn hints_pick(&mut self, window: &str, verb: &str, label: &str, heard_ms: u64, approval: Option<String>) -> Result<String, String> {
        let (wn, _, _) = self.voice_win(window)?;
        let action = HintAction::parse(verb).ok_or_else(|| format!("refused: {:?} is not something a number can do", verb.trim()))?;
        let run = self.voice.hints.as_mut().ok_or("refused: the numbers are not showing")?;
        if run.wn != wn {
            return Err("refused: the numbers are on another window".into());
        }
        let (key, label, ct, name) = match run.hints.resolve(label, heard_ms) {
            Resolution::Hit { key, label, .. } => {
                let tag = run.hints.tag(&label).cloned();
                let (ct, name) = tag.map(|t| (t.control_type, t.name)).unwrap_or_default();
                (key, label, ct, name)
            }
            Resolution::Gone { label } => return Err(format!("refused: {label} is no longer there")),
            Resolution::NoSuch { label } => return Err(format!("refused: there is no {label}")),
            Resolution::Stale { label } => return Err(format!("refused: the numbers changed while you spoke; say {label} again")),
            Resolution::NotShowing => return Err("refused: the numbers are not showing".into()),
            Resolution::NotALabel => return Err(format!("refused: {:?} is not a number on screen", label.trim())),
        };
        run.hints.touch(crate::paths::wall_ms());
        if action == HintAction::Describe {
            return Ok(format!("{label} is {} {}", outline::role(ct), outline::quote(&name)));
        }
        // The element in a read made now: a label whose control is not there any more is gone.
        self.snapshot(window)?;
        let Some(r) = self.session.win(window)?.refs.key_map().get(&key).copied() else {
            return Err(format!("refused: {label} is no longer there"));
        };
        self.light_tag(&label);
        let eref = format!("e{r}");
        // One batch step on the ref, so the result carries its typed outcome. A toggle is a click,
        // which picks the Toggle pattern on a check box.
        let step = match action.engine_op() {
            EngineOp::Act(op) => json!({"op": if op == "toggle" { "click" } else { op }, "ref": eref}),
            EngineOp::Click(how) => json!({"op": "click", "ref": eref, "value": how}),
            EngineOp::Step(op) => json!({"op": op, "ref": eref}),
            EngineOp::Describe => return Ok(format!("{label} is {} {}", outline::role(ct), outline::quote(&name))),
            EngineOp::Unsupported => return Err("refused: that cannot be done to a number".into()),
        };
        let out = self.batch(window, &[step], None, approval);
        // Asked or refused: the tags stay for the answer or another try. Done: they go, as after
        // any action through a tag.
        let finished = !matches!(self.last_outcome.map(|o| o.code()), Some("approval" | "refused" | "stopped"));
        if finished
            && let Some(run) = self.voice.hints.as_mut()
            && let Update::Cleared(_) = run.hints.acted(crate::paths::wall_ms())
        {
            self.hints_clear();
        }
        out
    }

    /// Draws the named tag in the accent so the user sees which one is used.
    fn light_tag(&mut self, label: &str) {
        let Some(run) = self.voice.hints.as_ref() else { return };
        let Some(id) = run.id else { return };
        let mut tags = HintTag::from_hints(run.hints.tags());
        for t in &mut tags {
            t.lit = t.text == label;
        }
        if let Some(ov) = self.pointer.annotations() {
            let _ = ov.update(id, Geom::Tags(tags));
        }
    }

    // ------------------------------------------------------------------ the grid

    /// `grid show`: a 3 by 3 grid over `window`.
    pub fn grid_show(&mut self, window: &str) -> Result<String, String> {
        let (wn, h, _) = self.voice_win(window)?;
        let rect = win32::window_rect(h).ok_or("the window has no rectangle")?;
        let (cx, cy) = ((rect[0] + rect[2]) / 2, (rect[1] + rect[3]) / 2);
        let scale = skyclimb_hints::geom::scale_at(&monitors(), cx, cy);
        let grid = Grid::new(hrect(rect), scale);
        self.grid_clear();
        let ov = self.pointer.annotations().ok_or("the overlay is not available")?;
        let id = ov
            .grid(orect(grid.region()), AnnotOptions::group(GRID_GROUP))
            .map_err(|e| format!("overlay: {e:?}"))?;
        self.voice.grid = Some(GridRun { wn, h, grid, id: Some(id) });
        Ok(format!("grid shown on w{wn}"))
    }

    pub fn grid_clear(&mut self) -> bool {
        let had = self.voice.grid.take().is_some();
        if had && let Some(ov) = self.pointer.annotations() {
            let _ = ov.clear(Clear::Group(GRID_GROUP.into()));
        }
        had
    }

    /// `grid pick DIGITS`: narrows the grid into those cells ("3 5"), or `back` one level.
    pub fn grid_pick(&mut self, words: &str) -> Result<String, String> {
        let run = self.voice.grid.as_mut().ok_or("refused: the grid is not showing")?;
        if words.trim() == "back" {
            run.grid.back();
        } else {
            let path = Grid::parse_path(words).ok_or_else(|| format!("refused: {:?} is not grid numbers", words.trim()))?;
            run.grid.choose(&path).map_err(|e| {
                format!(
                    "refused: {}",
                    match e {
                        skyclimb_hints::GridError::NoSuchCell(n) => format!("there is no cell {n}"),
                        skyclimb_hints::GridError::TooSmall => "the grid is as small as it goes".to_string(),
                        skyclimb_hints::GridError::Empty => "no numbers heard".to_string(),
                    }
                )
            })?;
        }
        let region = run.grid.region();
        if let Some(id) = run.id
            && let Some(ov) = self.pointer.annotations()
        {
            let _ = ov.update(id, Geom::Rect(orect(region)));
        }
        let mut out = String::from("grid");
        for d in run.grid.path() {
            let _ = write!(out, " {d}");
        }
        Ok(out)
    }

    /// `grid click [double|right]`: a coordinate click at the grid's point. The grid is cleared
    /// first; the element under the point is read, and the click goes through the batch's mouse
    /// path at that exact point: the owner rules, the approval gate, the hit check at button-down.
    pub fn grid_click(&mut self, window: &str, how: Option<&str>, approval: Option<String>) -> Result<String, String> {
        let (wn, h, _) = self.voice_win(window)?;
        crate::keys::ClickHow::parse(how)?;
        let run = self.voice.grid.as_ref().ok_or("refused: the grid is not showing")?;
        if run.wn != wn || run.h != h {
            return Err("refused: the grid is on another window".into());
        }
        let p = run.grid.point();
        self.grid_clear();
        let hit = self.point_xy(p.x, p.y)?;
        if hit.top != h {
            return Err("refused: the grid point is over another window; nothing was clicked".into());
        }
        if hit.node.password {
            return Err("refused: the grid point is on a password field; nothing was clicked".into());
        }
        let mut step = json!({"op": "click", "ref": format!("e{}", hit.r)});
        if let Some(v) = how.filter(|v| !v.trim().is_empty()) {
            step["value"] = json!(v);
        }
        self.grid_point = Some((p.x, p.y));
        let r = self.batch(&format!("w{}", hit.wn), &[step], None, approval);
        // Never left for a later call.
        self.grid_point = None;
        r
    }

    // ------------------------------------------------------------------ dictation

    /// `type TEXT`: dictated text into the field that has keyboard focus, through a batch type step
    /// on its ref (password refusal, strict mode, control characters as their keys, focus checks).
    pub fn dictate(&mut self, window: &str, text: &str, approval: Option<String>) -> Result<String, String> {
        let (wn, _, _) = self.voice_win(window)?;
        let (r, node) = self.focused_ref(window)?;
        if node.password {
            self.voice.typed = None;
            return Err("refused: password field: skyclimb never types into it; nothing was typed".into());
        }
        if !crate::approve::editable_node(&node) {
            self.voice.typed = None;
            return Err("refused: the focused element does not take text; nothing was typed".into());
        }
        let key: Key = (node.runtime_id.clone(), node.control_type);
        let out = self.batch(
            window,
            &[json!({"op": "type", "ref": format!("e{r}"), "value": text})],
            None,
            approval,
        );
        let ok = matches!(self.last_outcome.map(|o| o.code()), Some("ok"));
        if ok {
            let chunk = text.to_string();
            match self.voice.typed.as_mut() {
                Some(t) if t.wn == wn && t.key == key => t.chunks.push(chunk),
                _ => {
                    self.voice.typed = Some(Typed {
                        wn,
                        key,
                        chunks: vec![chunk],
                    })
                }
            }
        } else {
            // A chunk that did not land as asked ends what "scratch that" may erase.
            self.voice.typed = None;
        }
        out
    }

    /// `erase N`: "scratch that". Only the last dictated chunk, only in the field it went into, only
    /// while that field still has focus, and (V-5) only while the caret sits right after that
    /// chunk with nothing selected and the text before it is the chunk, read through the field's
    /// TextPattern. N backspaces are then typed into it like any text.
    pub fn erase(&mut self, window: &str, n: usize, approval: Option<String>) -> Result<String, String> {
        let (wn, h, _) = self.voice_win(window)?;
        let Some(chunk) = self.voice.typed.as_ref().and_then(|t| t.chunks.last().cloned()) else {
            return Err("refused: nothing dictated here to scratch".into());
        };
        let last = chunk.chars().count();
        if n == 0 || n > last {
            return Err(format!(
                "refused: the last dictated chunk was {last} characters, not {n}; nothing was erased"
            ));
        }
        let (r, node) = self.focused_ref(window)?;
        let key: Key = (node.runtime_id.clone(), node.control_type);
        let same = self.voice.typed.as_ref().is_some_and(|t| t.wn == wn && t.key == key);
        if !same || node.password {
            self.voice.typed = None;
            return Err("refused: focus moved since the dictation; nothing was erased".into());
        }
        let want: String = chunk.chars().skip(last - n).collect();
        let read = {
            let shared = self.worker.clone();
            let mut l = crate::link::lock(&shared)?;
            l.before_caret(h, &key, n as u32, JOB_TIMEOUT)
        };
        match read {
            Ok(Ok(Some((before, true)))) if plain_lines(&before) == plain_lines(&want) => {}
            Ok(Ok(Some((_, false)))) => {
                return Err(
                    "refused: text is selected in the field, so the caret is not right after the dictated words; nothing was erased".into(),
                );
            }
            Ok(Ok(Some(_))) => {
                self.voice.typed = None;
                return Err(
                    "refused: the text before the caret is not what was dictated (the caret moved or the text changed); nothing was erased"
                        .into(),
                );
            }
            Ok(Ok(None)) => {
                return Err("refused: this field does not show where its caret is, so skyclimb cannot check what would be erased; nothing was erased".into());
            }
            Ok(Err(e)) => return Err(format!("refused: could not read the field ({e}); nothing was erased")),
            Err(e) => return Err(format!("refused: {}; nothing was erased", act::why_unanswered(&e, "caret read"))),
        }
        let out = self.batch(
            window,
            &[json!({"op": "type", "ref": format!("e{r}"), "value": "\u{8}".repeat(n)})],
            None,
            approval,
        );
        let ok = matches!(self.last_outcome.map(|o| o.code()), Some("ok"));
        match self.voice.typed.as_mut() {
            Some(t) if ok => {
                t.chunks.pop();
                if t.chunks.is_empty() {
                    self.voice.typed = None;
                }
            }
            _ => self.voice.typed = None,
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nodes_keep_order_parents_and_password() {
        let mk = |depth: u16, ct: i32, password: bool| Node {
            depth,
            runtime_id: vec![depth as i32 + 1],
            control_type: ct,
            password,
            enabled: true,
            rect: [0, 0, 10, 10],
            caps_ok: true,
            ..Node::default()
        };
        let nodes = vec![mk(0, 50032, false), mk(1, 50000, false), mk(1, 50004, true)];
        let h = hint_nodes(&nodes);
        assert_eq!(h.len(), 3);
        assert_eq!(h[1].parent, Some(0));
        assert_eq!(h[2].parent, Some(0));
        assert!(h[2].password);
        assert_eq!(h[1].key, (vec![2], 50000));
    }
}
