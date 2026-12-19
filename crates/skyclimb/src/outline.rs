//! Node list -> compact text outline.
//!
//! Grammar, one element per line, two spaces of indent per (rendered) depth:
//!   e<N> <role> "<name>" = "<value>" [state] [state]
//!   e<N> text "<name>"
//! The name is omitted when empty. Offscreen elements and unnamed, pattern-less
//! pane/group/custom containers are not printed; their children move up a level.
//! Names and values are cut at MAX_TEXT chars when shown; comparisons use the full text.

use crate::sys::uia::Node;

pub const MAX_TEXT: usize = 80;

/// Element identity across reads: (RuntimeId, ControlType).
pub type Key = (Vec<i32>, i32);

/// One rendered line.
#[derive(Debug, Clone)]
pub struct Line {
    pub key: Key,
    /// Rendered depth (after collapsing layout containers).
    pub depth: usize,
    /// Index of the parent line in the same list.
    pub parent: Option<usize>,
    /// Full, untruncated line body (used to compare reads).
    pub body: String,
    /// Body as shown, with long text cut.
    pub shown: String,
    /// Cached BoundingRectangle (left, top, right, bottom), physical pixels. Never printed.
    pub rect: [i32; 4],
    /// Short text for the on-screen pointer: the name cut at LABEL_CHARS, or the role when unnamed.
    pub label: String,
    /// Index of the node this line shows, in the read it came from.
    pub node: usize,
}

/// Longest pointer label, in characters (the overlay's own limit).
pub const LABEL_CHARS: usize = skyclimb_overlay::MAX_LABEL_CHARS;

/// The name cut to `LABEL_CHARS` characters (with an ellipsis), or the role when the name is blank.
pub fn label(n: &Node) -> String {
    let name = n.name.trim();
    if name.is_empty() {
        return role(n.control_type).to_string();
    }
    if name.chars().count() <= LABEL_CHARS {
        return name.to_string();
    }
    let mut s: String = name.chars().take(LABEL_CHARS - 1).collect();
    s.push('\u{2026}');
    s
}

/// CLI rendering with per-render refs (the MCP server uses session refs instead).
pub struct Outline {
    pub text: String,
    pub lines: usize,
}

pub fn role(ct: i32) -> &'static str {
    match ct {
        50000 => "button",
        50001 => "calendar",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "edit",
        50005 => "link",
        50006 => "image",
        50007 => "listitem",
        50008 => "list",
        50009 => "menu",
        50010 => "menubar",
        50011 => "menuitem",
        50012 => "progressbar",
        50013 => "radio",
        50014 => "scrollbar",
        50015 => "slider",
        50016 => "spinner",
        50017 => "statusbar",
        50018 => "tablist",
        50019 => "tab",
        50020 => "text",
        50021 => "toolbar",
        50022 => "tooltip",
        50023 => "tree",
        50024 => "treeitem",
        50025 => "custom",
        50026 => "group",
        50027 => "thumb",
        50028 => "datagrid",
        50029 => "dataitem",
        50030 => "document",
        50031 => "splitbutton",
        50032 => "window",
        50033 => "pane",
        50034 => "header",
        50035 => "headeritem",
        50036 => "table",
        50037 => "titlebar",
        50038 => "separator",
        50039 => "semanticzone",
        50040 => "appbar",
        _ => "unknown",
    }
}

const TEXT: i32 = 50020;
const CUSTOM: i32 = 50025;
const GROUP: i32 = 50026;
const PANE: i32 = 50033;

/// Escape quotes, backslashes and control characters; cut at MAX_TEXT chars.
pub fn quote(s: &str) -> String {
    quote_max(s, MAX_TEXT)
}

