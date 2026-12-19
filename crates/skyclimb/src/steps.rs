//! Batch steps, selectors and conditions: parsing, resolution against one read, evaluation and the
//! result text. Pure data in, data out (no UIA, no Win32), so all of it is unit tested.

use serde_json::{Map, Value};

use crate::outline::{Key, Line, role};
use crate::sys::uia::{Node, ScrollDir, normalize_newlines};

pub const MAX_STEPS: usize = 16;
pub const DEFAULT_TOTAL_MS: u64 = 10_000;
pub const MAX_TOTAL_MS: u64 = 30_000;
/// Default wait for a step's selector, `expect` or `until`.
pub const DEFAULT_STEP_MS: u64 = 2_000;
/// An `assert` looks for this long at most, so a UI that is a frame behind still passes.
pub const ASSERT_MS: u64 = 300;
/// Labels and values in step lines are cut here.
const LABEL_MAX: usize = 40;

const TEXT: i32 = 50020;
const WINDOW: i32 = 50032;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selector {
    pub role: Option<String>,
    pub name: Option<String>,
    pub id: Option<String>,
    pub within: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    Ref(u64),
    Sel(Selector),
    /// The window itself (`press` without a ref).
    Window,
    /// `{"at":"cursor"}`: what the user's pointer is on, resolved once when the call starts.
    Cursor,
}

/// All predicates given must hold. `exists: Some(false)` is `gone`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cond {
    pub subject: Option<Subject>,
    pub exists: Option<bool>,
    pub enabled: Option<bool>,
    pub value: Option<String>,
    pub checked: Option<bool>,
    pub selected: Option<bool>,
    pub text: Option<String>,
    pub dialog: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Click,
    Set,
    Check,
    Uncheck,
    Select,
    Expand,
    Collapse,
    Focus,
    Scroll(Option<ScrollDir>),
    /// Keyboard: value is the text.
    Type,
    /// Keyboard: value is a chord such as "ctrl+s".
    Press,
    /// Mouse: from the subject to `to`.
    Drag,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Action::Click => "click",
            Action::Set => "set",
            Action::Check => "check",
            Action::Uncheck => "uncheck",
            Action::Select => "select",
            Action::Expand => "expand",
            Action::Collapse => "collapse",
            Action::Focus => "focus",
            Action::Scroll(_) => "scroll",
            Action::Type => "type",
            Action::Press => "press",
            Action::Drag => "drag",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Act {
        action: Action,
        subject: Subject,
        value: Option<String>,
        expect: Option<Cond>,
        /// Drag destination.
        to: Option<Box<Subject>>,
    },
    Wait(Cond),
    Assert(Cond),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub kind: Kind,
    pub when: Option<Cond>,
    pub timeout_ms: Option<u64>,
    /// Guide and preview: a short line for the callout and for speech (at most 8 words).
    pub say: Option<String>,
    /// Guide and preview: why the step matters, for the agent to tell the user if asked.
    pub why: Option<String>,
    /// Guide: show the step with the agent pointer (route, pulse, keys) before the user does it.
    pub demo: bool,
}

/// Longest `say`, in words and characters.
pub const SAY_WORDS: usize = 8;
const SAY_CHARS: usize = 60;

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn parse_ref(s: &str) -> Result<u64, String> {
    s.trim()
        .strip_prefix('e')
        .and_then(|x| x.parse().ok())
        .ok_or_else(|| format!("bad ref {s:?}: expected eN"))
}

fn string(v: &Value, what: &str) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        _ => Err(format!("{what} must be a string")),
    }
}

fn boolean(v: &Value, what: &str) -> Result<bool, String> {
    v.as_bool().ok_or_else(|| format!("{what} must be true or false"))
}

fn known_role(r: &str) -> bool {
    r == "dialog" || (50000..=50040).any(|ct| role(ct) == r)
}

const SEL_KEYS: &[&str] = &["role", "name", "id", "within"];

/// Selector fields from `m` (only the keys in SEL_KEYS are looked at). None when none is present.
fn selector_fields(m: &Map<String, Value>) -> Result<Option<Selector>, String> {
    let get = |k: &str| m.get(k).map(|v| string(v, k)).transpose();
    let sel = Selector {
        role: get("role")?.map(|r| r.trim().to_ascii_lowercase()),
        name: get("name")?,
        id: get("id")?,
        within: get("within")?,
    };
    if sel == Selector::default() {
        return Ok(None);
    }
    if sel.role.is_none() && sel.name.is_none() && sel.id.is_none() {
        return Err("a target needs role, name or id (within only narrows it)".into());
    }
    if let Some(r) = &sel.role
        && !known_role(r)
    {
        return Err(format!("unknown role {r:?}"));
    }
    Ok(Some(sel))
}

fn selector(v: &Value) -> Result<Selector, String> {
    let m = v.as_object().ok_or("target must be an object {role,name,id,within}")?;
    if let Some(k) = m.keys().find(|k| !SEL_KEYS.contains(&k.as_str())) {
        return Err(format!("unknown target field {k:?}"));
    }
    selector_fields(m)?.ok_or_else(|| "empty target".into())
}

/// A target object: a selector, or `{"at":"cursor"}`.
pub fn target(v: &Value) -> Result<Subject, String> {
    if let Some(m) = v.as_object()
        && m.contains_key("at")
    {
        if m.len() != 1 || m.get("at").and_then(Value::as_str) != Some("cursor") {
            return Err("target at: only {\"at\":\"cursor\"}".into());
        }
        return Ok(Subject::Cursor);
    }
    Ok(Subject::Sel(selector(v)?))
}

/// `ref`, `target` or inline selector fields, at most one of them.
fn subject(m: &Map<String, Value>) -> Result<Option<Subject>, String> {
    let r = m.get("ref").map(|v| string(v, "ref").and_then(|s| parse_ref(&s))).transpose()?;
    let t = m.get("target").map(target).transpose()?;
    let inline = selector_fields(m)?;
    match (r, t, inline) {
        (None, None, None) => Ok(None),
        (Some(r), None, None) => Ok(Some(Subject::Ref(r))),
        (None, Some(s), None) => Ok(Some(s)),
        (None, None, Some(s)) => Ok(Some(Subject::Sel(s))),
        _ => Err("give one of ref, target or role/name/id".into()),
    }
}

const COND_KEYS: &[&str] = &[
    "ref", "target", "role", "name", "id", "within", "exists", "gone", "enabled", "value", "checked", "selected", "text", "dialog",
];

pub fn cond(v: &Value) -> Result<Cond, String> {
    let m = v.as_object().ok_or("a condition must be an object")?;
    if let Some(k) = m.keys().find(|k| !COND_KEYS.contains(&k.as_str())) {
        return Err(format!("unknown condition field {k:?}"));
    }
    let mut c = Cond {
        subject: subject(m)?,
        ..Default::default()
    };
    // exists/gone: true/false, or the subject itself ("e5" or a selector object).
    for (k, want) in [("exists", true), ("gone", false)] {
        let Some(v) = m.get(k) else { continue };
        if c.exists.is_some() {
            return Err("give exists or gone, not both".into());
        }
        match v {
            Value::Bool(b) => c.exists = Some(*b == want),
            Value::String(s) if c.subject.is_none() => {
                c.subject = Some(Subject::Ref(parse_ref(s)?));
                c.exists = Some(want);
            }
            Value::Object(_) if c.subject.is_none() => {
                c.subject = Some(target(v)?);
                c.exists = Some(want);
            }
            _ => return Err(format!("{k} must be true/false, a ref or a target")),
        }
    }
    c.enabled = m.get("enabled").map(|v| boolean(v, "enabled")).transpose()?;
    c.checked = m.get("checked").map(|v| boolean(v, "checked")).transpose()?;
    c.selected = m.get("selected").map(|v| boolean(v, "selected")).transpose()?;
    c.value = m.get("value").map(|v| string(v, "value")).transpose()?;
    c.text = m.get("text").map(|v| string(v, "text")).transpose()?;
    c.dialog = m.get("dialog").map(|v| string(v, "dialog")).transpose()?;
    let state = c.enabled.is_some() || c.checked.is_some() || c.selected.is_some() || c.value.is_some();
    let global = c.text.is_some() || c.dialog.is_some();
    if global && c.subject.is_some() {
        return Err("text and dialog take no ref or target".into());
    }
    if c.text.is_some() && c.dialog.is_some() {
        return Err("give text or dialog, not both".into());
    }
    if state && c.subject.is_none() {
        return Err("enabled, value, checked and selected need a ref or target".into());
    }
    if c.exists == Some(false) && state {
        return Err("gone takes no state".into());
    }
    if c.subject.is_none() && !global {
        return Err("empty condition".into());
    }
    if c.subject.is_some() && !state && c.exists.is_none() {
        c.exists = Some(true);
    }
    Ok(c)
}

