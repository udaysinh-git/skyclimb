//! Lazy accessibility trees. Chromium and Electron apps (window class `Chrome_WidgetWin_*`) and Word
//! (`OpusApp`) expose an empty or partial tree for a while after launch, until a UIA client asks for
//! it. A read of such a window that looks too small is retried a few times after a poke, and still
//! thin after [`LIMIT`] it is marked partial. Other window classes are never retried.

use std::time::Duration;

use crate::sys::uia::Node;

/// Longest the readiness check waits in total.
pub const LIMIT: Duration = Duration::from_millis(1500);
/// Pauses between re-reads, in ms; they add up to `LIMIT`.
pub const BACKOFF_MS: &[u64] = &[100, 150, 250, 400, 600];
/// A Chromium window with fewer nodes than this has not built its tree yet.
pub const CHROMIUM_MIN_NODES: usize = 25;

const DOCUMENT: i32 = 50030;
const PANE: i32 = 50033;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Chromium,
    Word,
    /// Everything else: its tree is taken as it is.
    Other,
}

pub fn family(class: &str) -> Family {
    if class.starts_with("Chrome_WidgetWin_") {
        Family::Chromium
    } else if class == "OpusApp" {
        Family::Word
    } else {
        Family::Other
    }
}

/// True when node `i` has no children in the flattened, depth-first list.
fn leaf(nodes: &[Node], i: usize) -> bool {
    nodes.get(i + 1).is_none_or(|n| n.depth <= nodes[i].depth)
}

/// Why the tree of a window of this class looks unready, or None when it looks ready.
pub fn thin(class: &str, nodes: &[Node]) -> Option<&'static str> {
    let docs: Vec<usize> = (0..nodes.len()).filter(|&i| nodes[i].control_type == DOCUMENT).collect();
    let empty_doc = docs.iter().any(|&i| leaf(nodes, i));
    match family(class) {
        Family::Other => None,
        _ if nodes.is_empty() => Some("empty tree"),
        Family::Chromium if empty_doc => Some("document with no children"),
        Family::Chromium if nodes.len() < CHROMIUM_MIN_NODES => Some("few nodes"),
        Family::Chromium => None,
        Family::Word if empty_doc => Some("document with no children"),
        Family::Word if docs.is_empty() => {
            // Word's content pane exists before its document does.
            let empty_pane = (1..nodes.len()).any(|i| nodes[i].control_type == PANE && leaf(nodes, i));
            Some(if empty_pane { "pane with no children" } else { "no document" })
        }
        Family::Word => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(depth: u16, ct: i32) -> Node {
        Node {
            depth,
            control_type: ct,
            ..Default::default()
        }
    }

    fn chromium_full() -> Vec<Node> {
        let mut v = vec![n(0, 50032), n(1, PANE), n(2, DOCUMENT)];
        v.extend((0..30).map(|_| n(3, 50020)));
        v
    }

    #[test]
    fn families() {
        assert_eq!(family("Chrome_WidgetWin_1"), Family::Chromium);
        assert_eq!(family("Chrome_WidgetWin_0"), Family::Chromium);
        assert_eq!(family("OpusApp"), Family::Word);
        assert_eq!(family("Notepad"), Family::Other);
        assert_eq!(family("SkyclimbTestMain"), Family::Other);
    }

    #[test]
    fn other_classes_are_never_thin() {
        // A Notepad-style edit document with no children is normal.
        assert_eq!(thin("Notepad", &[n(0, 50032), n(1, DOCUMENT)]), None);
        assert_eq!(thin("SkyclimbTestMain", &[]), None);
    }

    #[test]
    fn chromium() {
        assert_eq!(thin("Chrome_WidgetWin_1", &chromium_full()), None);
        assert_eq!(thin("Chrome_WidgetWin_1", &[]), Some("empty tree"));
        // Before the renderer's tree is on: a frame, a pane, a document without children.
        let early = [n(0, 50032), n(1, PANE), n(2, DOCUMENT), n(1, 50000), n(1, 50000)];
        assert_eq!(thin("Chrome_WidgetWin_1", &early), Some("document with no children"));
        // Many nodes of browser UI, but the page document is still empty.
        let mut ui: Vec<Node> = (0..40).map(|_| n(1, 50000)).collect();
        ui.insert(0, n(0, 50032));
        ui.push(n(1, DOCUMENT));
        assert_eq!(thin("Chrome_WidgetWin_1", &ui), Some("document with no children"));
        // A small window with no document at all.
        let small: Vec<Node> = (0..10).map(|i| n(u16::from(i > 0), 50000)).collect();
        assert_eq!(thin("Chrome_WidgetWin_1", &small), Some("few nodes"));
        // An Electron window with plenty of nodes and no document is taken as ready.
        let app: Vec<Node> = (0..60).map(|i| n(u16::from(i > 0), 50000)).collect();
        assert_eq!(thin("Chrome_WidgetWin_1", &app), None);
    }

    #[test]
    fn word() {
        let ready = [n(0, 50032), n(1, PANE), n(2, DOCUMENT), n(3, 50020)];
        assert_eq!(thin("OpusApp", &ready), None);
        let empty_doc = [n(0, 50032), n(1, PANE), n(2, DOCUMENT)];
        assert_eq!(thin("OpusApp", &empty_doc), Some("document with no children"));
        let pane = [n(0, 50032), n(1, 50021), n(2, 50000), n(1, PANE)];
        assert_eq!(thin("OpusApp", &pane), Some("pane with no children"));
        let none = [n(0, 50032), n(1, 50021), n(2, 50000)];
        assert_eq!(thin("OpusApp", &none), Some("no document"));
    }

    #[test]
    fn backoff_adds_up_to_the_limit() {
        assert_eq!(BACKOFF_MS.iter().sum::<u64>(), LIMIT.as_millis() as u64);
    }
}