pub fn quote_max(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max) + 2);
    out.push('"');
    for (count, c) in s.chars().enumerate() {
        if count == max {
            out.push_str("...");
            break;
        }
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn is_layout(n: &Node) -> bool {
    matches!(n.control_type, PANE | GROUP | CUSTOM)
        && n.name.trim().is_empty()
        && !(n.has_invoke || n.has_toggle || n.has_expand || n.has_selection_item || n.has_value || n.focused)
}

fn skip_line(n: &Node) -> bool {
    n.offscreen || is_layout(n) || (n.control_type == TEXT && n.name.trim().is_empty())
}

fn body(n: &Node, max: usize) -> String {
    let mut s = String::new();
    if n.control_type == TEXT {
        s.push_str("text ");
        s.push_str(&quote_max(&n.name, max));
        return s;
    }
    s.push_str(role(n.control_type));
    if !n.name.is_empty() {
        s.push(' ');
        s.push_str(&quote_max(&n.name, max));
    }
    if n.password {
        s.push_str(" [password]");
    } else if let Some(v) = n.value.as_deref().filter(|v| !v.is_empty()) {
        s.push_str(" = ");
        s.push_str(&quote_max(v, max));
    }
    if !n.enabled {
        s.push_str(" [disabled]");
    }
    match n.toggle {
        Some(1) => s.push_str(" [checked]"),
        Some(2) => s.push_str(" [mixed]"),
        _ => {}
    }
    if n.selected {
        s.push_str(" [selected]");
    }
    if n.expand == Some(1) {
        s.push_str(" [expanded]");
    }
    if n.focused {
        s.push_str(" [focused]");
    }
    s
}

/// The lines an outline shows, in document order.
pub fn lines(nodes: &[Node]) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::with_capacity(nodes.len());
    // (source depth, rendered line index if shown) for the current ancestor chain.
    let mut chain: Vec<(u16, Option<usize>)> = Vec::with_capacity(64);
    for (ni, n) in nodes.iter().enumerate() {
        while chain.last().is_some_and(|&(d, _)| d >= n.depth) {
            chain.pop();
        }
        let parent = chain.iter().rev().find_map(|&(_, l)| l);
        let depth = chain.iter().filter(|&&(_, l)| l.is_some()).count();
        if skip_line(n) {
            chain.push((n.depth, None));
            continue;
        }
        chain.push((n.depth, Some(out.len())));
        out.push(Line {
            key: (n.runtime_id.clone(), n.control_type),
            depth,
            parent,
            body: body(n, usize::MAX),
            shown: body(n, MAX_TEXT),
            rect: n.rect,
            label: label(n),
            node: ni,
        });
    }
    out
}

/// The line for one element on its own (a targeted re-read), even when an outline would hide it.
pub fn line_of(n: &Node) -> Line {
    Line {
        key: (n.runtime_id.clone(), n.control_type),
        depth: 0,
        parent: None,
        body: body(n, usize::MAX),
        shown: body(n, MAX_TEXT),
        rect: n.rect,
        label: label(n),
        node: 0,
    }
}

/// Outline text with the given ref for each line.
pub fn render_refs(lines: &[Line], refs: &[u64]) -> String {
    let mut text = String::with_capacity(lines.len() * 32);
    for (l, r) in lines.iter().zip(refs) {
        for _ in 0..l.depth {
            text.push_str("  ");
        }
        text.push('e');
        text.push_str(&r.to_string());
        text.push(' ');
        text.push_str(&l.shown);
        text.push('\n');
    }
    text
}

/// An action result's whole-window outline is kept to about this many bytes: a large result costs
/// the next model request more than the lines are worth (measured: about 40 ms per KB on Opus).
pub const RESULT_CAP: usize = 2500;

/// Roles the agent acts on: kept first when a result outline is cut.
const ACTIONABLE: &[&str] = &[
    "button",
    "edit",
    "link",
    "hyperlink",
    "menuitem",
    "checkbox",
    "radio",
    "combobox",
    "listitem",
    "tab",
    "tabitem",
    "treeitem",
    "splitbutton",
    "slider",
    "spinner",
    "dataitem",
    "document",
];

/// `render_refs`, cut to about `cap` bytes when longer: every line that can be acted on with its
/// parents (so the structure still reads), then the rest in order while room is left. The second
/// value is how many lines were left out (0 when nothing was cut).
pub fn render_refs_capped(lines: &[Line], refs: &[u64], cap: usize) -> (String, usize) {
    let all = render_refs(lines, refs);
    if all.len() <= cap {
        return (all, 0);
    }
    let len = |l: &Line, r: u64| 2 * l.depth + 3 + r.to_string().len() + l.shown.len();
    let mut keep = vec![false; lines.len()];
    let mut used = 0usize;
    let take = |i: usize, keep: &mut Vec<bool>, used: &mut usize| -> bool {
        if keep[i] {
            return true;
        }
        let n = len(&lines[i], refs[i]);
        if *used + n > cap {
            return false;
        }
        keep[i] = true;
        *used += n;
        true
    };
    // Actionable lines first, each with the parents that place it.
    'lines: for (i, l) in lines.iter().enumerate() {
        let role = l.shown.split_whitespace().next().unwrap_or("");
        if !ACTIONABLE.contains(&role) {
            continue;
        }
        let mut chain = vec![i];
        let mut p = l.parent;
        while let Some(j) = p {
            chain.push(j);
            p = lines[j].parent;
        }
        for &j in chain.iter().rev() {
            if !take(j, &mut keep, &mut used) {
                break 'lines;
            }
        }
    }
    for i in 0..lines.len() {
        if !take(i, &mut keep, &mut used) {
            break;
        }
    }
    let mut text = String::with_capacity(cap + 64);
    let mut left = 0;
    for (i, (l, r)) in lines.iter().zip(refs).enumerate() {
        if !keep[i] {
            left += 1;
            continue;
        }
        for _ in 0..l.depth {
            text.push_str("  ");
        }
        text.push('e');
        text.push_str(&r.to_string());
        text.push(' ');
        text.push_str(&l.shown);
        text.push('\n');
    }
    (text, left)
}

