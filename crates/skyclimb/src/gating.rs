//! Glue between a step and the approval gate: what the gate is told before the UIA job, and what
//! happens when it says no.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use skyclimb_input::{Chord, Consequence, Modifier, StopSignal, parse_chord};

use crate::approve::{self, Dialogs, El, Forms, Gate, Mode};
use crate::outline::{quote, role};
use crate::pointer::Pointer;
use crate::prompt::Prompts;
use crate::session::{Lookup, Win};
use crate::steps::short;
use crate::sys::win32;

/// The engine-wide part of every gate.
#[derive(Clone)]
pub struct GateCfg {
    pub mode: Mode,
    pub store: approve::Shared,
    pub stop: StopSignal,
    pub prompts: Option<Prompts>,
    /// Changing steps per window (approvals are void after another one).
    pub epochs: approve::Epochs,
    /// The stop generation the running tool call started under.
    pub generation: Arc<AtomicU64>,
}

/// A chord as the keys that will go down on the current keyboard layout (character keys resolved,
/// with the shift they need). None when it does not parse or the layout has no such key.
pub fn effective_chord(value: &str) -> Option<Chord> {
    let c = parse_chord(value).ok()?;
    c.effective(skyclimb_input::backend::live_layout().as_ref()).ok()
}

/// The buttons of a read, by form, and where each element sits.
pub fn forms(win: &Win) -> Forms {
    let mut f = Forms::default();
    let Some(last) = win.last.as_ref() else { return f };
    let index: HashMap<u64, usize> = last.iter().enumerate().map(|(i, l)| (l.r, i)).collect();
    for (i, l) in last.iter().enumerate() {
        // A window below the root (an owned dialog, which UI Automation lists under its owner) is
        // the top of its own forms: Enter in a dialog's field presses that dialog's buttons, never
        // the owner's, so the walk up from a field stops there.
        let dialog_top = l.body.starts_with("window") && l.parent.is_some();
        let parent = if dialog_top {
            None
        } else {
            l.parent.and_then(|p| index.get(&p).copied())
        };
        let button = l.body.strip_prefix("button \"").and_then(|_| body_name(&l.body));
        f.lines.push((parent, button));
        if let Lookup::Live(k) = win.refs.lookup(l.r) {
            f.index.insert(k.clone(), i);
        }
    }
    f
}

/// Hash of the selected items in the window's last read.
fn selected_hash(win: &Win) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some(last) = win.last.as_ref() {
        for l in last.iter().filter(|l| l.body.contains("[selected]")) {
            l.body.hash(&mut h);
        }
    }
    h.finish()
}

/// The first quoted string of an outline body (`button "OK"` gives `OK`), unescaped.
pub fn body_name(body: &str) -> Option<String> {
    let start = body.find('"')? + 1;
    let mut out = String::new();
    let mut esc = false;
    for c in body[start..].chars() {
        match (esc, c) {
            (true, c) => {
                out.push(match c {
                    'n' => '\n',
                    't' => '\t',
                    c => c,
                });
                esc = false;
            }
            (false, '\\') => esc = true,
            (false, '"') => return Some(out),
            (false, c) => out.push(c),
        }
    }
    Some(out)
}

/// The dialogs in the window's last read: a `window` line below the root (an owned dialog or a
/// modal surface), or the root itself when the window is a dialog. Each gets the names of the lines
/// under it, and each key under it points to it.
pub fn dialogs(win: &Win) -> Dialogs {
    let mut d = Dialogs::default();
    let Some(last) = win.last.as_ref() else { return d };
    let root_is_dialog = win32::class_name(win.id.hwnd) == "#32770" || win32::owner(win.id.hwnd) != 0;
    let index: HashMap<u64, usize> = last.iter().enumerate().map(|(i, l)| (l.r, i)).collect();
    // Which dialog line each line sits in (its nearest dialog ancestor, or itself for the dialog line).
    let is_dialog = |i: usize| {
        let l = &last[i];
        l.body.starts_with("window") && (l.parent.is_some() || i > 0 || root_is_dialog)
    };
    let mut slot: HashMap<usize, usize> = HashMap::new();
    for (i, l) in last.iter().enumerate() {
        let mut cur = Some(i);
        let mut hops = 0;
        let mut found = None;
        while let Some(c) = cur {
            if is_dialog(c) {
                found = Some(c);
                break;
            }
            hops += 1;
            if hops > 64 {
                break;
            }
            cur = last[c].parent.and_then(|p| index.get(&p).copied());
        }
        let Some(dl) = found else { continue };
        let n = *slot.entry(dl).or_insert_with(|| d.push());
        if let Some(name) = body_name(&l.body).filter(|s| !s.trim().is_empty()) {
            if l.body.starts_with("button \"") {
                d.buttons[n].push(name.clone());
            }
            d.texts[n].push(name);
        }
        if let Lookup::Live(k) = win.refs.lookup(l.r) {
            d.of.insert(k.clone(), n);
        }
    }
    d
}