const STEP_KEYS: &[&str] = &[
    "op",
    "ref",
    "target",
    "role",
    "name",
    "id",
    "within",
    "value",
    "expect",
    "when",
    "timeout_ms",
    "until",
    "that",
    "to",
    "say",
    "why",
    "demo",
];

fn scroll_dir(s: &str) -> Result<ScrollDir, String> {
    Ok(match s.trim().to_ascii_lowercase().as_str() {
        "up" => ScrollDir::Up,
        "down" => ScrollDir::Down,
        "left" => ScrollDir::Left,
        "right" => ScrollDir::Right,
        "top" => ScrollDir::Top,
        "bottom" => ScrollDir::Bottom,
        other => return Err(format!("scroll value {other:?}: up, down, left, right, top or bottom")),
    })
}

pub fn step(v: &Value) -> Result<Step, String> {
    let m = v.as_object().ok_or("a step must be an object")?;
    if let Some(k) = m.keys().find(|k| !STEP_KEYS.contains(&k.as_str())) {
        return Err(format!("unknown field {k:?}"));
    }
    let op = m.get("op").and_then(Value::as_str).ok_or("op missing")?;
    let timeout_ms = m
        .get("timeout_ms")
        .map(|v| v.as_u64().ok_or("timeout_ms must be a whole number"))
        .transpose()?;
    let when = m.get("when").map(cond).transpose()?;
    let only = |allowed: &[&str]| -> Result<(), String> {
        match m
            .keys()
            .find(|k| !["op", "timeout_ms", "when", "say", "why", "demo"].contains(&k.as_str()) && !allowed.contains(&k.as_str()))
        {
            Some(k) => Err(format!("{op} takes no {k:?}")),
            None => Ok(()),
        }
    };
    let kind = match op {
        "wait" | "assert" => {
            let key = if op == "wait" { "until" } else { "that" };
            only(&[key])?;
            let c = cond(m.get(key).ok_or_else(|| format!("{op} needs {key}"))?)?;
            if op == "wait" { Kind::Wait(c) } else { Kind::Assert(c) }
        }
        _ => {
            let value = m.get("value").map(|v| string(v, "value")).transpose()?;
            let action = match op {
                "click" => Action::Click,
                "set" => Action::Set,
                "check" => Action::Check,
                "uncheck" => Action::Uncheck,
                "select" => Action::Select,
                "expand" => Action::Expand,
                "collapse" => Action::Collapse,
                "focus" => Action::Focus,
                "scroll" => Action::Scroll(value.as_deref().map(scroll_dir).transpose()?),
                "type" => Action::Type,
                "press" => Action::Press,
                "drag" => Action::Drag,
                other => {
                    return Err(format!(
                        "unknown op {other:?} (click, set, check, uncheck, select, expand, collapse, focus, scroll, type, press, drag, wait, assert); later controls need no snapshot: name them with target"
                    ));
                }
            };
            if action == Action::Drag {
                only(&["ref", "target", "role", "name", "id", "within", "expect", "to"])?;
            } else {
                only(&["ref", "target", "role", "name", "id", "within", "value", "expect"])?;
            }
            match (action, &value) {
                (Action::Set | Action::Type | Action::Press, None) => return Err(format!("{op} needs value")),
                // A double or a right click (a context menu) by mouse on the click's owner.
                (Action::Click, Some(v)) => {
                    crate::keys::ClickHow::parse(Some(v))?;
                }
                // select with a value: the item to pick in a combo box ("select PDF" in "Format").
                (Action::Set | Action::Scroll(_) | Action::Type | Action::Press | Action::Select, _) | (_, None) => {}
                (a, Some(_)) => return Err(format!("{} takes no value", a.name())),
            }
            if action == Action::Press
                && let Some(v) = &value
            {
                // A key plan ("caret 12", "select 3+2 ctrl+b", "hold right 800") is checked where it
                // runs, against the field's text; anything else must be one chord.
                if !crate::keyplan::is_plan(v) {
                    skyclimb_input::parse_chord(v).map_err(|e| format!("press value {}: {e}", short(v)))?;
                }
            }
            let subject = match (subject(m)?, action) {
                (Some(s), _) => s,
                (None, Action::Press) => Subject::Window,
                // Scrolls the window's largest scrollable element.
                (None, Action::Scroll(Some(_))) => Subject::Window,
                (None, _) => return Err(format!("{op} needs ref or target")),
            };
            let to = match (m.get("to"), action) {
                (Some(Value::String(r)), Action::Drag) => Some(Box::new(Subject::Ref(parse_ref(r)?))),
                (Some(v @ Value::Object(_)), Action::Drag) => Some(Box::new(target(v)?)),
                (Some(_), _) => return Err("to must be a ref or a target".into()),
                (None, Action::Drag) => return Err("drag needs to (a ref or a target)".into()),
                (None, _) => None,
            };
            Kind::Act {
                action,
                subject,
                value,
                expect: m.get("expect").map(cond).transpose()?,
                to,
            }
        }
    };
    let text = |k: &str, max: usize| -> Result<Option<String>, String> {
        let Some(v) = m.get(k) else { return Ok(None) };
        let t = v.as_str().ok_or_else(|| format!("{k} must be a string"))?.trim().to_string();
        if t.chars().count() > max {
            return Err(format!("{k}: at most {max} characters"));
        }
        if crate::approve::asks_for_secret(&t) {
            return Err(format!("{k} asks for a password or a code: never shown"));
        }
        Ok(Some(t).filter(|t| !t.is_empty()))
    };
    let say = text("say", SAY_CHARS)?;
    if let Some(s) = &say
        && s.split_whitespace().count() > SAY_WORDS
    {
        return Err(format!("say: at most {SAY_WORDS} words"));
    }
    let why = text("why", 120)?;
    let demo = m.get("demo").map(|v| boolean(v, "demo")).transpose()?.unwrap_or(false);
    Ok(Step {
        kind,
        when,
        timeout_ms,
        say,
        why,
        demo,
    })
}

/// Every step, checked before anything runs. Errors name the step.
pub fn parse(steps: &[Value]) -> Result<Vec<Step>, String> {
    if steps.is_empty() {
        return Err("steps is empty".into());
    }
    if steps.len() > MAX_STEPS {
        return Err(format!("{} steps; at most {MAX_STEPS}", steps.len()));
    }
    steps
        .iter()
        .enumerate()
        .map(|(i, v)| step(v).map_err(|e| format!("step {}: {e}", i + 1)))
        .collect()
}

/// Total budget for a batch: the default, or what was asked for, never above the ceiling.
pub fn total_ms(asked: Option<u64>) -> u64 {
    asked.unwrap_or(DEFAULT_TOTAL_MS).clamp(1, MAX_TOTAL_MS)
}

// ---------------------------------------------------------------------------
// A read, as selectors and conditions see it
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Item {
    pub r: u64,
    pub parent: Option<usize>,
    pub ct: i32,
    pub name: String,
    pub id: String,
    pub enabled: bool,
    pub password: bool,
    pub value: Option<String>,
    pub toggle: Option<i32>,
    pub selected: bool,
    pub shown: String,
    pub key: Key,
    pub rect: [i32; 4],
    pub label: String,
    /// Has the Scroll pattern (for a scroll step without a ref).
    pub scroll: bool,
}

