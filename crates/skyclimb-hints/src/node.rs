//! The element data the hint layer reads: one entry per UI Automation node of the engine's outline read,
//! in document order (a parent always comes before its children).

use crate::geom::Rect;

/// Element identity across reads, the engine's `outline::Key`: (RuntimeId, ControlType).
pub type NodeKey = (Vec<i32>, i32);

/// UI Automation control type ids (`UIA_*ControlTypeId`).
pub mod role {
    pub const BUTTON: i32 = 50000;
    pub const CALENDAR: i32 = 50001;
    pub const CHECKBOX: i32 = 50002;
    pub const COMBOBOX: i32 = 50003;
    pub const EDIT: i32 = 50004;
    pub const LINK: i32 = 50005;
    pub const IMAGE: i32 = 50006;
    pub const LISTITEM: i32 = 50007;
    pub const LIST: i32 = 50008;
    pub const MENU: i32 = 50009;
    pub const MENUBAR: i32 = 50010;
    pub const MENUITEM: i32 = 50011;
    pub const PROGRESSBAR: i32 = 50012;
    pub const RADIO: i32 = 50013;
    pub const SCROLLBAR: i32 = 50014;
    pub const SLIDER: i32 = 50015;
    pub const SPINNER: i32 = 50016;
    pub const STATUSBAR: i32 = 50017;
    pub const TABLIST: i32 = 50018;
    pub const TAB: i32 = 50019;
    pub const TEXT: i32 = 50020;
    pub const TOOLBAR: i32 = 50021;
    pub const TOOLTIP: i32 = 50022;
    pub const TREE: i32 = 50023;
    pub const TREEITEM: i32 = 50024;
    pub const CUSTOM: i32 = 50025;
    pub const GROUP: i32 = 50026;
    pub const THUMB: i32 = 50027;
    pub const DATAGRID: i32 = 50028;
    pub const DATAITEM: i32 = 50029;
    pub const DOCUMENT: i32 = 50030;
    pub const SPLITBUTTON: i32 = 50031;
    pub const WINDOW: i32 = 50032;
    pub const PANE: i32 = 50033;
    pub const HEADER: i32 = 50034;
    pub const HEADERITEM: i32 = 50035;
    pub const TABLE: i32 = 50036;
    pub const TITLEBAR: i32 = 50037;
    pub const SEPARATOR: i32 = 50038;
    pub const APPBAR: i32 = 50040;
}

/// Which control patterns the element supports (the engine's `has_*` flags).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Patterns {
    pub invoke: bool,
    pub toggle: bool,
    pub selection_item: bool,
    pub expand: bool,
    pub value: bool,
    /// ScrollPattern: the element scrolls its children, so it clips them.
    pub scroll: bool,
}

/// One element, mapped from the engine's `sys::uia::Node`.
#[derive(Debug, Clone, PartialEq)]
pub struct HintNode {
    pub key: NodeKey,
    /// Index of the parent in the same list. Must be smaller than this node's index.
    pub parent: Option<usize>,
    /// BoundingRectangle, physical pixels.
    pub rect: Rect,
    pub control_type: i32,
    pub name: String,
    pub patterns: Patterns,
    pub enabled: bool,
    pub offscreen: bool,
    /// IsPassword, true when it could not be read (fail closed, as the engine does).
    pub password: bool,
    pub focusable: bool,
    /// Every capability read succeeded.
    pub caps_ok: bool,
    /// The Name, ControlType or IsPassword read failed.
    pub props_failed: bool,
}

impl Default for HintNode {
    fn default() -> HintNode {
        HintNode {
            key: (Vec::new(), 0),
            parent: None,
            rect: Rect::default(),
            control_type: role::CUSTOM,
            name: String::new(),
            patterns: Patterns::default(),
            enabled: true,
            offscreen: false,
            password: false,
            focusable: false,
            caps_ok: true,
            props_failed: false,
        }
    }
}

/// Roles that act when clicked even without a pattern saying so (the engine's `keys::ACTION_ROLES`).
const ACTION_ROLES: &[i32] = &[role::BUTTON, role::MENUITEM, role::LINK, role::LISTITEM, role::TAB];