/// When the step's element is not in the cached read and the window has dialogs open, reads those
/// dialogs now, so "OK" in a dialog the agent found with `find` still gets the dialog's context.
/// Costs nothing on the usual path (the element is in the last read, or no dialog is open).
pub fn fresh_dialogs(gate: &mut Gate, worker: &mut crate::link::Link, h: win32::Hwnd, pid: u32, key: &crate::outline::Key) {
    if gate.dialogs.of.contains_key(key) {
        return;
    }
    let surf = crate::act::surfaces(h, pid, None);
    if surf.is_empty() {
        return;
    }
    let mut d = Dialogs::default();
    for w in surf {
        let Ok(Ok(Some(acq))) = worker.read_part(h, crate::sys::uia::Part::Hwnd(w), crate::act::LIMITS, crate::act::JOB_TIMEOUT) else {
            continue;
        };
        let lines = crate::outline::lines(&acq.nodes);
        let n = d.push();
        for l in &lines {
            if let Some(name) = body_name(&l.body).filter(|s| !s.trim().is_empty()) {
                if l.body.starts_with("button \"") {
                    d.buttons[n].push(name.clone());
                }
                d.texts[n].push(name);
            }
        }
        for l in &lines {
            d.of.insert(l.key.clone(), n);
        }
    }
    if d.of.contains_key(key) {
        gate.dialogs = Arc::new(d);
    }
}

/// How long the fresh form or dialog read before a submission may take (R3-5).
pub const CONTEXT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);

/// R3-5, R4-2: right before a step that can submit (Enter, Space, ctrl+enter, a newline), or a
/// click on an affirmative or unnamed control (`dialog`), reads the form or dialog `key` sits in
/// fresh, with one cached subtree read and a deadline, and puts it in the gate in place of the last
/// snapshot's. The context is built from the raw nodes, offscreen ones included, with no caps.
/// When the read fails, runs out of time, is cut short, misses the element, or a node's name,
/// role or a button's capabilities could not be read, the context is unknown and the gate asks.
/// Returns the read's time in µs.
pub fn fresh_context(gate: &mut Gate, worker: &mut crate::link::Link, h: win32::Hwnd, key: &crate::outline::Key, dialog: bool) -> u64 {
    if !gate.needs_context && !dialog {
        return 0;
    }
    let t = std::time::Instant::now();
    gate.context_known = false;
    gate.dialog_fresh = false;
    if key.0.is_empty() {
        return 0;
    }
    let limits = crate::sys::uia::Limits {
        node_budget: 2000,
        deadline: CONTEXT_TIMEOUT,
    };
    let acq = match worker.read_part(h, crate::sys::uia::Part::Context(key.clone()), limits, CONTEXT_TIMEOUT) {
        Ok(Ok(Some(a))) if !a.nodes.is_empty() => a,
        Ok(_) => return t.elapsed().as_micros() as u64,
        Err(_) => {
            let _ = worker.respawn();
            return t.elapsed().as_micros() as u64;
        }
    };
    let (f, d, complete) = context_from_nodes(&acq.nodes, acq.dialog);
    gate.forms = Arc::new(f);
    gate.dialogs = Arc::new(d);
    gate.context_known = complete && !acq.partial && acq.truncated.is_none() && f_has(&gate.forms, key);
    gate.dialog_fresh = gate.context_known;
    t.elapsed().as_micros() as u64
}

