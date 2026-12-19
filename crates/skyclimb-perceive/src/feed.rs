//! What the engine feeds the store from UI Automation: plain structs, so the store can be tested
//! without UIA. The engine already reads these fields for its outlines (`sys/uia.rs` `Node`) and
//! already mints the refs (`session.rs` `RefTable`); the store keeps those refs as element ids, so
//! `e12` in a scene is the same `e12` that `act` takes for that window.

use crate::geom::Rect;

/// One top-level window, as `windows` lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiaWindow {
    /// The engine's `wN` number.
    pub n: u32,
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    /// Executable file name, lower case (`notepad.exe`).
    pub app: String,
    /// Window frame in physical screen pixels.
    pub rect: Rect,
    /// One of skyclimb's own windows (`win32::is_own_ui_window`): masked and never described.
    pub own: bool,
    /// 0 is the top of the z order.
    pub z: u32,
    pub minimized: bool,
}

/// One element of a UIA read, with the ref the engine gave it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiaElement {
    /// The engine's ref (`eN` within its window).
    pub r: u64,
    pub parent: Option<u64>,
    /// The engine's role word (`button`, `edit`, `listitem`, ...).
    pub role: String,
    pub name: String,
    /// Value pattern text. The engine never reads it for password fields; the store drops it anyway.
    pub value: Option<String>,
    pub rect: Rect,
    /// IsPassword true, or unreadable (fail closed, as the engine does).
    pub password: bool,
    pub enabled: bool,
    pub focused: bool,
    /// Toggle state: 0 off, 1 on, 2 mixed.
    pub toggle: Option<u8>,
    pub selected: bool,
    /// Expand/collapse state when the element has one.
    pub expanded: Option<bool>,
    pub offscreen: bool,
}

/// Everything the engine tells the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedEvent {
    /// The full list of top-level windows, top of the z order first.
    Windows(Vec<UiaWindow>),
    /// The foreground window changed.
    Foreground(u32),
    /// A read of a window. `complete` as in `RefTable::assign`: refs missing from a complete read
    /// are gone.
    Elements {
        win: u32,
        elements: Vec<UiaElement>,
        complete: bool,
    },
    /// One element changed (a property-changed event re-read by the engine).
    Changed { win: u32, element: UiaElement },
    /// Elements that left (structure-changed event).
    Removed { win: u32, refs: Vec<u64> },
    /// Keyboard focus moved to an element.
    Focus { win: u32, r: u64 },
    /// A canvas inside a window (a browser `<canvas>`, a game, a remote desktop): pixels there are
    /// tracked as sprites and HUD text. None clears it.
    Canvas { win: u32, rect: Option<Rect> },
}
