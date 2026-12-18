//! Which nodes get a tag.
//!
//! A node is tagged when it acts when clicked or takes typing, is enabled, on screen and not a password
//! field, has a RuntimeId (the engine needs one to act on it) and enough of it shows: clipped by every
//! scrolling ancestor, the window and the monitors, and not hidden by popups (menus, nested windows,
//! tooltips) or by rects the engine says lie above the window. A control and an acting child that
//! covers nearly the same area get one tag, on the child, which is what a click there reaches.

use std::collections::HashSet;

use crate::filter::Filter;
use crate::geom::{Monitor, Rect, scale_at, uncovered};
use crate::node::{HintNode, role, subtree_ends};

/// Where the tags go: the window, the monitors (bounds and DPI) and anything above the window.
#[derive(Debug, Clone, Default)]
pub struct Frame {
    /// The front window's rect. Tags stay inside it (and on a monitor).
    pub window: Rect,
    pub monitors: Vec<Monitor>,
    /// Rects above the window that hide parts of it (other windows higher in z-order, the pop-up).
    pub occluders: Vec<Rect>,
}

impl Frame {
    pub fn new(window: Rect, monitors: Vec<Monitor>) -> Frame {
        Frame {
            window,
            monitors,
            occluders: Vec::new(),
        }
    }