/// R4-2: form and dialog context from the raw nodes of a context read (depth order), before any
/// display filtering: offscreen buttons count, nothing is capped. False as the third value when a
/// node's name or role, or a button's capabilities, could not be read.
pub fn context_from_nodes(nodes: &[crate::sys::uia::Node], dialog: bool) -> (Forms, Dialogs, bool) {
    let mut f = Forms::default();
    let mut d = Dialogs::default();
    let mut complete = true;
    if dialog {
        d.push();
    }
    let mut stack: Vec<(u16, usize)> = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        while stack.last().is_some_and(|&(depth, _)| depth >= n.depth) {
            stack.pop();
        }
        let parent = stack.last().map(|&(_, j)| j);
        stack.push((n.depth, i));
        let button = matches!(n.control_type, approve::BUTTON | approve::SPLITBUTTON);
        // R5-2: `props_failed` covers a failed IsPassword read too (a hidden name).
        if n.props_failed || (button && !n.caps_ok) {
            complete = false;
        }
        f.lines.push((parent, button.then(|| n.name.clone())));
        let key = (n.runtime_id.clone(), n.control_type);
        if !n.runtime_id.is_empty() {
            f.index.insert(key.clone(), i);
        }
        if dialog {
            if !n.name.trim().is_empty() {
                if button {
                    d.buttons[0].push(n.name.clone());
                }
                d.texts[0].push(n.name.clone());
            }
            d.of.insert(key, 0);
        }
    }
    (f, d, complete)
}

/// Why an approval cannot be used when the window's selection is not known (R4-7).
pub const SELECTION_UNKNOWN: &str = "the window's selection could not be identified (an item without an id, or the read failed), so an approval for this step could not be checked; nothing was sent";

/// R3-6, R4-7: a hash of the RuntimeIds selected now in `nodes`. A selected item with no RuntimeId,
/// or a read that was cut short, leaves the selection unknown.
pub fn selection_hash(acq: &crate::sys::uia::Acquired) -> Result<u64, String> {
    if acq.partial || acq.truncated.is_some() {
        return Err("the selection read was cut short".into());
    }
    let mut keys: Vec<crate::outline::Key> = Vec::with_capacity(acq.nodes.len());
    for n in &acq.nodes {
        if n.runtime_id.is_empty() || n.props_failed {
            return Err("a selected item has no id".into());
        }
        keys.push((n.runtime_id.clone(), n.control_type));
    }
    keys.sort();
    let mut hs = std::collections::hash_map::DefaultHasher::new();
    ("live", keys).hash(&mut hs);
    Ok(hs.finish())
}

/// R3-6: the selection of window `h` read live, as `selection_hash`.
pub fn live_selected(worker: &mut crate::link::Link, h: win32::Hwnd) -> Result<u64, String> {
    match worker.read_part(h, crate::sys::uia::Part::Selected, crate::act::LIMITS, CONTEXT_TIMEOUT) {
        Ok(Ok(Some(a))) => selection_hash(&a),
        Ok(Ok(None)) => Err("the selection could not be read".into()),
        Ok(Err(e)) => Err(e),
        Err(_) => {
            let _ = worker.respawn();
            Err("the selection read did not answer".into())
        }
    }
}

/// Before a step uses an approval, and when a step is about to ask: binds the gate to the live
/// selection (R3-6). Costs one read, only when an approval is involved. R4-7: with an approval
/// presented, the selection is read once more at the consuming decision (after the pointer moved).
pub fn bind_live_selection(gate: &mut Gate, worker: &mut crate::link::Link, h: win32::Hwnd) {
    match live_selected(worker, h) {
        Ok(sel) => {
            gate.set_selected(sel);
            gate.selection_known = true;
        }
        Err(_) => gate.selection_known = false,
    }
    if gate.presented.is_some() {
        gate.reselect = Some(Arc::new(move || {
            crate::keys::with_checker_for(CONTEXT_TIMEOUT, move |u| u.selected_in(h))?.and_then(|a| selection_hash(&a))
        }));
    }
}

