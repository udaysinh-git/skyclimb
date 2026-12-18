//! skyclimb-hints: the pure logic behind "show numbers" and "show grid".
//!
//! No Win32 and no drawing. The engine feeds it the UI Automation nodes of the front window
//! ([`HintNode`], mapped from its outline read) and the monitors; it returns numbered [`Tag`]s with a
//! tag box each, resolves spoken numbers back to element keys, and keeps the tags right while the
//! window scrolls or changes. The overlay draws the boxes it is given (`skyclimb_overlay::Shape::Hints`).
//! See `INTEGRATION.md` for how the engine and pop-up wire it, and how every action still goes through
//! the engine's `act` path and its approval rules.
//!
//! ```
//! use skyclimb_hints::{Filter, Frame, HintNode, Hints, Monitor, Options, Rect, Resolution, role};
//! let win = Rect::new(0, 0, 800, 600);
//! let nodes = vec![
//!     HintNode::new(vec![42, 1], role::WINDOW, win),
//!     HintNode::new(vec![42, 2], role::BUTTON, Rect::from_xywh(20, 20, 80, 28)).named("Save").child_of(0),
//!     HintNode::new(vec![42, 3], role::BUTTON, Rect::from_xywh(110, 20, 80, 28)).named("Export").child_of(0),
//! ];
//! let frame = Frame::new(win, vec![Monitor { rect: Rect::new(0, 0, 1920, 1080), dpi: 96 }]);
//! let hints = Hints::show(&nodes, &frame, Filter::all(), Options::default(), 0);
//! assert_eq!(hints.tags().len(), 2);
//! match hints.resolve("two", 1_000) {
//!     Resolution::Hit { key, .. } => assert_eq!(key, (vec![42, 3], role::BUTTON)),
//!     other => panic!("{other:?}"),
//! }
//! ```

pub mod filter;
pub mod geom;
pub mod grid;
pub mod label;
pub mod node;
pub mod order;
pub mod place;
pub mod select;
pub mod session;

pub use filter::{Filter, Kind, Within};
pub use geom::{Monitor, Rect};
pub use grid::{Grid, GridError, GridPoint};
pub use label::Scheme;
pub use node::{HintNode, NodeKey, Patterns, parents_from_depths, role};
pub use place::{Spot, TagStyle};
pub use select::{Frame, SelectOptions};
pub use session::{Expiry, Hints, Options, Reason, Resolution, Tag, Update};

/// What the user asked to do with a tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HintAction {
    Click,
    DoubleClick,
    RightClick,
    Focus,
    Check,
    Uncheck,
    Toggle,
    Expand,
    Collapse,
    Select,
    /// "what is 7": describe it, do nothing.
    Describe,
}

/// How the engine carries out a [`HintAction`] on the tagged element's ref.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineOp {
    /// `Engine::act(window, Some("eN"), op, None, approval)`.
    Act(&'static str),
    /// A one-step batch `{"op": op, "ref": "eN"}` (ops the `act` tool does not take).
    Step(&'static str),
    /// `Engine::act(window, Some("eN"), "click", Some(value), approval)` with value `double` or
    /// `right`: a mouse click on the click's owner, under the mouse-fallback owner rules.
    Click(&'static str),
    /// Read only: explain the element.
    Describe,
    /// The engine has no such operation yet. Refuse out loud; never emulate it with raw input.
    Unsupported,
}

impl HintAction {
    /// The verb before the number: "click", "double click", "right click", "focus", "check", ...
    /// A bare number means click.
    pub fn parse(verb: &str) -> Option<HintAction> {
        let v = verb.trim().to_lowercase().replace('-', " ");
        let v = v.split_whitespace().collect::<Vec<_>>().join(" ");
        Some(match v.as_str() {
            "" | "click" | "press" | "open" | "choose" | "pick" | "tap" => HintAction::Click,
            "double click" | "double tap" => HintAction::DoubleClick,
            "right click" | "context click" | "context menu" => HintAction::RightClick,
            "focus" | "go to" | "move to" | "type in" => HintAction::Focus,
            "check" | "tick" => HintAction::Check,
            "uncheck" | "untick" | "clear" => HintAction::Uncheck,
            "toggle" | "switch" => HintAction::Toggle,
            "expand" => HintAction::Expand,
            "collapse" => HintAction::Collapse,
            "select" => HintAction::Select,
            "what is" | "what's" | "describe" | "explain" => HintAction::Describe,
            _ => return None,
        })
    }

    pub fn engine_op(self) -> EngineOp {
        match self {
            HintAction::Click => EngineOp::Act("click"),
            HintAction::Focus => EngineOp::Act("focus"),
            HintAction::Toggle => EngineOp::Act("toggle"),
            HintAction::Expand => EngineOp::Act("expand"),
            HintAction::Collapse => EngineOp::Act("collapse"),
            HintAction::Select => EngineOp::Act("select"),
            HintAction::Check => EngineOp::Step("check"),
            HintAction::Uncheck => EngineOp::Step("uncheck"),
            HintAction::Describe => EngineOp::Describe,
            HintAction::DoubleClick => EngineOp::Click("double"),
            HintAction::RightClick => EngineOp::Click("right"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbs() {
        assert_eq!(HintAction::parse("double-click"), Some(HintAction::DoubleClick));
        assert_eq!(HintAction::parse(""), Some(HintAction::Click));
        assert_eq!(HintAction::parse("what is"), Some(HintAction::Describe));
        assert_eq!(HintAction::parse("delete"), None);
        assert_eq!(HintAction::Check.engine_op(), EngineOp::Step("check"));
        assert_eq!(HintAction::DoubleClick.engine_op(), EngineOp::Click("double"));
    }
}