impl Item {
    pub fn of(line: &Line, n: &Node, r: u64, parent: Option<usize>) -> Item {
        Item {
            r,
            parent,
            ct: n.control_type,
            name: n.name.clone(),
            id: n.automation_id.clone(),
            enabled: n.enabled,
            password: n.password,
            value: if n.password { None } else { n.value.clone() },
            toggle: n.toggle,
            selected: n.selected,
            shown: line.shown.clone(),
            key: line.key.clone(),
            rect: n.rect,
            label: line.label.clone(),
            scroll: n.has_scroll,
        }
    }
}

/// Shown elements of one read (full, one part, or single refreshed elements).
#[derive(Debug, Clone, Default)]
pub struct View {
    pub items: Vec<Item>,
    /// False when the read was partial or covers only part of the window: absence proves nothing.
    pub complete: bool,
    /// The read itself had gaps: a single match does not prove there is only one.
    pub partial: bool,
}

impl View {
    pub fn build(lines: &[Line], nodes: &[Node], refs: &[u64], complete: bool) -> View {
        View {
            items: lines
                .iter()
                .zip(refs)
                .map(|(l, &r)| Item::of(l, &nodes[l.node], r, l.parent))
                .collect(),
            complete,
            partial: !complete,
        }
    }

    pub fn by_ref(&self, r: u64) -> Option<usize> {
        self.items.iter().position(|i| i.r == r)
    }
}

/// A name as compared: lower case, `&` accelerators removed, a trailing colon or ellipsis dropped.
pub fn norm(s: &str) -> String {
    let t = s.replace('&', "").trim().to_lowercase();
    let t = t.trim_end_matches(['\u{2026}', ':']).trim_end_matches("...").trim_end_matches(':');
    t.trim().to_string()
}

/// 2 exact (after `norm`), 1 substring, 0 no match.
fn name_rank(want: &str, name: &str) -> u8 {
    let (w, n) = (norm(want), norm(name));
    if w == n {
        2
    } else if !w.is_empty() && n.contains(&w) {
        1
    } else {
        0
    }
}

fn role_ok(want: &str, ct: i32) -> bool {
    role(ct) == want || (want == "dialog" && ct == WINDOW)
}

/// Which items lie inside `within`: descendants of that ref, or of every element whose name matches.
/// `strict`: exact names only (batch); otherwise exact names preferred, then substrings (find).
/// None means no restriction.
pub fn scope(v: &View, within: Option<&str>, strict: bool) -> Option<Vec<bool>> {
    let w = within?.trim();
    let mut container = vec![false; v.items.len()];
    if let Ok(r) = parse_ref(w) {
        if let Some(i) = v.by_ref(r) {
            container[i] = true;
        }
    } else {
        let has_kids: Vec<bool> = {
            let mut k = vec![false; v.items.len()];
            for it in &v.items {
                if let Some(p) = it.parent {
                    k[p] = true;
                }
            }
            k
        };
        let ranks: Vec<u8> = v.items.iter().map(|it| name_rank(w, &it.name)).collect();
        let best = ranks
            .iter()
            .enumerate()
            .filter(|&(i, _)| has_kids[i])
            .map(|(_, &r)| r)
            .max()
            .unwrap_or(0);
        if best == 2 || (best == 1 && !strict) {
            for (i, &r) in ranks.iter().enumerate() {
                container[i] = has_kids[i] && r == best;
            }
        }
    }
    let mut inside = vec![false; v.items.len()];
    for i in 0..v.items.len() {
        if let Some(p) = v.items[i].parent {
            inside[i] = container[p] || inside[p];
        }
    }
    Some(inside)
}

/// Matches in rank order: exact names first, then substrings, each in document order (find).
pub fn matches(v: &View, s: &Selector) -> Vec<usize> {
    ranked(v, s, false)
}

fn ranked(v: &View, s: &Selector, strict: bool) -> Vec<usize> {
    let inside = scope(v, s.within.as_deref(), strict);
    let mut hits: Vec<(u8, usize)> = Vec::new();
    for (i, it) in v.items.iter().enumerate() {
        if inside.as_ref().is_some_and(|m| !m[i]) {
            continue;
        }
        if s.role.as_deref().is_some_and(|r| !role_ok(r, it.ct)) || s.id.as_deref().is_some_and(|id| id != it.id) {
            continue;
        }
        let rank = s.name.as_deref().map_or(2, |n| name_rank(n, &it.name));
        if rank == 2 || (rank == 1 && !strict) {
            hits.push((rank, i));
        }
    }
    hits.sort_by_key(|&(rank, i)| (std::cmp::Reverse(rank), i));
    hits.into_iter().map(|(_, i)| i).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    One(usize),
    None,
    Many(Vec<usize>),
}

/// A target must be exactly one element, matched by exact name (after `norm`). Substrings are not
/// accepted: a late-bound target would otherwise bind to an element that merely contains its name
/// before the real one appears.
pub fn resolve(v: &View, s: &Selector) -> Found {
    let pick = ranked(v, s, true);
    match pick.as_slice() {
        [] => Found::None,
        [i] => Found::One(*i),
        _ => Found::Many(pick),
    }
}

// ---------------------------------------------------------------------------
// Loose matching: guessed names, items in closed lists, menus that hold a command
// ---------------------------------------------------------------------------

/// Words that carry nothing in a name the agent guessed ("the Export as PDF option", "File menu").
const FILLER: &[&str] = &[
    "the", "a", "an", "to", "as", "in", "on", "of", "for", "and", "menu", "button", "item", "option", "dialog", "window", "box", "field",
    "tab", "link",
];

const COMBOBOX: i32 = 50003;

/// The meaningful words of a name, lower case.
pub fn words(s: &str) -> Vec<String> {
    norm(s)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !FILLER.contains(w))
        .map(str::to_string)
        .collect()
}