    /// The window clipped to the monitors' union (the window itself when there are no monitors).
    pub fn view(&self) -> Rect {
        let screen = self.monitors.iter().fold(Rect::default(), |a, m| a.union(&m.rect));
        if screen.is_empty() {
            self.window
        } else {
            self.window.intersect(&screen)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectOptions {
    /// Smallest visible side, logical pixels.
    pub min_side: f32,
    /// Least share of the control's on-screen area that must show past popups and occluders.
    pub min_visible: f32,
    pub include_disabled: bool,
    /// Tag the parts of scroll bars (arrows, thumbs). Off: they are clutter and "scroll" covers them.
    pub scrollbars: bool,
    /// Two nested acting controls with at least this intersection over union get one tag.
    pub same_control_iou: f32,
}

impl Default for SelectOptions {
    fn default() -> SelectOptions {
        SelectOptions {
            min_side: 4.0,
            min_visible: 0.3,
            include_disabled: false,
            scrollbars: false,
            same_control_iou: 0.7,
        }
    }
}

/// A node that gets a tag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candidate {
    pub node: usize,
    /// The part of the control that shows (clipped and past occluders).
    pub visible: Rect,
    /// DPI scale of the monitor it is on.
    pub scale: f32,
}

/// Why a node got no tag (for diagnostics and tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Skip {
    NotActionable,
    Disabled,
    Offscreen,
    Password,
    NoIdentity,
    ScrollBar,
    Clipped,
    Covered,
    SameControl,
    Filtered,
}

fn is_popup(n: &HintNode) -> bool {
    matches!(n.control_type, role::MENU | role::TOOLTIP) || (n.control_type == role::WINDOW && n.parent.is_some())
}

/// Rects tags must keep off unless their control is inside: the engine's occluders and every popup
/// (menu, tooltip, nested window) on screen.
pub fn blockers(nodes: &[HintNode], frame: &Frame) -> Vec<Rect> {
    let view = frame.view();
    let mut out = frame.occluders.clone();
    out.extend(
        nodes
            .iter()
            .filter(|n| is_popup(n) && !n.offscreen)
            .map(|n| n.rect.intersect(&view))
            .filter(|r| !r.is_empty()),
    );
    out
}

/// The tagged nodes in document order, and why each other node was skipped.
pub fn candidates(nodes: &[HintNode], frame: &Frame, filter: &Filter, opts: &SelectOptions) -> (Vec<Candidate>, Vec<Option<Skip>>) {
    let n = nodes.len();
    let view = frame.view();
    let parent = |i: usize| nodes[i].parent.filter(|&p| p < i);
    // bound[i]: the clip area node i passes to its children.
    let mut bound: Vec<Rect> = Vec::with_capacity(n);
    let mut visible: Vec<Rect> = Vec::with_capacity(n);
    let mut in_bar: Vec<bool> = Vec::with_capacity(n);
    for (i, nd) in nodes.iter().enumerate() {
        let pb = parent(i).map_or(view, |p| bound[p]);
        let vis = nd.rect.intersect(&pb);
        let clips = nd.patterns.scroll && !nd.rect.is_empty();
        bound.push(if clips { vis } else { pb });
        visible.push(vis);
        in_bar.push(nd.control_type == role::SCROLLBAR || parent(i).is_some_and(|p| in_bar[p]));
    }
    let ends = subtree_ends(nodes);
    let popups: Vec<usize> = (0..n).filter(|&i| is_popup(&nodes[i]) && !visible[i].is_empty()).collect();

    let mut skip: Vec<Option<Skip>> = vec![None; n];
    let mut ok: Vec<bool> = vec![false; n];
    for (i, nd) in nodes.iter().enumerate() {
        let why = if !nd.taggable() {
            Some(Skip::NotActionable)
        } else if !nd.enabled && !opts.include_disabled {
            Some(Skip::Disabled)
        } else if nd.offscreen {
            Some(Skip::Offscreen)
        } else if nd.password || nd.props_failed {
            Some(Skip::Password)
        } else if nd.key.0.is_empty() {
            Some(Skip::NoIdentity)
        } else if in_bar[i] && !opts.scrollbars {
            Some(Skip::ScrollBar)
        } else {
            let (cx, cy) = nd.rect.center();
            let s = scale_at(&frame.monitors, cx, cy);
            let min = (opts.min_side * s).round().max(1.0) as i32;
            let v = visible[i];
            if v.width() < min || v.height() < min {
                Some(Skip::Clipped)
            } else {
                // Popups that are not this node's ancestors, plus the engine's occluders.
                let mut covers: Vec<Rect> = frame.occluders.clone();
                for &p in &popups {
                    let ancestor = p < i && i < ends[p];
                    let inside = p >= i && p < ends[i];
                    if !ancestor && !inside && visible[p].intersects(&v) {
                        covers.push(visible[p]);
                    }
                }
                if covers.iter().any(|c| c.intersects(&v)) {
                    let pieces = uncovered(v, &covers);
                    let shown: i64 = pieces.iter().map(Rect::area).sum();
                    let best = pieces.iter().copied().max_by_key(Rect::area);
                    match best {
                        Some(b) if (shown as f32) >= opts.min_visible * v.area() as f32 && b.width() >= min && b.height() >= min => {
                            visible[i] = b;
                            None
                        }
                        _ => Some(Skip::Covered),
                    }
                } else {
                    None
                }
            }
        };
        skip[i] = why;
        ok[i] = why.is_none();
    }

    // One tag per control: an acting child that fills nearly all of an acting ancestor replaces it.
    for i in 0..n {
        if !ok[i] {
            continue;
        }
        let mut cur = parent(i);
        let mut steps = 0;
        while let Some(a) = cur {
            if ok[a] {
                if visible[i].iou(&visible[a]) >= opts.same_control_iou {
                    ok[a] = false;
                    skip[a] = Some(Skip::SameControl);
                }
                break;
            }
            steps += 1;
            if steps > 1024 {
                break;
            }
            cur = parent(a);
        }
    }
    // Unrelated nodes with the very same visible rect (a framework exposing a control twice): keep the
    // first in document order.
    let mut seen: HashSet<Rect> = HashSet::new();
    for i in 0..n {
        if ok[i] && !seen.insert(visible[i]) {
            ok[i] = false;
            skip[i] = Some(Skip::SameControl);
        }
    }

    let mut out = Vec::new();
    for i in 0..n {
        if !ok[i] {
            continue;
        }
        if !filter.accepts(i, nodes) {
            skip[i] = Some(Skip::Filtered);
            continue;
        }
        let (cx, cy) = visible[i].center();
        out.push(Candidate {
            node: i,
            visible: visible[i],
            scale: scale_at(&frame.monitors, cx, cy),
        });
    }
    (out, skip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::Patterns;

    fn mons() -> Vec<Monitor> {
        vec![Monitor {
            rect: Rect::new(0, 0, 1920, 1080),
            dpi: 96,
        }]
    }

    fn frame() -> Frame {
        Frame::new(Rect::new(0, 0, 1000, 800), mons())
    }

    fn pick(nodes: &[HintNode]) -> Vec<usize> {
        candidates(nodes, &frame(), &Filter::all(), &SelectOptions::default())
            .0
            .iter()
            .map(|c| c.node)
            .collect()
    }

    #[test]
    fn basic_rules() {
        let r = |x| Rect::from_xywh(x, 10, 60, 24);
        let mut pw = HintNode::new(vec![4], role::EDIT, r(300)).focusable();
        pw.password = true;
        let mut off = HintNode::new(vec![5], role::BUTTON, r(400));
        off.offscreen = true;
        let mut dis = HintNode::new(vec![6], role::BUTTON, r(500));
        dis.enabled = false;
        let nodes = vec![
            HintNode::new(vec![1], role::WINDOW, Rect::new(0, 0, 1000, 800)),
            HintNode::new(vec![2], role::BUTTON, r(10)).child_of(0),
            HintNode::new(vec![3], role::TEXT, r(100)).child_of(0),
            pw.child_of(0),
            off.child_of(0),
            dis.child_of(0),
            HintNode::new(vec![], role::BUTTON, r(600)).child_of(0),
            HintNode::new(vec![8], role::EDIT, r(700)).focusable().child_of(0),
        ];
        assert_eq!(pick(&nodes), vec![1, 7]);
    }

    #[test]
    fn scrolling_ancestors_clip() {
        let mut list = HintNode::new(vec![2], role::LIST, Rect::new(0, 100, 400, 300));
        list.patterns = Patterns {
            scroll: true,
            ..Patterns::default()
        };
        let nodes = vec![
            HintNode::new(vec![1], role::WINDOW, Rect::new(0, 0, 1000, 800)),
            list.child_of(0),
            // Half inside the list viewport.
            HintNode::new(vec![3], role::LISTITEM, Rect::new(0, 290, 400, 310)).child_of(1),
            // Scrolled out below.
            HintNode::new(vec![4], role::LISTITEM, Rect::new(0, 320, 400, 340)).child_of(1),
        ];
        let (c, skip) = candidates(&nodes, &frame(), &Filter::all(), &SelectOptions::default());
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].visible, Rect::new(0, 290, 400, 300));
        assert_eq!(skip[3], Some(Skip::Clipped));
    }