/// The name the last read of `win` gave the element `key` (None when it is not in that read).
pub fn cached_name(win: &Win, key: &crate::outline::Key) -> Option<String> {
    let last = win.last.as_ref()?;
    last.iter()
        .find(|l| matches!(win.refs.lookup(l.r), Lookup::Live(k) if k == key))
        .and_then(|l| body_name(&l.body))
}

/// R4-7: a click whose cached name is affirmative or empty ("OK", "Yes", an unnamed button) reads
/// its dialog fresh, even when the last read has it: the dialog's text may have changed while the
/// button kept its identity.
pub fn wants_dialog(op: &str, cached_name: Option<&str>) -> bool {
    matches!(op, "click" | "toggle" | "select" | "check" | "uncheck" | "invoke")
        && cached_name.is_none_or(|n| n.trim().is_empty() || approve::affirmative(n))
}

/// The fresh read holds the element itself (else its form is not known).
fn f_has(f: &Forms, key: &crate::outline::Key) -> bool {
    f.index.contains_key(key)
}

impl GateCfg {
    /// The gate for one step on `win`. `value` is hashed, never kept.
    pub fn gate(&self, win: &Win, op: &'static str, value: Option<&str>, presented: Option<u32>) -> Gate {
        let newline = matches!(op, "type" | "set") && value.is_some_and(|v| v.contains(['\n', '\r']));
        let mut g = Gate {
            mode: self.mode,
            op,
            value: approve::value_hash(value),
            newline,
            chord: None,
            keys: None,
            title: win32::title(win.id.hwnd),
            forms: Arc::new(forms(win)),
            drop: None,
            drop_key: None,
            win: win.id,
            presented,
            store: self.store.clone(),
            stop: self.stop.clone(),
            generation: self.generation.load(Ordering::SeqCst),
            mods: false,
            dialogs: Arc::new(dialogs(win)),
            selected: selected_hash(win),
            epochs: self.epochs.clone(),
            pending: Arc::default(),
            controls: op == "type" && value.is_some_and(|v| v.chars().any(char::is_control)),
            needs_context: newline,
            context_known: !newline,
            dialog_fresh: false,
            selection_known: true,
            reselect: None,
            granted: Arc::default(),
        };
        if op == "press" {
            self.rechord(&mut g, value.unwrap_or_default());
        }
        g
    }

    /// A press is classified by the keys that physically go down, shift included, on the keyboard
    /// layout of the window in front now. R5-13: called again after the target window comes
    /// forward, so classification, the approval binding (the chord's hash) and the keys sent are
    /// one chord. Returns that chord's text (None: it does not resolve and is never sent).
    pub fn rechord(&self, g: &mut Gate, value: &str) -> Option<String> {
        let parsed = effective_chord(value);
        g.chord = parsed.as_ref().and_then(|c| c.consequence());
        // A chord that does not resolve is never sent; until then it asks like any unknown chord.
        g.keys = Some(parsed.as_ref().map_or(approve::KeyClass::Unknown, approve::key_class));
        // R4-16: in strict mode Shift counts as a modifier too (shift+enter, shift+space).
        g.mods = parsed.as_ref().is_some_and(|c| {
            c.has(Modifier::Ctrl) || c.has(Modifier::Alt) || c.has(Modifier::Win) || (self.mode == Mode::Strict && c.has(Modifier::Shift))
        });
        let canonical = parsed.as_ref().map(Chord::canonical);
        g.value = approve::value_hash(Some(canonical.as_deref().unwrap_or(value)));
        let needs = matches!(
            g.chord,
            Some(Consequence::MaySubmit | Consequence::Activates | Consequence::Submits)
        );
        if needs != g.needs_context {
            g.needs_context = needs;
            g.context_known = !needs;
        }
        canonical
    }

    /// R4-7: a desk change or a guide scroll counts as a change in window `h`, so an approval
    /// bound before it is void.
    pub fn bump(&self, h: win32::Hwnd) {
        if let Ok(mut e) = self.epochs.lock() {
            *e.entry(h).or_insert(0) += 1;
        }
    }