/// CLI outline: refs numbered from 1 in document order for this render only.
pub fn render(nodes: &[Node]) -> Outline {
    let ls = lines(nodes);
    let refs: Vec<u64> = (1..=ls.len() as u64).collect();
    Outline {
        text: render_refs(&ls, &refs),
        lines: ls.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(depth: u16, ct: i32, name: &str) -> Node {
        Node {
            depth,
            control_type: ct,
            name: name.into(),
            enabled: true,
            runtime_id: vec![depth as i32, ct],
            ..Default::default()
        }
    }

    #[test]
    fn collapses_layout_and_escapes() {
        let mut pw = node(2, 50004, "pw");
        pw.password = true;
        pw.has_value = true;
        pw.value = None;
        let nodes = vec![
            node(0, 50032, "Win"),
            node(1, PANE, ""),
            node(2, 50000, "Say \"hi\"\nnow"),
            pw,
            node(1, TEXT, "label"),
        ];
        let o = render(&nodes);
        assert_eq!(
            o.text,
            "e1 window \"Win\"\n  e2 button \"Say \\\"hi\\\"\\nnow\"\n  e3 edit \"pw\" [password]\n  e4 text \"label\"\n"
        );
    }

    #[test]
    fn a_long_result_outline_keeps_what_can_be_acted_on() {
        // A page: a window, a document with 200 text lines and a button at the end.
        let mut nodes = vec![node(0, 50032, "Win"), node(1, 50030, "Page")];
        for i in 0..200 {
            nodes.push(node(2, TEXT, &format!("paragraph {i} with some words in it")));
        }
        nodes.push(node(2, 50000, "Submit"));
        let ls = lines(&nodes);
        let refs: Vec<u64> = (1..=ls.len() as u64).collect();
        let (small, left) = render_refs_capped(&ls[..3], &refs[..3], RESULT_CAP);
        assert_eq!((small, left), (render_refs(&ls[..3], &refs[..3]), 0), "short outlines are whole");
        let (text, left) = render_refs_capped(&ls, &refs, RESULT_CAP);
        assert!(text.len() <= RESULT_CAP, "{}", text.len());
        assert!(left > 100);
        assert!(text.contains("button \"Submit\""), "the button at the end is kept");
        assert!(text.starts_with("e1 window \"Win\"\n  e2 document \"Page\""), "with its parents");
        assert_eq!(text.lines().count() + left, ls.len());
    }

    #[test]
    fn truncates() {
        let long = "x".repeat(200);
        assert_eq!(quote(&long).len(), 80 + 2 + 3);
        let mut n = node(0, 50004, "");
        n.has_value = true;
        n.value = Some(long.clone());
        let l = lines(&[n]);
        assert!(l[0].body.len() > l[0].shown.len());
    }

    #[test]
    fn labels_and_rects_are_kept_but_not_printed() {
        let mut b = node(0, 50000, &"y".repeat(60));
        b.rect = [10, 20, 110, 52];
        let l = lines(&[b.clone(), node(0, 50000, "")]);
        assert_eq!(l[0].rect, [10, 20, 110, 52]);
        assert_eq!(l[0].label.chars().count(), LABEL_CHARS);
        assert!(l[0].label.ends_with('\u{2026}'));
        assert_eq!(l[1].label, "button");
        assert!(!render(&[b]).text.contains("110"));
    }

    #[test]
    fn parents_skip_layout() {
        let nodes = vec![node(0, 50032, "Win"), node(1, PANE, ""), node(2, 50000, "a"), node(1, 50000, "b")];
        let l = lines(&nodes);
        assert_eq!(l.len(), 3);
        assert_eq!(l[1].parent, Some(0));
        assert_eq!(l[1].depth, 1);
        assert_eq!(l[2].parent, Some(0));
    }
}