    #[test]
    fn menus_hide_what_is_under_them() {
        let nodes = vec![
            HintNode::new(vec![1], role::WINDOW, Rect::new(0, 0, 1000, 800)),
            HintNode::new(vec![2], role::BUTTON, Rect::new(10, 100, 110, 130)).child_of(0),
            HintNode::new(vec![3], role::BUTTON, Rect::new(300, 100, 400, 130)).child_of(0),
            HintNode::new(vec![4], role::MENU, Rect::new(0, 50, 200, 300)).child_of(0),
            HintNode::new(vec![5], role::MENUITEM, Rect::new(0, 60, 200, 90)).child_of(3),
        ];
        assert_eq!(pick(&nodes), vec![2, 4]);
    }

    #[test]
    fn a_link_filling_its_list_item_gets_the_tag() {
        let nodes = vec![
            HintNode::new(vec![1], role::WINDOW, Rect::new(0, 0, 1000, 800)),
            HintNode::new(vec![2], role::LISTITEM, Rect::new(0, 0, 300, 30)).child_of(0),
            HintNode::new(vec![3], role::LINK, Rect::new(2, 2, 298, 28)).child_of(1),
            HintNode::new(vec![4], role::LISTITEM, Rect::new(0, 30, 300, 60)).child_of(0),
            HintNode::new(vec![5], role::CHECKBOX, Rect::new(4, 36, 20, 52))
                .invoke()
                .child_of(3),
            // The same button exposed twice.
            HintNode::new(vec![6], role::BUTTON, Rect::new(500, 0, 560, 30)).child_of(0),
            HintNode::new(vec![7], role::BUTTON, Rect::new(500, 0, 560, 30)).child_of(0),
        ];
        assert_eq!(pick(&nodes), vec![2, 3, 4, 5]);
    }

    #[test]
    fn occluders_from_the_engine() {
        let nodes = vec![
            HintNode::new(vec![1], role::WINDOW, Rect::new(0, 0, 1000, 800)),
            HintNode::new(vec![2], role::BUTTON, Rect::new(10, 10, 110, 40)).child_of(0),
            HintNode::new(vec![3], role::BUTTON, Rect::new(200, 10, 300, 40)).child_of(0),
        ];
        let mut f = frame();
        f.occluders.push(Rect::new(0, 0, 150, 200));
        f.occluders.push(Rect::new(180, 0, 260, 200));
        let (c, _) = candidates(&nodes, &f, &Filter::all(), &SelectOptions::default());
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].visible, Rect::new(260, 10, 300, 40));
    }
}