    /// Opens a request for a step the gate stopped, shows the prompt, sends the request to the voice
    /// pop-up as a structured event, and returns the result line. `el`: (control type, name, key,
    /// rect) of the element, None for a window-level step.
    #[allow(clippy::too_many_arguments)]
    pub fn ask(
        &self,
        pointer: &mut Pointer,
        win: &Win,
        gate: &Gate,
        el: Option<(i32, &str, crate::outline::Key, [i32; 4])>,
        value: Option<&str>,
    ) -> String {
        // R4-7, usability: with the selection unknown an approval could never be used, so the
        // step is refused before anyone is asked.
        if !gate.selection_known {
            let _ = gate.take_pending();
            return format!("refused: {SELECTION_UNKNOWN}");
        }
        // A new question is bound to the selection as it is now. When that cannot be read, the
        // approval could not be used later, so the step is refused instead of asked.
        let mut selected = gate.selected;
        // A launch is bound to its program, not to a window's selection.
        if gate.presented.is_none() && gate.op != "launch" {
            let h = win.id.hwnd;
            let live = (|| crate::keys::with_checker_for(CONTEXT_TIMEOUT, move |u| u.selected_in(h))?.and_then(|a| selection_hash(&a)))();
            match live {
                Ok(sel) => {
                    gate.rebind_pending(sel);
                    selected = sel;
                }
                Err(_) => {
                    let _ = gate.take_pending();
                    return format!("refused: {SELECTION_UNKNOWN}");
                }
            }
        }
        let title = win32::title(win.id.hwnd);
        let (ct, name, key, rect) = match &el {
            Some((ct, name, key, rect)) => (*ct, name.to_string(), Some(key.clone()), Some(*rect)),
            None => (0, String::new(), None, None),
        };
        // The binding the gate classified and refused, so the question, the check on retry and the
        // use are one record. A refusal that did not come from the gate gets one built here.
        let (binding, op) = match gate.take_pending() {
            Some((b, _, op)) => (b, op),
            None => (
                gate.binding_with(
                    &El {
                        ct,
                        name: name.clone(),
                        key,
                        ..El::default()
                    },
                    gate.op,
                    selected,
                ),
                gate.op.to_string(),
            ),
        };
        let role_name = if el.is_some() { role(ct) } else { "window" };
        let what = match (op.as_str(), el.is_some()) {
            ("type", true) => format!("type into {role_name} {}", quote(&name)),
            ("press", true) => format!("press {} in {role_name} {}", short(value.unwrap_or("")), quote(&name)),
            (op, true) => format!("{op} {role_name} {}", quote(&name)),
            ("press", false) => format!("press {}", short(value.unwrap_or(""))),
            (op, false) => op.to_string(),
        };
        let what = format!("{what} in w{} {}", win.n, quote(&title));
        let (id, nonce) = match self.store.lock() {
            Ok(mut s) => s.open_full(binding, what.clone(), role_name, &name),
            Err(_) => return "refused: approval store unavailable".into(),
        };
        let app = win32::info(win.id.hwnd).process;
        let event = approval_event(id, nonce, &op, gate, &app, &title, role_name, &name, value);
        // The overlay shows the same question the pop-up speaks, from the same fields.
        if let Some(p) = &self.prompts {
            p.show(id, rect, approval_question(&event), pointer.annotations());
        }
        crate::sys::pipe::broadcast(&event.to_string());
        format!("NEEDS_APPROVAL id=a{id}: {what}")
    }
}

