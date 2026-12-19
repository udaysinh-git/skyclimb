//! The text scene: a full form per window and a delta form since a sequence number.
//!
//! Full form, one window:
//!
//! ```text
//! <screen seq=42 fg=w3>
//! w3 "Contoso Files" app=explorer.exe @960,540 1920x1080 focus=e37
//! e17 button "Copy link" @1355,496 92x35
//! e37 edit "Location" = "Mumbai office" @700,300 380x32
//! e8 checkbox "Allow editing" [checked] @1319,359 19x19
//! v12 ocr"Invoice March 2026.pdf" @363,182
//! v13 icon @25,93 19x19
//! canvas @960,550 1600x900
//! s25 red @868,774 41x65 v+12,+4
//! </screen>
//! ```
//!
//! - `eN` ids are the engine's refs for that window (act on them as usual). `vN` (pixels: OCR text,
//!   boxes, icons) and `sN` (sprites) have screen boxes only; act on them by point.
//! - `@x,y` is the centre in physical screen pixels, then the size. Plain text omits role and size.
//! - `ocr"..."` text was read by OCR and may be wrong.
//! - Sprites end with their velocity in pixels per frame.
//!
//! Delta form: `+line` added, `-id` removed, `~id fields` changed fields only (`[none]` when every
//! state flag went away), `>id @x,y wxh` moved or resized, `scrolled @x,y wxh by dx,dy` (every
//! element centred in that region moved by dx,dy), and window lines `+w5 ...`, `-w4`, `w3 fields`.
//! Lines are ordered deterministically, so equal states give equal text.

use std::collections::BTreeMap;
use std::fmt::Write;

use crate::geom::Rect;
use crate::tokens;

/// Element id: the engine's ref within a window, or the store's own namespaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Id {
    E { win: u32, r: u64 },
    V(u32),
    S(u32),
}

impl Id {
    pub fn label(&self) -> String {
        match self {
            Id::E { r, .. } => format!("e{r}"),
            Id::V(n) => format!("v{n}"),
            Id::S(n) => format!("s{n}"),
        }
    }
}

pub mod st {
    pub const DISABLED: u16 = 1;
    pub const CHECKED: u16 = 2;
    pub const MIXED: u16 = 4;
    pub const SELECTED: u16 = 8;
    pub const EXPANDED: u16 = 16;
    pub const COLLAPSED: u16 = 32;
    pub const PASSWORD: u16 = 64;
    pub const OFFSCREEN: u16 = 128;
    pub const NAMES: &[(u16, &str)] = &[
        (DISABLED, "disabled"),
        (CHECKED, "checked"),
        (MIXED, "mixed"),
        (SELECTED, "selected"),
        (EXPANDED, "expanded"),
        (COLLAPSED, "collapsed"),
        (PASSWORD, "password"),
        (OFFSCREEN, "offscreen"),
    ];
}

/// What a line shows of one element. Equality ignores velocity (sprites report state, not history).
#[derive(Clone, Debug, Default)]
pub struct View {
    pub role: String,
    pub text: String,
    pub ocr: bool,
    pub value: Option<String>,
    pub state: u16,
    pub cx: i32,
    pub cy: i32,
    pub w: i32,
    pub h: i32,
    /// Size is shown (boxes, icons, sprites; not plain text).
    pub sized: bool,
    pub vel: Option<(i32, i32)>,
    /// Sort key within the window: UIA tree order, then position for pixel elements.
    pub order: (u8, i64, i64),
}

impl PartialEq for View {
    fn eq(&self, o: &View) -> bool {
        self.role == o.role
            && self.text == o.text
            && self.ocr == o.ocr
            && self.value == o.value
            && self.state == o.state
            && self.cx == o.cx
            && self.cy == o.cy
            && (!self.sized || (self.w == o.w && self.h == o.h))
            && self.sized == o.sized
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WinView {
    pub title: String,
    pub app: String,
    pub cx: i32,
    pub cy: i32,
    pub w: i32,
    pub h: i32,
    pub focus: Option<String>,
    pub excluded: bool,
    pub canvas: Option<Rect>,
}

/// A scroll since the snapshot: elements centred in `region` moved by dx, dy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scroll {
    pub win: u32,
    pub region: Rect,
    pub dx: i32,
    pub dy: i32,
}

/// The state a scene shows: windows and their elements.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snap {
    pub fg: Option<u32>,
    pub wins: BTreeMap<u32, WinView>,
    /// Elements per window (0 is the desktop, outside every window).
    pub els: BTreeMap<u32, BTreeMap<String, View>>,
}