/// At most one letter added, removed or changed.
fn one_edit(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let (s, l) = if a.len() <= b.len() { (&a, &b) } else { (&b, &a) };
    if l.len() - s.len() > 1 {
        return false;
    }
    let (mut i, mut j, mut edits) = (0, 0, 0);
    while i < s.len() && j < l.len() {
        if s[i] == l[j] {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        if s.len() == l.len() {
            i += 1;
        }
        j += 1;
    }
    edits + (l.len() - j) + (s.len() - i) <= 1
}

/// Two words are alike when equal, when one starts the other and has four letters or more
/// ("export", "exporting"), or when they are one letter apart at five letters or more.
fn word_like(a: &str, b: &str) -> bool {
    let short = a.chars().count().min(b.chars().count());
    a == b || (short >= 4 && (a.starts_with(b) || b.starts_with(a))) || (short >= 5 && one_edit(a, b))
}

/// How close a guessed name is to a real one: alike words over the larger word count, 0 to 1.
pub fn closeness(want: &str, name: &str) -> f32 {
    let (w, n) = (words(want), words(name));
    if w.is_empty() || n.is_empty() {
        return 0.0;
    }
    let hit = w.iter().filter(|x| n.iter().any(|y| word_like(x, y))).count();
    hit as f32 / w.len().max(n.len()) as f32
}

/// The least `closeness` a loose match needs.
pub const LOOSE_MIN: f32 = 0.34;

/// Roles the user acts on: a guessed name never lands on text or a container.
fn actionable(ct: i32) -> bool {
    matches!(
        ct,
        50000 | 50002 | 50003 | 50004 | 50005 | 50007 | 50011 | 50013 | 50019 | 50024 | 50029 | 50031
    )
}

/// Roles that are all "something to click" to a person: a guessed menuitem may be a button.
fn clicky(ct: i32) -> bool {
    matches!(ct, 50000 | 50005 | 50007 | 50011 | 50019 | 50024 | 50031)
}

fn role_close(want: &str, ct: i32) -> bool {
    role_ok(want, ct) || ((50000..=50040).any(|c| role(c) == want && clicky(c)) && clicky(ct))
}

/// The one control a guessed name most likely means when no control has that exact name: the best
/// `closeness` at or above LOOSE_MIN among controls a user acts on, within `within`, with a role close
/// to the one asked for, and no tie. `allow` limits where it may land (the guide starts with menus and
/// dialogs). A tie or a weak match is no match: the caller says what is there instead.
pub fn loose(v: &View, s: &Selector, allow: &dyn Fn(usize) -> bool) -> Option<usize> {
    let want = s.name.as_deref()?;
    let inside = scope(v, s.within.as_deref(), false);
    let mut best: Option<(f32, usize)> = None;
    let mut tie = false;
    for (i, it) in v.items.iter().enumerate() {
        if !allow(i) || inside.as_ref().is_some_and(|m| !m[i]) || it.password || !actionable(it.ct) {
            continue;
        }
        if s.role.as_deref().is_some_and(|r| !role_close(r, it.ct)) || s.id.as_deref().is_some_and(|id| id != it.id) {
            continue;
        }
        let c = closeness(want, &it.name);
        if c < LOOSE_MIN {
            continue;
        }
        match best {
            Some((b, _)) if (c - b).abs() < 1e-4 => tie = true,
            Some((b, _)) if c < b => {}
            _ => {
                best = Some((c, i));
                tie = false;
            }
        }
    }
    if tie { None } else { best.map(|(_, i)| i) }
}

/// The closed list a missing item is in: with no control of that name, the one combo box among the
/// allowed items (within `within` when given). "PDF" in a dialog with one "Format" combo box is that box.
pub fn closed_list(v: &View, s: &Selector, allow: &dyn Fn(usize) -> bool) -> Option<usize> {
    s.name.as_deref().filter(|n| !n.trim().is_empty())?;
    if s.role
        .as_deref()
        .is_some_and(|r| !matches!(r, "listitem" | "menuitem" | "radio" | "button"))
    {
        return None;
    }
    let inside = scope(v, s.within.as_deref(), false);
    let mut hits = v
        .items
        .iter()
        .enumerate()
        .filter(|(i, it)| it.ct == COMBOBOX && it.enabled && allow(*i) && inside.as_ref().is_none_or(|m| m[*i]))
        .map(|(i, _)| i);
    let first = hits.next()?;
    hits.next().is_none().then_some(first)
}

/// True when the combo box at `i` shows `item` as its value (the user picked it from the list).
pub fn list_shows(v: &View, i: usize, item: &str) -> bool {
    v.items[i].value.as_deref().is_some_and(|x| norm(x) == norm(item))
}

/// The menu a missing command usually lives in, by the common Windows layout.
pub fn usual_menu(name: &str) -> Option<&'static str> {
    const FILE: &[&str] = &[
        "export",
        "save",
        "print",
        "open",
        "close",
        "new",
        "exit",
        "import",
        "share",
        "properties",
        "recent",
    ];
    const EDIT: &[&str] = &["copy", "paste", "cut", "undo", "redo", "find", "replace", "select", "delete"];
    const VIEW: &[&str] = &["zoom", "fullscreen", "full", "toolbar", "status", "ruler", "layout"];
    let w = words(name);
    let has = |list: &[&str]| w.first().is_some_and(|x| list.iter().any(|y| word_like(x, y)));
    if has(FILE) {
        Some("File")
    } else if has(EDIT) {
        Some("Edit")
    } else if has(VIEW) {
        Some("View")
    } else {
        None
    }
}

/// A window or menu title that names the control that opens it: "File menu" for File, "Export" for
/// "Export…" or for a guessed "Export as PDF", "Save As" for Save.
pub fn title_names(title: &str, control: &str) -> bool {
    let (t, c) = (words(title), words(control));
    !t.is_empty()
        && !c.is_empty()
        && (t.iter().all(|x| c.iter().any(|y| word_like(x, y))) || c.iter().all(|y| t.iter().any(|x| word_like(x, y))))
}

/// What is there to act on, for a message that says what is on screen instead of a missing control:
/// up to `max` named controls among the allowed items, those closest to `want` first, as `role "name"`
/// with their ref when they have a real one (below `fake`).
pub fn on_screen(v: &View, want: Option<&str>, allow: &dyn Fn(usize) -> bool, max: usize, fake: u64) -> String {
    let mut c: Vec<(f32, usize)> = v
        .items
        .iter()
        .enumerate()
        .filter(|(i, it)| allow(*i) && actionable(it.ct) && !it.name.trim().is_empty() && !it.password)
        .map(|(i, it)| (want.map_or(0.0, |w| closeness(w, &it.name)), i))
        .collect();
    c.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
    let parts: Vec<String> = c
        .iter()
        .take(max)
        .map(|&(_, i)| {
            let it = &v.items[i];
            let r = if it.r < fake { format!("e{} ", it.r) } else { String::new() };
            format!("{r}{} {}", role(it.ct), short(&it.name))
        })
        .collect();
    if parts.is_empty() {
        "nothing to act on".into()
    } else {
        parts.join(", ")
    }
}

pub fn resolve_subject(v: &View, s: &Subject) -> Found {
    match s {
        Subject::Ref(r) => v.by_ref(*r).map_or(Found::None, Found::One),
        Subject::Sel(sel) => resolve(v, sel),
        Subject::Window | Subject::Cursor => Found::None,
    }
}

fn subjects_mut(s: &mut Step) -> Vec<&mut Subject> {
    let mut out: Vec<&mut Subject> = Vec::new();
    let mut conds: Vec<&mut Cond> = s.when.iter_mut().collect();
    match &mut s.kind {
        Kind::Act { subject, expect, to, .. } => {
            out.push(subject);
            if let Some(t) = to {
                out.push(&mut **t);
            }
            conds.extend(expect.iter_mut());
        }
        Kind::Wait(c) | Kind::Assert(c) => conds.push(c),
    }
    for c in conds {
        if let Some(x) = &mut c.subject {
            out.push(x);
        }
    }
    out
}

/// True when a step names `{"at":"cursor"}`.
pub fn uses_cursor(steps: &mut [Step]) -> bool {
    steps.iter_mut().any(|s| subjects_mut(s).into_iter().any(|x| *x == Subject::Cursor))
}