/// The question for an approval request, from its event: what will happen, to what, in which app.
/// The voice pop-up speaks the same words (its `brain::approval_question`).
pub fn approval_question(v: &serde_json::Value) -> String {
    let s = |k: &str| v.get(k).and_then(serde_json::Value::as_str).unwrap_or("").trim().to_string();
    let cut = |t: String, n: usize| {
        let mut c: String = t.chars().take(n).collect();
        if t.chars().count() > n {
            c.push('\u{2026}');
        }
        c
    };
    let (op, role, name, app) = (s("op"), s("role"), cut(s("name"), 40), s("app"));
    let app = app.trim_end_matches(".exe").trim_end_matches(".EXE").to_string();
    let app = match app.get(..1) {
        Some(f) => f.to_uppercase() + &app[1..].to_lowercase(),
        None => app,
    };
    let thing = if name.is_empty() {
        format!("an unnamed {}", if role.is_empty() { "control" } else { &role })
    } else {
        format!("\"{name}\"")
    };
    let place = if app.is_empty() { String::new() } else { format!(" in {app}") };
    let n = |k: &str| v.get(k).and_then(serde_json::Value::as_u64);
    let q = match op.as_str() {
        "type" | "set" | "set_value" => format!("Type \"{}\"{} into {thing}{place}", s("value"), shortened(n("value_len"))),
        "press" => format!("Press {} on {thing}{place}", cut(s("chord"), 30)),
        "drag" => format!("Drag {thing} onto \"{}\"{place}", cut(s("to"), 40)),
        "launch" => {
            let program = s("program");
            let dir = s("dir");
            let mut q = format!("Start {thing}");
            if !program.is_empty() {
                q.push_str(&format!(" ({program})"));
            }
            match s("args") {
                a if a.is_empty() => {}
                a => q.push_str(&format!(" with \"{a}\"{}", shortened(n("args_len")))),
            }
            if !dir.is_empty() {
                q.push_str(&format!(" in folder {dir}"));
            }
            q
        }
        "close" => format!("Close \"{}\"", cut(s("window"), 40)),
        "" => "Go ahead with the next step".to_string(),
        op => {
            let mut o = op.to_string();
            if let Some(f) = o.get(..1) {
                o = f.to_uppercase() + &o[1..];
            }
            format!("{o} {thing}{place}")
        }
    };
    format!("{q}? Shall I go ahead?")
}

/// Characters kept from each end of a long value in an approval request.
pub const END_CHARS: usize = 40;

/// A value for an approval request: control characters escaped (`\n`, `\t`, `\u{1b}`), and when it
/// is longer than two ends' worth, its first and last END_CHARS characters around an ellipsis. The
/// request carries the full length separately, so the question can say it was shortened.
pub fn ends(s: &str) -> String {
    let esc = |c: char| -> String {
        match c {
            '\n' => "\\n".into(),
            '\r' => "\\r".into(),
            '\t' => "\\t".into(),
            c if c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => {
                format!("\\u{{{:x}}}", c as u32)
            }
            c => c.to_string(),
        }
    };
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 2 * END_CHARS {
        return chars.into_iter().map(esc).collect();
    }
    let head: String = chars[..END_CHARS].iter().copied().map(esc).collect();
    let tail: String = chars[chars.len() - END_CHARS..].iter().copied().map(esc).collect();
    format!("{head}\u{2026}{tail}")
}

/// The fields of a launch record (`launch_record`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LaunchFields {
    pub name: String,
    pub program: String,
    pub dir: String,
    pub args: String,
}

/// What a launch approval binds: the app's name, the program, its working directory and its
/// arguments, in that order (the arguments last, since only they may contain the separator).
pub fn launch_record(name: &str, program: &str, dir: &str, args: &str) -> String {
    format!("{}|{}|{}|{args}", name.replace('|', "/"), program, dir)
}

/// `launch_record` split back into its fields.
pub fn launch_fields(record: &str) -> LaunchFields {
    let mut p = record.splitn(4, '|');
    LaunchFields {
        name: p.next().unwrap_or("").to_string(),
        program: p.next().unwrap_or("").to_string(),
        dir: p.next().unwrap_or("").to_string(),
        args: p.next().unwrap_or("").to_string(),
    }
}

/// " (N characters, shortened)" when a value of `n` characters did not fit whole in the question.
fn shortened(n: Option<u64>) -> String {
    match n {
        Some(n) if n as usize > 2 * END_CHARS => format!(" ({n} characters, shortened)"),
        _ => String::new(),
    }
}