/// Roles worth a tag for "focus N" alone: places that take typing.
const FOCUS_ROLES: &[i32] = &[role::EDIT, role::DOCUMENT, role::COMBOBOX, role::SPINNER, role::SLIDER];

impl HintNode {
    /// A node with a RuntimeId, role and rect; everything else default (enabled, on screen).
    pub fn new(runtime_id: Vec<i32>, control_type: i32, rect: Rect) -> HintNode {
        HintNode {
            key: (runtime_id, control_type),
            control_type,
            rect,
            ..HintNode::default()
        }
    }

    pub fn named(mut self, name: &str) -> HintNode {
        self.name = name.to_string();
        self
    }

    pub fn child_of(mut self, parent: usize) -> HintNode {
        self.parent = Some(parent);
        self
    }

    pub fn with(mut self, p: Patterns) -> HintNode {
        self.patterns = p;
        self
    }

    pub fn invoke(mut self) -> HintNode {
        self.patterns.invoke = true;
        self
    }

    pub fn focusable(mut self) -> HintNode {
        self.focusable = true;
        self
    }

    /// The engine's `keys::actionable`: a pattern that acts, or a role that acts when clicked.
    pub fn actionable(&self) -> bool {
        let p = &self.patterns;
        p.invoke || p.toggle || p.selection_item || p.expand || p.value || ACTION_ROLES.contains(&self.control_type)
    }

    /// Worth a tag: it acts when clicked, or it is a focusable place to type.
    pub fn taggable(&self) -> bool {
        self.actionable() || (self.focusable && FOCUS_ROLES.contains(&self.control_type))
    }
}

/// Parent indices from the engine's pre-order depths (`Node::depth`): each node's parent is the nearest
/// earlier node with a smaller depth.
pub fn parents_from_depths(depths: &[u16]) -> Vec<Option<usize>> {
    let mut out = Vec::with_capacity(depths.len());
    let mut chain: Vec<(u16, usize)> = Vec::with_capacity(64);
    for (i, &d) in depths.iter().enumerate() {
        while chain.last().is_some_and(|&(cd, _)| cd >= d) {
            chain.pop();
        }
        out.push(chain.last().map(|&(_, p)| p));
        chain.push((d, i));
    }
    out
}

/// For each node, one past the index of its last descendant (descendants are contiguous in document
/// order). Nodes whose parent index is not smaller than their own are treated as roots.
pub fn subtree_ends(nodes: &[HintNode]) -> Vec<usize> {
    let mut end: Vec<usize> = (1..=nodes.len()).collect();
    for i in (0..nodes.len()).rev() {
        if let Some(p) = nodes[i].parent.filter(|&p| p < i) {
            end[p] = end[p].max(end[i]);
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depths_to_parents() {
        assert_eq!(
            parents_from_depths(&[0, 1, 2, 2, 1, 2, 0]),
            vec![None, Some(0), Some(1), Some(1), Some(0), Some(4), None]
        );
    }

    #[test]
    fn subtree_ranges() {
        let r = Rect::default();
        let nodes = vec![
            HintNode::new(vec![1], role::PANE, r),
            HintNode::new(vec![2], role::LIST, r).child_of(0),
            HintNode::new(vec![3], role::LISTITEM, r).child_of(1),
            HintNode::new(vec![4], role::BUTTON, r).child_of(0),
            HintNode::new(vec![5], role::BUTTON, r),
        ];
        assert_eq!(subtree_ends(&nodes), vec![4, 3, 3, 4, 5]);
    }

    #[test]
    fn actionable_matches_the_engine() {
        let r = Rect::default();
        assert!(HintNode::new(vec![1], role::LISTITEM, r).actionable());
        assert!(!HintNode::new(vec![1], role::TEXT, r).actionable());
        assert!(HintNode::new(vec![1], role::TEXT, r).invoke().actionable());
        assert!(HintNode::new(vec![1], role::DOCUMENT, r).focusable().taggable());
        assert!(!HintNode::new(vec![1], role::PANE, r).focusable().taggable());
    }
}