/// Replaces every `{"at":"cursor"}` with the ref it resolved to.
pub fn bind_cursor(steps: &mut [Step], r: u64) {
    for s in steps.iter_mut() {
        for x in subjects_mut(s) {
            if *x == Subject::Cursor {
                *x = Subject::Ref(r);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Conditions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ev {
    True,
    /// Not (yet) true, with what was seen instead.
    False(String),
    /// A state check on a selector that matches several elements.
    Ambiguous(Vec<usize>),
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    hay.to_lowercase().contains(&needle.trim().to_lowercase())
}

/// `dialogs`: titles of the owned dialogs and new windows of the same process, from Win32.
pub fn eval(c: &Cond, v: &View, dialogs: &[String]) -> Ev {
    let want = c.exists.unwrap_or(true);
    if let Some(t) = &c.dialog {
        let present = dialogs.iter().any(|d| contains_ci(d, t))
            || v.items
                .iter()
                .any(|it| it.ct == WINDOW && it.parent.is_some() && contains_ci(&it.name, t));
        return match (present, want) {
            (true, true) | (false, false) => Ev::True,
            (false, true) => Ev::False(format!("no dialog {}", short(t))),
            (true, false) => Ev::False(format!("dialog {} still open", short(t))),
        };
    }
    if let Some(t) = &c.text {
        let present = v.items.iter().any(|it| it.ct == TEXT && contains_ci(&it.name, t));
        return match (present, want) {
            (true, true) => Ev::True,
            (false, false) if v.complete => Ev::True,
            (false, false) => Ev::False("partial read".into()),
            (false, true) => Ev::False(format!("no text {}", short(t))),
            (true, false) => Ev::False(format!("text {} still shown", short(t))),
        };
    }
    let Some(s) = &c.subject else {
        return Ev::False("empty condition".into());
    };
    let found = resolve_subject(v, s);
    let i = match (found, want) {
        (Found::None, false) if v.complete => return Ev::True,
        (Found::None, false) => return Ev::False("partial read".into()),
        (Found::None, true) => return Ev::False("not found".into()),
        (_, false) => return Ev::False("still there".into()),
        (Found::Many(m), true) => {
            if c.enabled.is_none() && c.value.is_none() && c.checked.is_none() && c.selected.is_none() {
                return Ev::True;
            }
            return Ev::Ambiguous(m);
        }
        (Found::One(i), true) => i,
    };
    state(c, &v.items[i])
}

/// The state predicates of `c` against one element.
pub fn state(c: &Cond, it: &Item) -> Ev {
    if let Some(e) = c.enabled
        && it.enabled != e
    {
        return Ev::False(if it.enabled { "enabled" } else { "disabled" }.into());
    }
    if let Some(want) = c.checked
        && it.toggle != Some(want as i32)
    {
        return Ev::False(match it.toggle {
            None => "no toggle state".into(),
            Some(1) => "checked".into(),
            Some(2) => "mixed".into(),
            _ => "unchecked".into(),
        });
    }
    if let Some(want) = c.selected
        && it.selected != want
    {
        return Ev::False(if it.selected { "selected" } else { "not selected" }.into());
    }
    if let Some(want) = &c.value {
        if it.password {
            return Ev::False("password values are never read".into());
        }
        let now = it.value.as_deref().map(normalize_newlines);
        if now.as_deref() != Some(normalize_newlines(want).as_str()) {
            return Ev::False(format!("value is {}", now.as_deref().map_or("unreadable".into(), short)));
        }
    }
    Ev::True
}

/// Dialog titles a step names (within, dialog conditions), lower-cased.
pub fn named_dialogs(s: &Step) -> Vec<String> {
    let mut out = Vec::new();
    let mut sel = |x: &Selector| {
        if let Some(w) = &x.within
            && parse_ref(w).is_err()
        {
            out.push(w.trim().to_lowercase());
        }
        if x.role.as_deref().is_some_and(|r| r == "dialog" || r == "window")
            && let Some(n) = &x.name
        {
            out.push(n.trim().to_lowercase());
        }
    };
    let mut conds: Vec<&Cond> = s.when.iter().collect();
    match &s.kind {
        Kind::Act { subject, expect, .. } => {
            if let Subject::Sel(x) = subject {
                sel(x);
            }
            conds.extend(expect.iter());
        }
        Kind::Wait(c) | Kind::Assert(c) => conds.push(c),
    }
    let mut dialogs = Vec::new();
    for c in conds {
        if let Some(Subject::Sel(x)) = &c.subject {
            sel(x);
        }
        if let Some(d) = &c.dialog {
            dialogs.push(d.trim().to_lowercase());
        }
    }
    out.extend(dialogs);
    out.retain(|s| !s.is_empty());
    out
}

/// True when one of `names` (from `named_dialogs`) is part of `title`.
pub fn names_dialog(names: &[String], title: &str) -> bool {
    let t = title.to_lowercase();
    names.iter().any(|n| t.contains(n.as_str()))
}

// ---------------------------------------------------------------------------
// Result text
// ---------------------------------------------------------------------------

pub fn short(s: &str) -> String {
    let one_line: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut q = String::from("\"");
    let n = one_line.chars().count();
    if n > LABEL_MAX {
        q.extend(one_line.chars().take(LABEL_MAX - 1));
        q.push('\u{2026}');
    } else {
        q.push_str(&one_line);
    }
    q.push('"');
    q
}

pub fn selector_label(s: &Selector) -> String {
    let mut parts = Vec::new();
    if let Some(r) = &s.role {
        parts.push(r.clone());
    }
    if let Some(n) = &s.name {
        parts.push(short(n));
    }
    if let Some(id) = &s.id {
        parts.push(format!("#{}", short(id)));
    }
    if let Some(w) = &s.within {
        parts.push(format!("in {}", if parse_ref(w).is_ok() { w.clone() } else { short(w) }));
    }
    parts.join(" ")
}

pub fn subject_label(s: &Subject) -> String {
    match s {
        Subject::Ref(r) => format!("e{r}"),
        Subject::Sel(x) => selector_label(x),
        Subject::Window => "window".into(),
        Subject::Cursor => "at cursor".into(),
    }
}

pub fn cond_label(c: &Cond) -> String {
    let gone = c.exists == Some(false);
    if let Some(d) = &c.dialog {
        return format!("dialog {}{}", short(d), if gone { " closed" } else { "" });
    }
    if let Some(t) = &c.text {
        return format!("text {}{}", short(t), if gone { " gone" } else { "" });
    }
    let mut s = c.subject.as_ref().map(subject_label).unwrap_or_default();
    if gone {
        s.push_str(" gone");
    }
    if let Some(e) = c.enabled {
        s.push_str(if e { " enabled" } else { " disabled" });
    }
    if let Some(v) = c.checked {
        s.push_str(if v { " checked" } else { " unchecked" });
    }
    if let Some(v) = c.selected {
        s.push_str(if v { " selected" } else { " not selected" });
    }
    if let Some(v) = &c.value {
        s.push_str(&format!(" = {}", short(v)));
    }
    if c.exists == Some(true) && c.enabled.is_none() && c.checked.is_none() && c.selected.is_none() && c.value.is_none() {
        s.push_str(" exists");
    }
    s
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Verified,
    Dispatched,
    Unknown,
    Failed,
    NotRun,
}

impl Mark {
    pub fn sym(self) -> char {
        match self {
            Mark::Verified => '\u{2713}',
            Mark::Dispatched => '\u{b7}',
            Mark::Unknown => '?',
            Mark::Failed => '\u{2717}',
            Mark::NotRun => '\u{2013}',
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Mark::Verified => "verified",
            Mark::Dispatched => "dispatched",
            Mark::Unknown => "unknown",
            Mark::Failed => "failed",
            Mark::NotRun => "not_run",
        }
    }
}

#[derive(Debug, Clone)]
pub struct StepLine {
    pub mark: Mark,
    pub text: String,
    /// Wait, assert or an action with `expect`: an explicit check of the outcome.
    pub check: bool,
    /// Skipped because its `when` was false.
    pub skipped: bool,
}

/// The step's own text before it runs: `click "OK"`, `set e5 = "x"`, `wait text "59"`.
pub fn describe(s: &Step) -> String {
    match &s.kind {
        Kind::Act {
            action,
            subject,
            value,
            to,
            ..
        } => {
            let mut t = format!("{} {}", action.name(), subject_label(subject));
            if let Some(d) = to {
                t.push_str(&format!(" to {}", subject_label(d)));
            }
            if let (Some(v), Action::Type) = (value, action) {
                // Typed text is not echoed back.
                t.push_str(&format!(" ({} chars)", v.chars().count()));
            } else if let Some(v) = value {
                t.push_str(&format!(" {} {}", if *action == Action::Set { "=" } else { "" }, short(v)));
                t = t.replace("  ", " ");
            }
            t
        }
        Kind::Wait(c) => format!("wait {}", cond_label(c)),
        Kind::Assert(c) => format!("assert {}", cond_label(c)),
    }
}

/// VERIFIED when every step that ran is verified, or the batch ends in a passing outcome check (wait,
/// assert or expect) after steps that could only be dispatched. DONE when it ran to the end without that proof.
pub fn headline(lines: &[StepLine], stop: Option<(usize, &str)>) -> String {
    let n = lines.len();
    if let Some((at, why)) = stop {
        if why.starts_with("NEEDS_APPROVAL") {
            return format!("{why} \u{b7} step {} of {n}, {at} done", at + 1);
        }
        if let Some(src) = why.strip_prefix("by user") {
            return format!("STOPPED by user{src} {at}/{n} at step {}", at + 1);
        }
        return format!("STOPPED {}/{n} at step {}: {why}", at, at + 1);
    }
    let ran: Vec<&StepLine> = lines.iter().filter(|l| !l.skipped).collect();
    let all = ran.iter().all(|l| l.mark == Mark::Verified);
    let ends_checked = ran.last().is_some_and(|l| l.check && l.mark == Mark::Verified)
        && ran.iter().all(|l| matches!(l.mark, Mark::Verified | Mark::Dispatched));
    if all || ends_checked {
        format!("VERIFIED {n}/{n}")
    } else {
        format!("DONE {n}/{n}")
    }
}

/// R5-10: how a run ended, typed, for a reply that must not be read from prose (the voice
/// pop-up's direct commands). `Failed` is only a recognised failure before anything was sent, the
/// one case a model may try another way; anything it does not recognise is `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Approval,
    Refused,
    Stopped,
    Failed,
    Unknown,
}

impl Outcome {
    pub fn code(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Approval => "approval",
            Outcome::Refused => "refused",
            Outcome::Stopped => "stopped",
            Outcome::Failed => "failed",
            Outcome::Unknown => "unknown",
        }
    }
}

/// Failures that are known to come before anything was sent: the target was not found or not
/// unique, or the step could not be built.
const BEFORE_DISPATCH: &[&str] = &[
    "not_found",
    "ambiguous",
    "nothing in the window can scroll",
    "pattern on this element",
    "stale e",
    "unknown e",
    "has no RuntimeId",
    "element is gone",
    "focus did not land",
    "needs a ref or target",
];

/// The typed outcome of a run from its step lines and the stop, if any.
pub fn outcome(lines: &[StepLine], stop: Option<(usize, &str)>) -> Outcome {
    if lines.iter().any(|l| l.mark == Mark::Unknown) {
        return Outcome::Unknown;
    }
    let Some((at, why)) = stop else { return Outcome::Ok };
    if why.starts_with("NEEDS_APPROVAL") {
        return Outcome::Approval;
    }
    if why.starts_with("by user") {
        return Outcome::Stopped;
    }
    // Something already went out: the run is not a clean failure a model may redo.
    if lines[..at.min(lines.len())]
        .iter()
        .any(|l| matches!(l.mark, Mark::Verified | Mark::Dispatched))
    {
        return Outcome::Unknown;
    }
    let mark = lines.get(at).map(|l| l.mark);
    if why.contains("refused") || why.contains("not approved") || why.contains("guide mode:") || why.contains("took over") {
        return Outcome::Refused;
    }
    if matches!(mark, Some(Mark::Failed | Mark::NotRun)) && BEFORE_DISPATCH.iter().any(|w| why.contains(w)) {
        return Outcome::Failed;
    }
    Outcome::Unknown
}

pub fn render_lines(lines: &[StepLine]) -> String {
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate() {
        out.push_str(&format!("{} {} {}\n", i + 1, l.mark.sym(), l.text));
    }
    out
}

/// `e12 button "OK"` lines for candidates or find results.
pub fn item_lines(v: &View, idx: &[usize]) -> String {
    let mut out = String::new();
    for &i in idx {
        let it = &v.items[i];
        out.push_str(&format!("e{} {}\n", it.r, it.shown));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outline::quote;
    use serde_json::json;

    fn item(r: u64, parent: Option<usize>, ct: i32, name: &str) -> Item {
        Item {
            r,
            parent,
            ct,
            name: name.into(),
            enabled: true,
            shown: format!("{} {}", role(ct), quote(name)),
            ..Default::default()
        }
    }

    /// window "Main" > [button "Save", button "Save As", button "Dup", button "Dup", text "Status: ok",
    /// window "Save As" > [edit "File name:", button "OK", button "Cancel"]]
    fn view() -> View {
        // Parents are positions in this list; the "Save As" window is position 6.
        let mut edit = item(8, Some(6), 50004, "File name:");
        edit.value = Some("a.txt".into());
        let mut cb = item(11, Some(0), 50002, "Remember");
        cb.toggle = Some(0);
        View {
            items: vec![
                item(1, None, WINDOW, "Main"),
                item(2, Some(0), 50000, "Save"),
                item(3, Some(0), 50000, "Save As"),
                item(4, Some(0), 50000, "Dup"),
                item(5, Some(0), 50000, "Dup"),
                item(6, Some(0), TEXT, "Status: ok"),
                item(7, Some(0), WINDOW, "Save As"),
                edit,
                item(9, Some(6), 50000, "OK"),
                item(10, Some(6), 50000, "Cancel"),
                cb,
            ],
            complete: true,
            partial: false,
        }
    }

    fn sel(role: Option<&str>, name: Option<&str>, within: Option<&str>) -> Selector {
        Selector {
            role: role.map(Into::into),
            name: name.map(Into::into),
            id: None,
            within: within.map(Into::into),
        }
    }

    #[test]
    fn exact_name_beats_substring() {
        let v = view();
        // "Save" is part of Save As (button and window): only the exact name is a target.
        assert_eq!(resolve(&v, &sel(Some("button"), Some("save"), None)), Found::One(1));
        assert_eq!(resolve(&v, &sel(None, Some("CANCEL"), None)), Found::One(9));
        // A substring is never a target (late binding would pick the wrong element), but find lists it.
        assert_eq!(resolve(&v, &sel(None, Some("ancel"), None)), Found::None);
        assert_eq!(matches(&v, &sel(None, Some("ancel"), None)), vec![9]);
        // Colons, accelerators and case do not matter.
        assert_eq!(resolve(&v, &sel(None, Some("file NAME"), None)), Found::One(7));
        assert_eq!(norm("&Save as..."), "save as");
    }

    #[test]
    fn ambiguity_and_absence() {
        let v = view();
        assert_eq!(resolve(&v, &sel(None, Some("Dup"), None)), Found::Many(vec![3, 4]));
        assert_eq!(resolve(&v, &sel(None, Some("Nope"), None)), Found::None);
        assert_eq!(resolve(&v, &sel(Some("edit"), None, None)), Found::One(7));
    }

    #[test]
    fn within_by_name_and_ref() {
        let v = view();
        assert_eq!(resolve(&v, &sel(Some("button"), Some("OK"), Some("save as"))), Found::One(8));
        assert_eq!(resolve(&v, &sel(Some("button"), Some("Save"), Some("Save As"))), Found::None);
        // Strict within: "Save" is not the "Save As" window.
        assert_eq!(resolve(&v, &sel(Some("button"), Some("OK"), Some("Save"))), Found::None);
        assert_eq!(matches(&v, &sel(Some("button"), Some("OK"), Some("Save"))), vec![8]);
        assert_eq!(resolve(&v, &sel(Some("edit"), None, Some("e7"))), Found::One(7));
        assert_eq!(resolve(&v, &sel(Some("edit"), None, Some("e99"))), Found::None);
        // "dialog" is an alias for window.
        assert_eq!(resolve(&v, &sel(Some("dialog"), Some("Save As"), None)), Found::One(6));
    }

    #[test]
    fn ranked_matches_for_find() {
        let v = view();
        assert_eq!(matches(&v, &sel(None, Some("save"), None)), vec![1, 2, 6]);
        assert_eq!(item_lines(&v, &[1]), "e2 button \"Save\"\n");
    }

    #[test]
    fn conditions() {
        let v = view();
        let c = |j: Value| cond(&j).unwrap();
        assert_eq!(eval(&c(json!({"text":"status: OK"})), &v, &[]), Ev::True);
        assert!(matches!(eval(&c(json!({"text":"Saved"})), &v, &[]), Ev::False(_)));
        assert_eq!(eval(&c(json!({"text":"Saved","gone":true})), &v, &[]), Ev::True);
        assert_eq!(eval(&c(json!({"dialog":"save as"})), &v, &[]), Ev::True);
        assert_eq!(eval(&c(json!({"dialog":"Confirm"})), &v, &["Confirm".into()]), Ev::True);
        assert!(matches!(eval(&c(json!({"dialog":"Save As","gone":true})), &v, &[]), Ev::False(_)));
        assert_eq!(eval(&c(json!({"ref":"e8","value":"a.txt"})), &v, &[]), Ev::True);
        assert_eq!(
            eval(&c(json!({"ref":"e8","value":"b"})), &v, &[]),
            Ev::False("value is \"a.txt\"".into())
        );
        assert_eq!(eval(&c(json!({"name":"Remember","checked":false})), &v, &[]), Ev::True);
        assert_eq!(eval(&c(json!({"exists":{"name":"Cancel"}})), &v, &[]), Ev::True);
        assert_eq!(eval(&c(json!({"gone":"e9"})), &v, &[]), Ev::False("still there".into()));
        assert_eq!(eval(&c(json!({"gone":"e99"})), &v, &[]), Ev::True);
        // exists on several matches is fine; a state check on several is ambiguous.
        assert_eq!(eval(&c(json!({"name":"Dup"})), &v, &[]), Ev::True);
        assert_eq!(eval(&c(json!({"name":"Dup","enabled":true})), &v, &[]), Ev::Ambiguous(vec![3, 4]));
    }

    #[test]
    fn partial_reads_prove_no_absence() {
        let mut v = view();
        v.complete = false;
        let c = |j: Value| cond(&j).unwrap();
        assert!(matches!(eval(&c(json!({"gone":"e99"})), &v, &[]), Ev::False(_)));
        assert!(matches!(eval(&c(json!({"text":"zzz","gone":true})), &v, &[]), Ev::False(_)));
    }

    #[test]
    fn passwords_are_never_compared() {
        let mut v = view();
        v.items[7].password = true;
        v.items[7].value = None;
        let c = cond(&json!({"ref":"e8","value":"a.txt"})).unwrap();
        assert_eq!(eval(&c, &v, &[]), Ev::False("password values are never read".into()));
    }

    #[test]
    fn bad_conditions() {
        for bad in [
            json!({}),
            json!({"text":"x","ref":"e1"}),
            json!({"enabled":true}),
            json!({"ref":"e1","gone":true,"value":"x"}),
            json!({"ref":"e1","colour":"red"}),
            json!({"exists":true,"gone":true,"ref":"e1"}),
            json!({"role":"blob"}),
            json!({"within":"x"}),
        ] {
            assert!(cond(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn step_forms() {
        let s = step(&json!({"op":"click","ref":"e12"})).unwrap();
        assert_eq!(
            s.kind,
            Kind::Act {
                action: Action::Click,
                subject: Subject::Ref(12),
                value: None,
                expect: None,
                to: None
            }
        );
        let s = step(&json!({"op":"set","target":{"role":"edit","within":"Save As"},"value":"Q4.pdf","timeout_ms":500})).unwrap();
        assert_eq!(s.timeout_ms, Some(500));
        assert_eq!(describe(&s), "set edit in \"Save As\" = \"Q4.pdf\"");
        // Inline selector fields work like target.
        let s = step(&json!({"op":"click","name":"OK","within":"Save As","expect":{"dialog":"Save As","gone":true}})).unwrap();
        assert_eq!(describe(&s), "click \"OK\" in \"Save As\"");
        let s = step(&json!({"op":"wait","until":{"text":"59"}})).unwrap();
        assert_eq!(describe(&s), "wait text \"59\"");
        let s = step(&json!({"op":"scroll","ref":"e3","value":"down"})).unwrap();
        assert!(matches!(
            s.kind,
            Kind::Act {
                action: Action::Scroll(Some(ScrollDir::Down)),
                ..
            }
        ));
        for bad in [
            json!({"op":"click"}),
            json!({"op":"set","ref":"e1"}),
            json!({"op":"click","ref":"e1","value":"x"}),
            json!({"op":"click","ref":"e1","value":"triple"}),
            json!({"op":"click","ref":"e1","target":{"name":"x"}}),
            json!({"op":"fly","ref":"e1"}),
            json!({"op":"wait"}),
            json!({"op":"wait","until":{"text":"x"},"ref":"e1"}),
            json!({"op":"click","ref":"12"}),
            json!({"op":"scroll","ref":"e1","value":"sideways"}),
            json!({"op":"click","taget":{"name":"x"}}),
            json!({"op":"click","ref":"e1","timeout_ms":-5}),
            json!({"op":"type","ref":"e1"}),
            json!({"op":"press","value":"ctrl+nope"}),
            json!({"op":"drag","ref":"e1"}),
            json!({"op":"drag","ref":"e1","to":"e2","value":"x"}),
            json!({"op":"click","ref":"e1","to":"e2"}),
        ] {
            assert!(step(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn double_and_right_clicks_are_click_steps() {
        for v in ["double", "right"] {
            let s = step(&json!({"op":"click","ref":"e4","value":v})).unwrap();
            assert!(matches!(&s.kind, Kind::Act { action: Action::Click, value: Some(x), .. } if x == v));
        }
    }

    #[test]
    fn keyboard_and_drag_steps() {
        let s = step(&json!({"op":"type","ref":"e4","value":"hello"})).unwrap();
        assert_eq!(describe(&s), "type e4 (5 chars)");
        let s = step(&json!({"op":"press","value":"ctrl+s"})).unwrap();
        assert!(matches!(
            &s.kind,
            Kind::Act {
                subject: Subject::Window,
                action: Action::Press,
                ..
            }
        ));
        assert_eq!(describe(&s), "press window \"ctrl+s\"");
        let s = step(&json!({"op":"drag","ref":"e1","to":{"name":"Drop here"}})).unwrap();
        assert_eq!(describe(&s), "drag e1 to \"Drop here\"");
        let s = step(&json!({"op":"drag","ref":"e1","to":"e9"})).unwrap();
        assert!(matches!(&s.kind, Kind::Act { to: Some(t), .. } if **t == Subject::Ref(9)));
    }

    #[test]
    fn limits() {
        let one = json!({"op":"click","ref":"e1"});
        assert_eq!(parse(&vec![one.clone(); 16]).map(|v| v.len()), Ok(16));
        assert!(parse(&vec![one.clone(); 17]).unwrap_err().contains("at most 16"));
        assert!(parse(&[]).is_err());
        let err = parse(&[one, json!({"op":"set","ref":"e1"})]).unwrap_err();
        assert!(err.starts_with("step 2:"), "{err}");
        assert_eq!(total_ms(None), 10_000);
        assert_eq!(total_ms(Some(60_000)), 30_000);
        assert_eq!(total_ms(Some(500)), 500);
    }

    #[test]
    fn dialog_names_from_later_steps() {
        let s = step(&json!({"op":"set","target":{"role":"edit","within":"Save As"},"value":"x"})).unwrap();
        assert_eq!(named_dialogs(&s), vec!["save as".to_string()]);
        let s = step(&json!({"op":"click","ref":"e2","expect":{"dialog":"Confirm"}})).unwrap();
        assert!(names_dialog(&named_dialogs(&s), "Confirm Save As"));
        let s = step(&json!({"op":"click","ref":"e2","expect":{"dialog":"Confirm"}})).unwrap();
        assert!(!names_dialog(&named_dialogs(&s), "Replace?"));
        let s = step(&json!({"op":"click","target":{"name":"OK","within":"e5"}})).unwrap();
        assert!(named_dialogs(&s).is_empty());
    }

    #[test]
    fn r5_10_outcomes_are_typed() {
        let l = |mark| StepLine {
            mark,
            text: String::new(),
            check: false,
            skipped: false,
        };
        assert_eq!(outcome(&[l(Mark::Verified)], None), Outcome::Ok);
        assert_eq!(outcome(&[l(Mark::NotRun)], Some((0, "NEEDS_APPROVAL id=a1: x"))), Outcome::Approval);
        assert_eq!(outcome(&[l(Mark::NotRun)], Some((0, "by user (hotkey)"))), Outcome::Stopped);
        // An ordinary failure is not a STOP, whatever the headline says.
        assert_eq!(outcome(&[l(Mark::Failed)], Some((0, "not_found: \"Nope\""))), Outcome::Failed);
        assert_eq!(
            outcome(&[l(Mark::Failed)], Some((0, "press: refused: password field"))),
            Outcome::Refused
        );
        // A failure after the key went out, or one not recognised, is unknown, never handed on.
        assert_eq!(
            outcome(&[l(Mark::Failed)], Some((0, "press: did not take effect"))),
            Outcome::Unknown
        );
        assert_eq!(
            outcome(&[l(Mark::Dispatched), l(Mark::Failed)], Some((1, "not_found: x"))),
            Outcome::Unknown
        );
        assert_eq!(outcome(&[l(Mark::Unknown)], Some((0, "unknown delivery: x"))), Outcome::Unknown);
    }

    #[test]
    fn headlines() {
        let l = |mark, check| StepLine {
            mark,
            text: String::new(),
            check,
            skipped: false,
        };
        assert_eq!(headline(&[l(Mark::Verified, false), l(Mark::Verified, true)], None), "VERIFIED 2/2");
        assert_eq!(
            headline(&[l(Mark::Dispatched, false), l(Mark::Verified, true)], None),
            "VERIFIED 2/2"
        );
        assert_eq!(headline(&[l(Mark::Verified, true), l(Mark::Dispatched, false)], None), "DONE 2/2");
        assert_eq!(
            headline(
                &[l(Mark::Verified, false), l(Mark::Failed, false), l(Mark::NotRun, false)],
                Some((1, "x"))
            ),
            "STOPPED 1/3 at step 2: x"
        );
        assert_eq!(
            headline(
                &[l(Mark::Verified, false), l(Mark::NotRun, false)],
                Some((1, "by user (hotkey ctrl+alt+backspace)"))
            ),
            "STOPPED by user (hotkey ctrl+alt+backspace) 1/2 at step 2"
        );
        assert_eq!(
            headline(
                &[l(Mark::NotRun, false)],
                Some((0, "NEEDS_APPROVAL id=a1: click button \"Send\" in w1 \"x\""))
            ),
            "NEEDS_APPROVAL id=a1: click button \"Send\" in w1 \"x\" \u{b7} step 1 of 1, 0 done"
        );
        let text = render_lines(&[
            StepLine {
                mark: Mark::Verified,
                text: "click \"Export PDF\" \u{2192} dialog \"Save As\"".into(),
                check: false,
                skipped: false,
            },
            l(Mark::NotRun, false),
        ]);
        assert_eq!(text, "1 \u{2713} click \"Export PDF\" \u{2192} dialog \"Save As\"\n2 \u{2013} \n");
    }

    #[test]
    fn cursor_targets() {
        let mut v = parse(&[
            json!({"op":"click","target":{"at":"cursor"},"expect":{"exists":{"at":"cursor"}}}),
            json!({"op":"drag","ref":"e1","to":{"at":"cursor"}}),
        ])
        .unwrap();
        assert_eq!(describe(&v[0]), "click at cursor");
        assert!(uses_cursor(&mut v));
        bind_cursor(&mut v, 7);
        assert!(!uses_cursor(&mut v));
        assert_eq!(describe(&v[0]), "click e7");
        assert_eq!(describe(&v[1]), "drag e1 to e7");
        assert!(step(&json!({"op":"click","target":{"at":"mouse"}})).is_err());
        assert!(step(&json!({"op":"click","target":{"at":"cursor","name":"x"}})).is_err());
    }

    /// window "Main" > [button "File", button "View", text "Status", window "File menu" > [button
    /// "Export…", button "Print"], window "Export" > [combobox "Format:" = "PNG", button "Save",
    /// button "Cancel"], button "Send now", button "Send report"]
    fn guide_view() -> View {
        let mut fmt = item(9, Some(7), COMBOBOX, "Format:");
        fmt.value = Some("PNG".into());
        View {
            items: vec![
                item(1, None, WINDOW, "Main"),
                item(2, Some(0), 50000, "File"),
                item(3, Some(0), 50000, "View"),
                item(4, Some(0), TEXT, "Status"),
                item(5, Some(0), WINDOW, "File menu"),
                item(6, Some(4), 50000, "Export\u{2026}"),
                item(7, Some(4), 50000, "Print"),
                item(8, Some(0), WINDOW, "Export"),
                fmt,
                item(10, Some(7), 50000, "Save"),
                item(11, Some(7), 50000, "Cancel"),
                item(12, Some(0), 50000, "Send now"),
                item(13, Some(0), 50000, "Send report"),
            ],
            complete: true,
            partial: false,
        }
    }

    #[test]
    fn guessed_names_match_the_closest_control_or_none() {
        let v = guide_view();
        let all = |_: usize| true;
        // "Export as PDF" is the Export… button: no exact name, one close match.
        assert_eq!(resolve(&v, &sel(None, Some("Export as PDF"), None)), Found::None);
        assert_eq!(loose(&v, &sel(None, Some("Export as PDF"), None), &all), Some(5));
        // A guessed role of the same kind (a menu item that is a button) still matches.
        assert_eq!(loose(&v, &sel(Some("menuitem"), Some("Export"), None), &all), Some(5));
        // One letter off.
        assert_eq!(
            loose(&v, &sel(None, Some("Prnt"), None), &all),
            None,
            "four letters: too short to guess"
        );
        assert_eq!(loose(&v, &sel(None, Some("Cancell"), None), &all), Some(10));
        // A tie is no match: "Send" could be either.
        assert_eq!(loose(&v, &sel(None, Some("Send"), None), &all), None);
        // Text never matches, and nothing far off does.
        assert_eq!(loose(&v, &sel(None, Some("Status bar"), None), &all), None);
        assert_eq!(loose(&v, &sel(None, Some("Publish"), None), &all), None);
        // `allow` limits where it may land.
        assert_eq!(loose(&v, &sel(None, Some("Export as PDF"), None), &|i| i != 5), None);
        assert!(closeness("Export as PDF", "Export\u{2026}") >= LOOSE_MIN);
        assert!(one_edit("cancel", "cancell") && !one_edit("cancel", "cancle"));
    }

    #[test]
    fn items_of_closed_lists_and_usual_menus() {
        let v = guide_view();
        let all = |_: usize| true;
        // "PDF" is not a control: it is in the one combo box.
        assert_eq!(closed_list(&v, &sel(None, Some("PDF"), None), &all), Some(8));
        assert_eq!(closed_list(&v, &sel(Some("listitem"), Some("PDF"), Some("Export")), &all), Some(8));
        assert_eq!(closed_list(&v, &sel(Some("edit"), Some("PDF"), None), &all), None);
        assert!(!list_shows(&v, 8, "pdf"));
        let mut v2 = v.clone();
        v2.items[8].value = Some("PDF".into());
        assert!(list_shows(&v2, 8, "pdf"));
        assert_eq!(usual_menu("Export as PDF"), Some("File"));
        assert_eq!(usual_menu("Paste"), Some("Edit"));
        assert_eq!(usual_menu("Zoom in"), Some("View"));
        assert_eq!(usual_menu("Format"), None);
    }

    #[test]
    fn titles_name_the_control_that_opened_them() {
        assert!(title_names("File menu", "File"));
        assert!(title_names("Export", "Export\u{2026}"));
        assert!(title_names("Export", "Export as PDF"));
        assert!(title_names("Save As", "Save"));
        assert!(!title_names("View menu", "File"));
        assert!(!title_names("", "File"));
    }

    #[test]
    fn on_screen_lists_the_closest_first() {
        let v = guide_view();
        let in_dialog = |i: usize| v.items[i].parent == Some(7);
        let s = on_screen(&v, Some("Save as PDF"), &in_dialog, 2, 1000);
        assert_eq!(s, "e10 button \"Save\", e9 combobox \"Format:\"");
        assert_eq!(on_screen(&v, None, &|_| false, 3, 1000), "nothing to act on");
    }

    #[test]
    fn short_labels() {
        assert_eq!(short("a\nb"), "\"a b\"");
        assert_eq!(short(&"x".repeat(50)).chars().count(), 42);
    }
}