/// The approval request the voice pop-up shows and speaks. Every field comes from the engine's own
/// view of the step; nothing here is model text.
#[allow(clippy::too_many_arguments)]
pub fn approval_event(
    id: u32,
    nonce: u64,
    op: &str,
    gate: &Gate,
    app: &str,
    window: &str,
    role: &str,
    name: &str,
    value: Option<&str>,
) -> serde_json::Value {
    let wall = crate::paths::wall_ms();
    let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let full_len = value.map(|v| v.chars().count());
    // The launch record is split into its fields first and each is shortened on its own, so a long
    // program path can never push the arguments out of the question (R3-13).
    let launch = (op == "launch").then(|| launch_fields(value.unwrap_or("")));
    let (value_key, value) = match op {
        "press" => ("chord", value.map(|v| cut(v, 40))),
        "type" | "set" | "set_value" => ("value", value.map(ends)),
        _ => ("value", None),
    };
    let name = match &launch {
        Some(p) => p.name.clone(),
        None => name.to_string(),
    };
    let mut v = serde_json::json!({
        "event": "approval",
        "id": format!("a{id}"),
        "nonce": format!("{nonce:016x}"),
        "op": op,
        "app": cut(app, 60),
        "window": cut(window, 80),
        "role": role,
        "name": cut(&name, 80),
        "wall": wall,
        "expires": wall + approve::EXPIRY.as_millis() as u64,
    });
    match launch {
        Some(p) => {
            v["program"] = serde_json::Value::String(ends(&p.program));
            v["args"] = serde_json::Value::String(ends(&p.args));
            v["args_len"] = serde_json::json!(p.args.chars().count());
            v["dir"] = serde_json::Value::String(ends(&p.dir));
        }
        None => {
            if let Some(val) = value {
                v[value_key] = serde_json::Value::String(val);
            }
        }
    }
    if matches!(op, "type" | "set" | "set_value")
        && let Some(n) = full_len
    {
        v["value_len"] = serde_json::json!(n);
    }
    if let Some(d) = &gate.drop {
        v["to"] = serde_json::Value::String(cut(d, 80));
    }
    v
}

