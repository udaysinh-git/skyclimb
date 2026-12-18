//! Local voice grammar. Unknown input belongs to the caller unchanged.
//! Reuse a Stream across dictation clauses and one Session per desktop session.
#![forbid(unsafe_code)]
use serde::Serialize;
pub use skyclimb_winops::{Layout, State, Zone};
use std::ops::Range;
mod dictation;
mod grammar;
mod hands;
pub use dictation::{Edit, EditKey};
mod run;
pub use run::settlement::{Handoff, Plan, Settlement, plan};
mod stream;
pub use grammar::parse;

/// The built-in app names the grammar knows, normalized (for callers that keep their own copy).
pub fn known_apps() -> &'static [&'static str] {
    grammar::APPS
}

/// The grammar's text normalizer: lowercase words, spoken symbols and aliases rewritten. App
/// names registered with `Context::add_app` and `add_title` go through it too.
pub fn normalize(text: &str) -> String {
    grammar::normalize(text)
}
pub use run::{Options, Outcome, ResultKind, Session, execute, execute_with};
pub use stream::{Stability, Stream, parse_stream, parse_stream_ending};

/// Additional trusted, normalized names. Supply short distinctive fragments,
/// not entire untrusted window titles or arbitrary transcript words.
#[derive(Debug, Clone)]
pub struct Context {
    pub apps: Vec<String>,
    pub titles: Vec<String>,
    pub agent_busy: bool,
    pub require_sky: bool,
    pub hints_showing: bool,
    pub letter_hints: bool,
    pub grid_showing: bool,
    /// Exact trusted actionable labels from the current snapshot.
    pub labels: Vec<String>,
    /// A field that takes text has keyboard focus in the window in front. Outside dictation,
    /// "type X" dictates only then; otherwise it is ordinary speech for the model ("type two
    /// diabetes" said about a document is not a request to type).
    pub text_focused: bool,
    pub last_layout: Option<std::time::Instant>,
    pub undo_window: std::time::Duration,
}
impl Default for Context {
    fn default() -> Self {
        Self {
            apps: vec![],
            titles: vec![],
            agent_busy: false,
            require_sky: false,
            hints_showing: false,
            letter_hints: false,
            grid_showing: false,
            labels: vec![],
            text_focused: false,
            last_layout: None,
            undo_window: std::time::Duration::from_secs(15),
        }
    }
}
impl Context {
    pub fn add_app(&mut self, name: &str) {
        let name = grammar::normalize(name);
        if !name.is_empty() {
            self.apps.push(name)
        }
    }
    pub fn add_title(&mut self, name: &str) {
        let name = grammar::normalize(name);
        if !name.is_empty() {
            self.titles.push(name)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Parsed {
    Intent {
        intent: Intent,
        /// Grammar score, not a statistical probability.
        confidence: u8,
        /// Byte offsets into the original transcript, excluding the connector.
        span: Range<usize>,
        safety: Safety,
        needs_clause_end: bool,
        remainder: Option<String>,
        /// Original input for compound commands.
        transcript: Option<String>,
    },
    /// Informational only. Never dispatch the fired intent again.
    Handoff {
        transcript: String,
        fired: Intent,
        remainder: Option<String>,
    },
    Incomplete,
    Unknown,
}
macro_rules! choices {
 ($t:ident,$($v:ident),+) => {
 #[derive(Debug,Copy,Clone,PartialEq,Eq,Serialize)]
 pub enum $t {$($v),+}
 }
}
choices!(Safety, Reversible, Launch, Consequential, Control);
choices!(Direction, Up, Down, Left, Right);
choices!(Amount, Normal, Little, Lot, Page, ToEdge);
choices!(
    Chord,
    Back,
    Forward,
    ZoomIn,
    ZoomOut,
    NextTab,
    PreviousTab,
    NewTab,
    Copy,
    Paste,
    SelectAll,
    Save,
    Undo,
    Redo,
    Refresh,
    Enter,
    Escape
);
choices!(
    Control,
    Stop,
    Cancel,
    Wait,
    Pause,
    Resume,
    NeverMind,
    NotThatOne,
    Faster,
    Slower,
    Sleep,
    MicOff,
    Wake,
    Guide,
    Act,
    Repeat,
    RepeatQuestion,
    HideBar,
    ShowBar,
    BarTop,
    BarBottom,
    Activity,
    Queue,
    ClearQueue,
    OpenSettings,
    CloseSettings,
    NextMic,
    CurrentMic,
    ListMics,
    RepliesOff,
    RepliesBrief,
    RepliesFull,
    RepliesOn,
    SpeakFaster,
    SpeakSlower,
    Help,
    Quit,
    EyesFreeOn,
    EyesFreeOff,
    ReadBackOn,
    ReadBackOff,
    Strict,
    Normal,
    Bypass,
    HotkeysOff,
    HotkeysOn,
    StartupOn,
    StartupOff,
    Request,
    ShowNumbers,
    NumbersEverywhere,
    HideNumbers,
    ShowGrid,
    HideGrid,
    StopScrolling,
    Dictate,
    EndDictation,
    NothingToScratch
);
choices!(HintVerb, Click, DoubleClick, RightClick, Focus, Hover, Open, Check, Explain, Refine);
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum HintId {
    Number(u16),
    Letters(String),
    Grid(Vec<u8>),
    Point,
    Named(String),
    Referent,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Setting {
    Section(String),
    Microphone(String),
    TestMicrophone(u16),
    NumberRole(String),
    KeepScrolling(Direction),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Window {
    Current,
    Previous,
    Ordinal(usize),
    Named(String),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Windows {
    Recent(usize),
    Pair(Window, Window),
    All,
}
/// Ordinals and numbered monitors are one-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Monitor {
    Next,
    Previous,
    Number(usize),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Intent {
    Snap { window: Window, zone: Zone },
    State { window: Window, state: State },
    Tile { windows: Windows, layout: Layout },
    Move { window: Window, monitor: Monitor },
    Swap { first: Window, second: Window },
    UndoLayout,
    Focus { window: Window },
    Launch { app: String },
    Close { window: Window },
    Scroll { direction: Direction, amount: Amount },
    Key { chord: Chord },
    Control { action: Control },
    Configure { setting: Setting },
    Hint { verb: HintVerb, id: HintId },
    Edit { chunk_id: u64, op: Edit },
}
impl Intent {
    pub fn can_speculate(&self) -> bool {
        matches!(
            self,
            Self::Snap { .. }
                | Self::State { .. }
                | Self::Move { .. }
                | Self::Tile { .. }
                | Self::Swap { .. }
                | Self::Focus { .. }
                | Self::UndoLayout
        )
    }
    pub fn safety(&self) -> Safety {
        use Chord::*;
        match self {
            Self::Control { .. } | Self::Configure { .. } => Safety::Control,
            Self::Hint { .. } | Self::Edit { .. } => Safety::Consequential,
            Self::Launch { .. } => Safety::Launch,
            Self::Close { .. }
            | Self::Key {
                chord: Paste | Save | Undo | Redo | Back | Forward | Refresh | Enter,
            } => Safety::Consequential,
            _ => Safety::Reversible,
        }
    }
    pub fn class(&self) -> &'static str {
        match self {
            Self::Snap { .. } => "snap",
            Self::State { .. } => "state",
            Self::Tile { .. } => "tile",
            Self::Move { .. } => "move",
            Self::Swap { .. } => "swap",
            Self::UndoLayout => "undo_layout",
            Self::Focus { .. } => "focus",
            Self::Launch { .. } => "launch",
            Self::Close { .. } => "close",
            Self::Scroll { .. } => "scroll",
            Self::Key { .. } => "key",
            Self::Control { .. } | Self::Configure { .. } => "control",
            Self::Hint { .. } => "hint",
            Self::Edit { .. } => "edit",
        }
    }
}