pub const MAX_TEXT: usize = 80;

pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for (count, c) in s.chars().enumerate() {
        if count == MAX_TEXT {
            out.push_str("...");
            break;
        }
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What a scene stores of a text: the same truncation the line shows, so a parsed scene equals
/// the store's view.
pub fn clip(s: &str) -> String {
    let mut out: String = s.chars().take(MAX_TEXT).collect();
    if s.chars().count() > MAX_TEXT {
        out.push_str("...");
    }
    out
}

fn state_str(s: u16) -> String {
    let names: Vec<&str> = st::NAMES.iter().filter(|(b, _)| s & b != 0).map(|(_, n)| *n).collect();
    if names.is_empty() {
        "[none]".into()
    } else {
        format!("[{}]", names.join(" "))
    }
}

fn text_str(v: &View) -> String {
    if v.ocr { format!("ocr{}", quote(&v.text)) } else { quote(&v.text) }
}

fn vel_str(v: (i32, i32)) -> String {
    format!(" v{:+},{:+}", v.0, v.1)
}

/// One element line, without a prefix.
pub fn line(id: &str, v: &View) -> String {
    let mut s = String::with_capacity(48);
    s.push_str(id);
    let plain = v.role == "text";
    if !plain {
        s.push(' ');
        s.push_str(&v.role);
    }
    if !v.text.is_empty() || plain {
        s.push(' ');
        s.push_str(&text_str(v));
    }
    if let Some(val) = &v.value {
        s.push_str(" = ");
        s.push_str(&quote(val));
    }
    if v.state != 0 {
        s.push(' ');
        s.push_str(&state_str(v.state));
    }
    let _ = write!(s, " @{},{}", v.cx, v.cy);
    if v.sized {
        let _ = write!(s, " {}x{}", v.w, v.h);
    }
    if let Some(vel) = v.vel.filter(|v| *v != (0, 0)) {
        s.push_str(&vel_str(vel));
    }
    s
}

fn win_line(n: u32, w: &WinView) -> String {
    if w.excluded {
        return format!("w{n} [excluded]");
    }
    let mut s = format!("w{n} {} app={} @{},{} {}x{}", quote(&w.title), w.app, w.cx, w.cy, w.w, w.h);
    if let Some(f) = &w.focus {
        let _ = write!(s, " focus={f}");
    }
    s
}

fn canvas_line(c: &Rect) -> String {
    let (cx, cy) = c.center();
    format!("canvas @{cx},{cy} {}x{}", c.w, c.h)
}

/// Roles whose long runs are summarised.
const LISTY: &[&str] = &[
    "listitem", "dataitem", "treeitem", "item", "row", "menuitem", "tabitem", "cell", "text",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    pub text: String,
    pub seq: u64,
    pub tokens: usize,
    /// Nothing changed (delta only).
    pub empty: bool,
    /// Lines were summarised or dropped to fit the budget.
    pub truncated: bool,
}

/// Element lines of one window in scene order, with long same-role runs summarised when `run_cap`
/// is set.
fn element_lines(els: &BTreeMap<String, View>, run_cap: Option<usize>) -> Vec<String> {
    let mut v: Vec<(&String, &View)> = els.iter().collect();
    v.sort_by(|a, b| a.1.order.cmp(&b.1.order).then_with(|| a.0.cmp(b.0)));
    let mut out = Vec::with_capacity(v.len());
    let mut sprites = Vec::new();
    let mut i = 0;
    while i < v.len() {
        let (id, view) = v[i];
        if id.starts_with('s') {
            sprites.push(line(id, view));
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < v.len() && v[j].1.role == view.role && !v[j].0.starts_with('s') {
            j += 1;
        }
        let run = j - i;
        match run_cap {
            Some(cap) if run > cap && LISTY.contains(&view.role.as_str()) => {
                let head = cap.saturating_sub(2).max(2);
                for (id, view) in &v[i..i + head] {
                    out.push(line(id, view));
                }
                let hidden = run - head - 1;
                out.push(format!("... {hidden} more {} ({} to {})", view.role, v[i + head].0, v[j - 2].0));
                out.push(line(v[j - 1].0, v[j - 1].1));
            }
            _ => {
                for (id, view) in &v[i..j] {
                    out.push(line(id, view));
                }
            }
        }
        i = j;
    }
    out.extend(sprites);
    out
}

/// The full scene of `wins` (in the order given) under a token budget (0: no limit).
pub fn render_full(snap: &Snap, wins: &[u32], seq: u64, budget: usize) -> Rendered {
    let head = match snap.fg {
        Some(f) => format!("<screen seq={seq} fg=w{f}>"),
        None => format!("<screen seq={seq}>"),
    };
    let build = |run_cap: Option<usize>| -> Vec<String> {
        let mut lines = vec![head.clone()];
        for n in wins {
            if let Some(w) = snap.wins.get(n) {
                lines.push(win_line(*n, w));
                if w.excluded {
                    continue;
                }
                if let Some(els) = snap.els.get(n) {
                    let mut el = element_lines(els, run_cap);
                    if let Some(c) = &w.canvas {
                        let at = el.iter().position(|l| l.starts_with('s')).unwrap_or(el.len());
                        el.insert(at, canvas_line(c));
                    }
                    lines.extend(el);
                }
            } else if *n == 0
                && let Some(els) = snap.els.get(&0)
                && !els.is_empty()
            {
                lines.push("desktop".into());
                lines.extend(element_lines(els, run_cap));
            }
        }
        lines
    };
    let mut lines = build(None);
    let mut truncated = false;
    let count = |l: &[String]| l.iter().map(|s| tokens::estimate(s) + 1).sum::<usize>() + 2;
    if budget > 0 {
        for cap in [12usize, 8, 5] {
            if count(&lines) <= budget {
                break;
            }
            lines = build(Some(cap));
            truncated = true;
        }
        if count(&lines) > budget {
            truncated = true;
            let mut kept = Vec::new();
            let mut used = 12;
            let total = lines.len();
            for l in lines {
                let t = tokens::estimate(&l) + 1;
                if used + t > budget && !kept.is_empty() {
                    break;
                }
                used += t;
                kept.push(l);
            }
            let more = total - kept.len();
            kept.push(format!("... {more} more lines (ask for the window's full scene)"));
            lines = kept;
        }
    }
    lines.push("</screen>".into());
    let text = lines.join("\n");
    Rendered {
        tokens: tokens::estimate(&text),
        text,
        seq,
        empty: false,
        truncated,
    }
}

/// `old` with the scrolls applied: what the old scene predicts after them.
pub fn predict(old: &Snap, scrolls: &[Scroll]) -> Snap {
    let mut p = old.clone();
    for s in scrolls {
        if let Some(els) = p.els.get_mut(&s.win) {
            for v in els.values_mut() {
                if s.region.contains_pt(v.cx, v.cy) {
                    v.cx += s.dx;
                    v.cy += s.dy;
                }
            }
        }
    }
    p
}

fn changed_fields(old: &View, new: &View) -> String {
    let mut s = String::new();
    if old.text != new.text || old.ocr != new.ocr {
        s.push(' ');
        s.push_str(&text_str(new));
    }
    if old.value != new.value {
        s.push_str(" = ");
        s.push_str(&quote(new.value.as_deref().unwrap_or("")));
    }
    if old.state != new.state {
        s.push(' ');
        s.push_str(&state_str(new.state));
    }
    let resized = new.sized && (old.w != new.w || old.h != new.h);
    if old.cx != new.cx || old.cy != new.cy || resized {
        let _ = write!(s, " @{},{}", new.cx, new.cy);
        if resized {
            let _ = write!(s, " {}x{}", new.w, new.h);
        }
    }
    s
}

fn win_changes(old: &WinView, new: &WinView) -> String {
    let mut s = String::new();
    if old.title != new.title {
        s.push(' ');
        s.push_str(&quote(&new.title));
    }
    if (old.cx, old.cy, old.w, old.h) != (new.cx, new.cy, new.w, new.h) {
        let _ = write!(s, " @{},{} {}x{}", new.cx, new.cy, new.w, new.h);
    }
    if old.focus != new.focus {
        let _ = write!(s, " focus={}", new.focus.as_deref().unwrap_or("none"));
    }
    if old.canvas != new.canvas {
        match &new.canvas {
            Some(c) => {
                s.push(' ');
                s.push_str(&canvas_line(c));
            }
            None => s.push_str(" canvas=none"),
        }
    }
    s
}

/// The delta from `old` (with `scrolls` since) to `new`, under a token budget (0: no limit).
pub fn render_delta(old: &Snap, new: &Snap, scrolls: &[Scroll], since: u64, seq: u64, budget: usize) -> Rendered {
    let pred = predict(old, scrolls);
    let mut lines: Vec<String> = Vec::new();
    if old.fg != new.fg
        && let Some(f) = new.fg
    {
        lines.push(format!("fg=w{f}"));
    }
    for n in old.wins.keys() {
        if !new.wins.contains_key(n) {
            lines.push(format!("-w{n}"));
        }
    }
    let empty = BTreeMap::new();
    let mut win_ids: Vec<u32> = new.wins.keys().copied().collect();
    if new.els.contains_key(&0) || old.els.contains_key(&0) {
        win_ids.insert(0, 0);
    }
    // Foreground window first, then the rest by number.
    if let Some(f) = new.fg
        && let Some(i) = win_ids.iter().position(|n| *n == f)
    {
        let f = win_ids.remove(i);
        win_ids.insert(0, f);
    }
    for n in win_ids {
        let mut wl: Vec<String> = Vec::new();
        // The line that opens this window's changes: header changes, a new window, or the bare id.
        let mut head = if n == 0 { "desktop".to_string() } else { format!("w{n}") };
        let mut announced = false;
        if n != 0 {
            let nw = &new.wins[&n];
            match old.wins.get(&n) {
                None => {
                    lines.push(format!("+{}", win_line(n, nw)));
                    announced = true;
                    if nw.excluded {
                        continue;
                    }
                }
                Some(ow) => {
                    if nw.excluded != ow.excluded {
                        lines.push(format!("-w{n}"));
                        lines.push(format!("+{}", win_line(n, nw)));
                        announced = true;
                        if nw.excluded {
                            continue;
                        }
                    } else {
                        let c = win_changes(ow, nw);
                        if !c.is_empty() {
                            head = format!("w{n}{c}");
                            lines.push(head.clone());
                            announced = true;
                        }
                    }
                }
            }
        }
        for s in scrolls.iter().filter(|s| s.win == n) {
            let (cx, cy) = s.region.center();
            wl.push(format!("scrolled @{cx},{cy} {}x{} by {},{}", s.region.w, s.region.h, s.dx, s.dy));
        }
        let o = pred.els.get(&n).unwrap_or(&empty);
        let e = new.els.get(&n).unwrap_or(&empty);
        let mut removed: Vec<&String> = o.keys().filter(|k| !e.contains_key(*k)).collect();
        removed.sort_by(|a, b| o[*a].order.cmp(&o[*b].order).then_with(|| a.cmp(b)));
        for k in removed {
            wl.push(format!("-{k}"));
        }
        let mut cur: Vec<(&String, &View)> = e.iter().collect();
        cur.sort_by(|a, b| a.1.order.cmp(&b.1.order).then_with(|| a.0.cmp(b.0)));
        for (k, v) in cur {
            match o.get(k) {
                None => wl.push(format!("+{}", line(k, v))),
                Some(ov) if ov.role != v.role || ov.sized != v.sized => {
                    wl.push(format!("-{k}"));
                    wl.push(format!("+{}", line(k, v)));
                }
                Some(ov) if ov != v => {
                    let geo_only = ov.text == v.text && ov.ocr == v.ocr && ov.value == v.value && ov.state == v.state;
                    let mut l = if geo_only {
                        format!(">{k}{}", changed_fields(ov, v))
                    } else {
                        format!("~{k}{}", changed_fields(ov, v))
                    };
                    if let Some(vel) = v.vel.filter(|v| *v != (0, 0)) {
                        l.push_str(&vel_str(vel));
                    }
                    wl.push(l);
                }
                _ => {}
            }
        }
        if !wl.is_empty() {
            if !announced {
                lines.push(head);
            }
            lines.extend(wl);
        }
    }
    let empty_delta = lines.is_empty();
    let mut truncated = false;
    if budget > 0 {
        let mut used = 12;
        let mut kept = Vec::new();
        let total = lines.len();
        for l in &lines {
            let t = tokens::estimate(l) + 1;
            if used + t > budget && !kept.is_empty() {
                break;
            }
            used += t;
            kept.push(l.clone());
        }
        if kept.len() < total {
            truncated = true;
            let more = total - kept.len();
            kept.push(format!("... {more} more changes (ask for the full scene)"));
            lines = kept;
        }
    }
    let mut text = format!("<screen seq={seq} since={since}>\n");
    if empty_delta {
        text.push_str("(no change)\n");
    }
    for l in &lines {
        text.push_str(l);
        text.push('\n');
    }
    text.push_str("</screen>");
    Rendered {
        tokens: tokens::estimate(&text),
        text,
        seq,
        empty: empty_delta,
        truncated,
    }
}

/// Parsing of the format, so tests (and consumers) can check that applying a delta to an old
/// scene gives the new scene.
pub mod parse {
    use super::*;

    struct Cur<'a> {
        s: &'a str,
    }

    impl<'a> Cur<'a> {
        fn ws(&mut self) {
            self.s = self.s.trim_start_matches(' ');
        }
        fn word(&mut self) -> &'a str {
            self.ws();
            let end = self.s.find(' ').unwrap_or(self.s.len());
            let (w, rest) = self.s.split_at(end);
            self.s = rest;
            w
        }
        fn peek(&self) -> &'a str {
            self.s.trim_start_matches(' ')
        }
        fn quoted(&mut self) -> Option<String> {
            self.ws();
            let mut chars = self.s.char_indices();
            if !matches!(chars.next(), Some((_, '"'))) {
                return None;
            }
            let mut out = String::new();
            let mut esc = false;
            for (i, c) in chars {
                if esc {
                    match c {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        c => out.push(c),
                    }
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    self.s = &self.s[i + 1..];
                    return Some(out);
                } else {
                    out.push(c);
                }
            }
            None
        }
    }

    fn state_of(s: &str) -> u16 {
        let inner = s.trim_start_matches('[').trim_end_matches(']');
        let mut v = 0;
        for w in inner.split(' ') {
            if let Some((b, _)) = st::NAMES.iter().find(|(_, n)| *n == w) {
                v |= b;
            }
        }
        v
    }

    fn pair(s: &str, sep: char) -> Option<(i32, i32)> {
        let (a, b) = s.split_once(sep)?;
        Some((a.trim_start_matches('+').parse().ok()?, b.trim_start_matches('+').parse().ok()?))
    }

    /// Fields after the id (and role, when `role` is true) into `v`.
    fn fields(c: &mut Cur, v: &mut View, role: bool) {
        if role {
            let p = c.peek();
            if !p.starts_with('"') && !p.starts_with("ocr\"") && !p.starts_with('@') {
                v.role = c.word().to_string();
            } else if p.starts_with('"') || p.starts_with("ocr\"") {
                v.role = "text".into();
            }
        }
        loop {
            let p = c.peek();
            if p.is_empty() {
                break;
            }
            if p.starts_with("ocr\"") {
                c.s = &p[3..];
                v.text = c.quoted().unwrap_or_default();
                v.ocr = true;
            } else if p.starts_with('"') {
                v.text = c.quoted().unwrap_or_default();
                v.ocr = false;
            } else if p.starts_with("= ") {
                c.word();
                v.value = c.quoted().map(|s| s.to_string());
                if v.value.as_deref() == Some("") {
                    v.value = None;
                }
            } else if p.starts_with('[') {
                let end = p.find(']').map(|i| i + 1).unwrap_or(p.len());
                v.state = state_of(&p[..end]);
                c.s = &p[end..];
            } else if let Some(at) = p.strip_prefix('@') {
                let w = at.split(' ').next().unwrap_or("");
                if let Some((x, y)) = pair(w, ',') {
                    v.cx = x;
                    v.cy = y;
                }
                c.s = &at[w.len()..];
                let n = c.peek();
                let sz = n.split(' ').next().unwrap_or("");
                if let Some((w, h)) = pair(sz, 'x') {
                    v.w = w;
                    v.h = h;
                    v.sized = true;
                    c.s = &n[sz.len()..];
                }
            } else if p.starts_with('v') && (p[1..].starts_with('+') || p[1..].starts_with('-')) {
                let w = c.word();
                v.vel = pair(&w[1..], ',');
            } else {
                c.word();
            }
        }
    }

    fn parse_line(l: &str) -> (String, View) {
        let mut c = Cur { s: l };
        let id = c.word().to_string();
        let mut v = View::default();
        fields(&mut c, &mut v, true);
        (id, v)
    }

    fn parse_win(l: &str) -> (u32, WinView) {
        let mut c = Cur { s: l };
        let n: u32 = c.word()[1..].parse().unwrap_or(0);
        let mut w = WinView::default();
        if c.peek().starts_with("[excluded]") {
            w.excluded = true;
            return (n, w);
        }
        win_fields(&mut c, &mut w);
        (n, w)
    }

    fn win_fields(c: &mut Cur, w: &mut WinView) {
        loop {
            let p = c.peek();
            if p.is_empty() {
                break;
            }
            if p.starts_with('"') {
                w.title = c.quoted().unwrap_or_default();
            } else if let Some(a) = p.strip_prefix("app=") {
                w.app = a.split(' ').next().unwrap_or("").to_string();
                c.word();
            } else if let Some(f) = p.strip_prefix("focus=") {
                let f = f.split(' ').next().unwrap_or("");
                w.focus = (f != "none").then(|| f.to_string());
                c.word();
            } else if p.starts_with("canvas=none") {
                w.canvas = None;
                c.word();
            } else if p.starts_with("canvas ") {
                c.word();
                let mut v = View::default();
                fields(c, &mut v, false);
                w.canvas = Some(Rect::new(v.cx - v.w / 2, v.cy - v.h / 2, v.w, v.h));
            } else if p.starts_with('@') {
                let mut v = View::default();
                let at = c.word();
                let sz = c.word();
                if let Some((x, y)) = pair(&at[1..], ',') {
                    v.cx = x;
                    v.cy = y;
                }
                if let Some((ww, hh)) = pair(sz, 'x') {
                    w.w = ww;
                    w.h = hh;
                }
                w.cx = v.cx;
                w.cy = v.cy;
            } else {
                c.word();
            }
        }
    }

    /// A full scene back into a snapshot (summarised scenes lose their hidden lines).
    pub fn scene(text: &str) -> Snap {
        let mut s = Snap::default();
        let mut cur: Option<u32> = None;
        for l in text.lines() {
            if l.starts_with("<screen") {
                if let Some(i) = l.find("fg=w") {
                    s.fg = l[i + 4..].trim_end_matches('>').split(' ').next().and_then(|x| x.parse().ok());
                }
                continue;
            }
            if l.starts_with("</screen") || l.starts_with("...") {
                continue;
            }
            if l == "desktop" {
                cur = Some(0);
                continue;
            }
            if l.starts_with('w') && l[1..].starts_with(|c: char| c.is_ascii_digit()) {
                let (n, w) = parse_win(l);
                s.wins.insert(n, w);
                cur = Some(n);
                continue;
            }
            if let Some(c) = l.strip_prefix("canvas ") {
                if let Some(n) = cur {
                    let mut v = View::default();
                    fields(&mut Cur { s: c }, &mut v, false);
                    if let Some(w) = s.wins.get_mut(&n) {
                        w.canvas = Some(Rect::new(v.cx - v.w / 2, v.cy - v.h / 2, v.w, v.h));
                    }
                }
                continue;
            }
            if let Some(n) = cur {
                let (id, v) = parse_line(l);
                s.els.entry(n).or_default().insert(id, v);
            }
        }
        s
    }

    /// Applies a delta's text to a parsed old scene.
    pub fn apply(old: &Snap, delta: &str) -> Snap {
        let mut s = old.clone();
        let mut cur: Option<u32> = None;
        for l in delta.lines() {
            if l.starts_with("<screen") || l.starts_with("</screen") || l.starts_with("(no change)") || l.starts_with("...") {
                continue;
            }
            if let Some(f) = l.strip_prefix("fg=w") {
                s.fg = f.parse().ok();
                continue;
            }
            if l == "desktop" {
                cur = Some(0);
                continue;
            }
            if let Some(w) = l.strip_prefix("-w") {
                let n: u32 = w.parse().unwrap_or(0);
                s.wins.remove(&n);
                s.els.remove(&n);
                continue;
            }
            if let Some(w) = l.strip_prefix("+w") {
                let (n, wv) = parse_win(&format!("w{w}"));
                s.wins.insert(n, wv);
                s.els.remove(&n);
                cur = Some(n);
                continue;
            }
            if l.starts_with('w') && l[1..].starts_with(|c: char| c.is_ascii_digit()) {
                let mut c = Cur { s: l };
                let n: u32 = c.word()[1..].parse().unwrap_or(0);
                if let Some(w) = s.wins.get_mut(&n) {
                    win_fields(&mut c, w);
                }
                cur = Some(n);
                continue;
            }
            let Some(n) = cur else { continue };
            if let Some(rest) = l.strip_prefix("scrolled ") {
                let mut v = View::default();
                let (region, by) = rest.split_once(" by ").unwrap_or((rest, "0,0"));
                fields(&mut Cur { s: region }, &mut v, false);
                let r = Rect::new(v.cx - v.w / 2, v.cy - v.h / 2, v.w, v.h);
                let (dx, dy) = pair(by, ',').unwrap_or((0, 0));
                if let Some(els) = s.els.get_mut(&n) {
                    for e in els.values_mut() {
                        if r.contains_pt(e.cx, e.cy) {
                            e.cx += dx;
                            e.cy += dy;
                        }
                    }
                }
                continue;
            }
            let els = s.els.entry(n).or_default();
            if let Some(id) = l.strip_prefix('-') {
                els.remove(id);
            } else if let Some(rest) = l.strip_prefix('+') {
                let (id, v) = parse_line(rest);
                els.insert(id, v);
            } else if let Some(rest) = l.strip_prefix('~').or_else(|| l.strip_prefix('>')) {
                let mut c = Cur { s: rest };
                let id = c.word().to_string();
                if let Some(v) = els.get_mut(&id) {
                    fields(&mut c, v, false);
                }
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(role: &str, text: &str, cx: i32, cy: i32, sized: bool) -> View {
        View {
            role: role.into(),
            text: text.into(),
            cx,
            cy,
            w: 40,
            h: 20,
            sized,
            order: (0, cy as i64, cx as i64),
            ..View::default()
        }
    }

    #[test]
    fn lines_round_trip() {
        let mut a = v("edit", "Location", 10, 20, true);
        a.value = Some("Mumbai \"office\"".into());
        a.state = st::CHECKED | st::DISABLED;
        let l = line("e37", &a);
        assert_eq!(
            l,
            "e37 edit \"Location\" = \"Mumbai \\\"office\\\"\" [disabled checked] @10,20 40x20"
        );
        let mut snap = Snap::default();
        snap.wins.insert(
            3,
            WinView {
                title: "T".into(),
                app: "x.exe".into(),
                ..WinView::default()
            },
        );
        snap.els.entry(3).or_default().insert("e37".into(), a.clone());
        let mut t = v("text", "hello", 5, 5, false);
        t.ocr = true;
        snap.els.entry(3).or_default().insert("v1".into(), t);
        let r = render_full(&snap, &[3], 1, 0);
        let back = parse::scene(&r.text);
        assert_eq!(back.els, snap.els);
    }
}