/// Tells the pop-up a request is no longer waiting (decided, expired or revoked by a stop).
pub fn approval_done(id: u32, state: &str) {
    crate::sys::pipe::broadcast(&serde_json::json!({"event": "approval_done", "id": format!("a{id}"), "state": state}).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_bodies() {
        assert_eq!(body_name("button \"OK\" [focused]").as_deref(), Some("OK"));
        assert_eq!(body_name("text \"say \\\"hi\\\"\"").as_deref(), Some("say \"hi\""));
        assert_eq!(body_name("button"), None);
    }

    fn node(depth: u16, ct: i32, id: i32, name: &str) -> crate::sys::uia::Node {
        crate::sys::uia::Node {
            depth,
            control_type: ct,
            runtime_id: vec![id],
            name: name.into(),
            caps_ok: true,
            ..Default::default()
        }
    }

    #[test]
    fn r4_2_context_comes_from_raw_nodes() {
        // A scrolled form: the default Send button is offscreen, beyond many other buttons.
        let mut nodes = vec![node(0, 50033, 1, "Form"), node(1, 50004, 2, "Subject")];
        for i in 0..100 {
            nodes.push(node(1, 50000, 10 + i, &format!("Tag {i}")));
        }
        let mut send = node(1, 50000, 999, "Send");
        send.offscreen = true;
        nodes.push(send);
        let (f, d, complete) = context_from_nodes(&nodes, false);
        assert!(complete);
        assert!(d.texts.is_empty());
        assert!(f.buttons_for(Some(&(vec![2], 50004))).iter().any(|b| b == "Send"));
        // A node whose name or role could not be read, or a button whose capabilities could not
        // be, leaves the context unknown.
        let mut bad = nodes.clone();
        bad[5].props_failed = true;
        assert!(!context_from_nodes(&bad, false).2);
        let mut bad = nodes.clone();
        bad[5].caps_ok = false;
        assert!(!context_from_nodes(&bad, false).2);
        // A dialog's texts are all of its names.
        let dialog = vec![
            node(0, 50032, 1, "Confirm"),
            node(1, 50020, 2, "Delete everything?"),
            node(1, 50000, 3, "OK"),
        ];
        let (_, d, _) = context_from_nodes(&dialog, true);
        assert_eq!(d.texts_for(Some(&(vec![3], 50000))), &["Confirm", "Delete everything?", "OK"]);
    }

    /// A node as `Uia::extract` builds it from an IsPassword read (`None`: the read failed).
    fn read_as(mut n: crate::sys::uia::Node, is_password: Option<bool>) -> crate::sys::uia::Node {
        let (password, failed) = crate::sys::uia::password_read(is_password);
        n.password = password;
        n.props_failed |= failed;
        if n.password {
            n.name.clear();
        }
        n
    }

    #[test]
    fn r5_2_a_failed_password_read_leaves_the_form_unknown() {
        // A form with an edit and a correctly named default Send button whose IsPassword read fails.
        let nodes = vec![
            node(0, 50033, 1, "Form"),
            node(1, 50004, 2, "Subject"),
            read_as(node(1, 50000, 3, "Send"), None),
        ];
        assert_eq!(nodes[2].name, "", "the name is still hidden for output");
        let (_, _, complete) = context_from_nodes(&nodes, false);
        assert!(!complete, "the context is incomplete, so Enter in the edit asks");
        // The same button as the element of a click or Enter: its name, role or capabilities are
        // unknown, so activating it asks.
        let el = approve::El::of(&nodes[2]);
        assert!(el.props_unknown);
        let p = approve::Probe {
            op: "click",
            role: "button",
            ct: 50000,
            name: &el.name,
            props_unknown: el.props_unknown,
            ..Default::default()
        };
        assert!(matches!(approve::classify(&p, approve::Mode::Ask), approve::Verdict::Ask(_)));
        // In a dialog, a failed read anywhere leaves the dialog unknown too.
        let dialog = vec![
            node(0, 50032, 1, "Confirm"),
            read_as(node(1, 50020, 2, "This is permanent"), None),
            node(1, 50000, 3, "OK"),
        ];
        assert!(!context_from_nodes(&dialog, true).2);
    }

    #[test]
    fn r5_2_a_real_password_field_is_known() {
        // A real password edit: the name is hidden, the read succeeded, the form is known.
        let nodes = vec![
            node(0, 50033, 1, "Form"),
            read_as(node(1, 50004, 2, "Password"), Some(true)),
            read_as(node(1, 50000, 3, "Sign in"), Some(false)),
        ];
        assert!(nodes[1].password && !nodes[1].props_failed && nodes[1].name.is_empty());
        let (f, _, complete) = context_from_nodes(&nodes, false);
        assert!(complete);
        assert_eq!(f.buttons_for(Some(&(vec![2], 50004))), vec!["Sign in".to_string()]);
        let el = approve::El::of(&nodes[1]);
        assert!(el.password && !el.props_unknown);
        // Typing there is refused at the stricter levels; in bypass a password the user asked for
        // is typed (its value is still never read back).
        let p = approve::Probe {
            op: "type",
            role: "edit",
            ct: 50004,
            password: true,
            editable: true,
            ..Default::default()
        };
        for mode in [approve::Mode::Ask, approve::Mode::Strict] {
            assert!(matches!(approve::classify(&p, mode), approve::Verdict::Refuse(_)));
        }
        assert_eq!(approve::classify(&p, approve::Mode::Bypass), approve::Verdict::Allow);
    }

    #[test]
    fn r4_7_selection_with_an_item_without_id_is_unknown() {
        let mut a = crate::sys::uia::Acquired::default();
        a.nodes.push(node(0, 50007, 4, "a"));
        let one = selection_hash(&a).unwrap();
        a.nodes.push(node(0, 50007, 5, "b"));
        assert_ne!(selection_hash(&a).unwrap(), one);
        a.nodes.push(crate::sys::uia::Node {
            control_type: 50007,
            ..Default::default()
        });
        assert!(selection_hash(&a).is_err());
        let cut = crate::sys::uia::Acquired {
            partial: true,
            ..Default::default()
        };
        assert!(selection_hash(&cut).is_err());
    }

    #[test]
    fn r4_7_affirmative_and_unnamed_clicks_read_their_dialog() {
        assert!(wants_dialog("click", Some("OK")));
        assert!(wants_dialog("click", Some("")));
        assert!(wants_dialog("click", None));
        assert!(!wants_dialog("click", Some("Dup")));
        assert!(!wants_dialog("press", Some("OK")));
    }
}
