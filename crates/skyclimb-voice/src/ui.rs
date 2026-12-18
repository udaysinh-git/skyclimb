//! What the pop-up shows and where its controls are, without any platform calls.
//!
//! The core thread fills a [`UiState`]; the UI thread keeps a [`View`] (hover, open panel,
//! arming). [`layout`] turns both into a [`Frame`]: a list of drawing operations plus the hit
//! rectangles of every control, in physical pixels of one layered window. [`paint`] draws a frame
//! into a canvas. The window, the offscreen PNG renders and the tests all use the same two
//! functions, so what is tested is what is shown.

use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::paint::{Canvas, Rect, Rgba, TextMask};

/// The three listening states, always named on the pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Listen {
    /// The microphone is open and every clause is recognised.
    #[default]
    Listening,
    /// Paused by the user ("go to sleep"). Without a wake phrase spotter the microphone is closed
    /// too; a click, the hotkey or the menu wakes it.
    Asleep,
    /// No audio is captured at all ("turn off the microphone").
    MicOff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrKind {
    MicUnavailable,
    MicLost,
    ClaudeExited,
    /// The model session runs but its engine does not answer: nothing on screen can be done.
    EngineUnreachable,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UiError {
    pub kind: ErrKind,
    pub text: String,
}

/// One row of the microphone list. Row 0 is always "Default".
#[derive(Clone, Debug, PartialEq, Default)]
pub struct MicRow {
    pub label: String,
    pub present: bool,
    pub chosen: bool,
}

/// What the approval card's voice line says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceHint {
    /// The question is still being said.
    Wait,
    /// A spoken yes or no counts now.
    Now,
    /// No spoken answer counts for this question (cut off, voice off, cloud recogniser).
    Repeat,
    /// The microphone is off or asleep.
    MicOff,
}

/// The approval card, built from the engine's fields only.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub question: String,
    /// Word on the Yes button ("Yes, type it").
    pub verb: String,
    pub expires: Instant,
    pub total: Duration,
    pub hint: VoiceHint,
    /// Other questions waiting behind this one.
    pub more: usize,
    /// The two digits a spoken yes must carry ("4 7"); empty when a bare yes counts.
    pub code: String,
    /// The owner's voice is enrolled: the hint asks for a yes long enough to recognise.
    pub voice_first: bool,
}

/// What the pop-up shows. Written by the core thread, read by the UI thread (except `typing`
/// and `typed`, which belong to the UI thread).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiState {
    pub visible: bool,
    pub listen: Listen,
    /// The microphone stream is open and delivering audio (false while it reopens or is lost).
    pub capturing: bool,
    /// Input level, 0 to 5 bars.
    pub level: u8,
    /// Speech is being heard right now.
    pub hearing: bool,
    pub busy: bool,
    /// A model task was sent and no tool has run yet.
    pub thinking_since: Option<Instant>,
    /// What the agent is doing ("Calling act", a guide step).
    pub step: String,
    pub partial: String,
    pub status: String,
    /// A short line shown for a few seconds ("Microphone changed to ...").
    pub notice: String,
    /// The listening hotkey ("Ctrl+Alt+Space").
    pub hint: String,
    pub type_key: String,
    pub stop_key: String,
    /// Spoken replies are on.
    pub voice_on: bool,
    /// Short sounds for heard, done, needs you and stopped are on.
    pub cues_on: bool,
    /// A question waiting for yes or no.
    pub approval: Option<String>,
    /// The id and nonce of that question (R3-11): a click or typed answer is for this one only.
    pub approval_key: Option<(String, String)>,
    pub card: Option<Card>,
    /// Stopped, with the engine's stop generation (0 until the engine confirms it).
    pub stopped: Option<u64>,
    /// The two digits a spoken resume must carry ("4 7"); empty when a bare resume counts.
    pub resume_code: String,
    pub mode_pending: bool,
    /// Tasks waiting behind the running one.
    pub queued: usize,
    pub guide: bool,
    /// Approvals are strict (the menu then has no "Ask before more").
    pub strict: bool,
    /// Approvals are bypassed: the bar shows a small steady "bypass" mark.
    pub bypass: bool,
    pub error: Option<UiError>,
    pub mic_name: String,
    pub mics: Vec<MicRow>,
    /// Changes whenever `mics` is rebuilt, so a pick names the list it was made from.
    pub mics_gen: u64,
    /// Hidden by "hide the bar" (an approval, a stop or an error still shows it).
    pub hidden: bool,
    /// The "what can I say" panel is open.
    pub help: bool,
    /// "Quit skyclimb?" waits for a spoken yes.
    pub confirm_quit: bool,
    /// The text box has the keyboard.
    pub typing: bool,
    pub typed: String,
    /// The Claude model in use ("opus", "sonnet"); empty hides the model lines of the menu.
    pub claude_model: String,
}

impl UiState {
    /// Whether the window should be on screen at all.
    pub fn shown(&self) -> bool {
        self.typing || self.card.is_some() || self.stopped.is_some() || self.error.is_some() || (self.visible && !self.hidden)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Panel {
    #[default]
    None,
    Menu,
    Mics,
    Help,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HAlign {
    Left,
    #[default]
    Center,
    Right,
}

/// Menu commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuCmd {
    Sleep,
    Wake,
    MicOff,
    MicOn,
    Microphone,
    Type,
    Guide,
    Act,
    VoiceOn,
    VoiceOff,
    CuesOn,
    CuesOff,
    Stop,
    Resume,
    Hide,
    Settings,
    Help,
    Stricter,
    /// Switch the Claude model (next session).
    UseSonnet,
    UseOpus,
    Quit,
}

/// Something on the window that reacts to the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// The pill outside any control: drag to move, click to toggle the panel closed.
    Body,
    Mic,
    MicArrow,
    Stop,
    Resume,
    Type,
    Send,
    Mode,
    More,
    Dismiss,
    Menu(MenuCmd),
    MicRow(usize),
    Yes,
    No,
    /// Inside a panel, not on a control.
    Panel,
}

impl Hit {
    /// Controls that loosen what the agent may do, or reopen the microphone: they answer only to
    /// real input that goes down and up on them (13.1). `listen` decides the mic button.
    pub fn guarded(self, listen: Listen, guide: bool) -> bool {
        match self {
            Hit::Yes | Hit::No | Hit::Resume | Hit::MicRow(_) | Hit::Send => true,
            Hit::Mic => listen != Listen::Listening,
            Hit::Mode => guide,
            Hit::Menu(m) => matches!(m, MenuCmd::Wake | MenuCmd::MicOn | MenuCmd::Act | MenuCmd::Resume | MenuCmd::Quit),
            _ => false,
        }
    }
}

/// UI-thread state that shapes the frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub hover: Option<Hit>,
    /// The pointer dwelt on the bar: the extra controls (microphone list, mode, type) show.
    pub inside: bool,
    pub panel: Panel,
    pub align: HAlign,
    /// The pill sits at the top of its monitor: panels open below it.
    pub top: bool,
    /// The approval buttons have been on screen for the arming delay.
    pub armed: bool,
    pub resume_armed: bool,
    /// Not read by [`layout`]: `geom` and `expand` carry the motion now. Kept so views built by
    /// hand elsewhere still compile.
    pub grow: f32,
    pub dragging: bool,
    /// The control the mouse button went down on: painted pressed.
    pub pressed: Option<Hit>,
    /// The geometry to draw (held while the pointer is near, or easing). None: the one the
    /// state asks for, from [`geom`].
    pub geom: Option<Geom>,
    /// How far out the extra controls are, 0 to 1, already eased. None: all or nothing, by the
    /// geometry.
    pub expand: Option<f32>,
}

/// The pill's geometry in logical pixels: the width of the text region, the width kept for the
/// Stop, Resume, OK or Send buttons, and whether the extra controls are out. Everything a button
/// rectangle depends on is in here, so holding it holds every button still.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Geom {
    pub text_w: f32,
    pub slot_w: f32,
    pub extras: bool,
}

/// How long the pointer rests on the pill before the extra controls come out.
pub const DWELL: Duration = Duration::from_millis(120);
/// How long the pointer is away from the padded area before they go back.
pub const LEAVE: Duration = Duration::from_millis(600);
/// The padded area around the pill, logical pixels: while the pointer is in it nothing on the
/// bar moves or changes size.
pub const NEAR: f32 = 24.0;
/// Every size change eases over this long (cubic ease out).
pub const EASE: Duration = Duration::from_millis(140);

/// Hover intent: the extra controls open after a short rest on the pill, never on a pass over
/// it, and close only after the pointer has been away from the padded area for a while.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Intent {
    #[default]
    Out,
    /// On the pill since then, not yet open.
    Dwell(Instant),
    Open,
    /// Open, and outside the padded area since then.
    Leaving(Instant),
}

impl Intent {
    /// The next state. `on`: the pointer is on the pill; `near`: it is inside the padded area;
    /// `leave`: how long away closes it; `can_open`: hover expansion is on.
    pub fn step(self, now: Instant, on: bool, near: bool, leave: Duration, can_open: bool) -> Intent {
        let near = near || on;
        match self {
            Intent::Out if on && can_open => Intent::Dwell(now),
            Intent::Out => Intent::Out,
            Intent::Dwell(_) if !on || !can_open => Intent::Out,
            Intent::Dwell(t) if now.saturating_duration_since(t) >= DWELL => Intent::Open,
            Intent::Dwell(t) => Intent::Dwell(t),
            Intent::Open | Intent::Leaving(_) if near => Intent::Open,
            Intent::Open => Intent::Leaving(now),
            Intent::Leaving(t) if now.saturating_duration_since(t) >= leave => Intent::Out,
            Intent::Leaving(t) => Intent::Leaving(t),
        }
    }

    /// The extra controls are out.
    pub fn open(self) -> bool {
        matches!(self, Intent::Open | Intent::Leaving(_))
    }
}

/// Holds and eases the geometry. While `frozen` (the pointer near the pill, a button held) the
/// geometry the state asks for is ignored, except that the extra controls may come out; when it
/// thaws, the bar eases to what the state asks for.
#[derive(Clone, Debug, Default)]
pub struct Settle {
    target: Option<Geom>,
    /// What was drawn when the last change began: geometry, extras fraction, start.
    from: Option<(Geom, f32, Instant)>,
}

impl Settle {
    /// The geometry and eased extras fraction to draw now, and whether an animation runs.
    pub fn step(&mut self, want: Geom, frozen: bool, now: Instant) -> (Geom, f32, bool) {
        let next = match self.target {
            Some(c) if frozen => Geom {
                extras: c.extras || want.extras,
                ..c
            },
            _ => want,
        };
        if self.target.is_some_and(|c| c != next) {
            let (g, e, _) = self.drawn(now);
            self.from = Some((g, e, now));
        }
        self.target = Some(next);
        let d = self.drawn(now);
        if !d.2 {
            self.from = None;
        }
        d
    }

    /// Drop the held geometry: the next step jumps straight to what the state asks for.
    pub fn reset(&mut self) {
        *self = Settle::default();
    }

    fn drawn(&self, now: Instant) -> (Geom, f32, bool) {
        let t = self.target.unwrap_or_default();
        let te = if t.extras { 1.0 } else { 0.0 };
        match self.from {
            Some((g, e, s)) => {
                let p = (now.saturating_duration_since(s).as_secs_f32() / EASE.as_secs_f32()).clamp(0.0, 1.0);
                let q = 1.0 - (1.0 - p).powi(3);
                let lerp = |a: f32, b: f32| a + (b - a) * q;
                let g = Geom {
                    text_w: lerp(g.text_w, t.text_w),
                    slot_w: lerp(g.slot_w, t.slot_w),
                    extras: t.extras,
                };
                (g, lerp(e, te), p < 1.0)
            }
            None => (t, te, false),
        }
    }
}

/// Colours (section 4.3 of the UI spec).
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub dark: bool,
    pub surface: Rgba,
    pub surface2: Rgba,
    pub line: Rgba,
    pub text: Rgba,
    pub text2: Rgba,
    pub live: Rgba,
    pub asleep: Rgba,
    pub attn: Rgba,
    pub focus: Rgba,
    pub shadow: f32,
}

impl Theme {
    pub fn dark() -> Theme {
        Theme {
            dark: true,
            surface: Rgba::hex(0x1C1C1F),
            surface2: Rgba::hex(0x2A2A30),
            line: Rgba::hex(0x3A3A41),
            text: Rgba::hex(0xEDEDEF),
            text2: Rgba::hex(0xA1A1A9),
            live: Rgba::hex(0xF2594B),
            asleep: Rgba::hex(0x8E8E96),
            attn: Rgba::hex(0xE3A43A),
            focus: Rgba::hex(0x7AA7FF),
            shadow: 0.34,
        }
    }
    pub fn light() -> Theme {
        Theme {
            dark: false,
            surface: Rgba::hex(0xFBFBFC),
            surface2: Rgba::hex(0xEDEDF1),
            line: Rgba::hex(0xD9D9DE),
            text: Rgba::hex(0x1B1B1F),
            text2: Rgba::hex(0x5F5F67),
            live: Rgba::hex(0xD93A2B),
            asleep: Rgba::hex(0x77777F),
            attn: Rgba::hex(0xB87A12),
            focus: Rgba::hex(0x2F6FEB),
            shadow: 0.16,
        }
    }
}

/// Text measuring and rendering, from the platform (GDI) or a fake in tests.
pub trait Text {
    /// Advance width of one line, in pixels.
    fn measure(&mut self, s: &str, px: f32, bold: bool) -> f32;
    /// Coverage mask of one line.
    fn mask(&mut self, s: &str, px: f32, bold: bool) -> Option<Rc<TextMask>>;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Icon {
    Mic,
    MicSlash,
    MicAsleep,
    Chevron,
    ChevronUp,
    Stop,
    Play,
    Keyboard,
    Dots,
    Send,
    Alert,
    Radio(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Shadow(Rect, f32, f32, f32, f32),
    Fill(Rect, f32, Rgba),
    Stroke(Rect, f32, f32, Rgba, Option<f32>),
    Text {
        x: f32,
        cy: f32,
        s: String,
        px: f32,
        bold: bool,
        col: Rgba,
        clip: (f32, f32),
    },
    Icon(Icon, Rect, Rgba, f32),
    Bars {
        r: Rect,
        level: u8,
        col: Rgba,
        dim: Rgba,
    },
}

/// One rendered window: its size, the pill inside it, the controls and the drawing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub w: f32,
    pub h: f32,
    /// The pill as drawn (core plus the extra controls as far as they are out).
    pub pill: Rect,
    /// The fixed part of the pill (mic, text, slot, menu button); the anchor is on it.
    pub core: Rect,
    #[cfg_attr(not(test), allow(dead_code))]
    pub card: Option<Rect>,
    pub hits: Vec<(Rect, Hit)>,
    pub ops: Vec<Op>,
    /// The pill's anchor point inside the window: its top or bottom edge, left, centre or right.
    pub anchor: (f32, f32),
    /// The approval card is drawn (its question is on screen if the frame is shown).
    pub card_drawn: bool,
    pub resume_drawn: bool,
}

impl Frame {
    /// The control at a window point (the topmost one).
    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    /// The pill and any open panel or card: where the pointer counts as on the bar.
    pub fn zone(&self) -> Rect {
        self.hits
            .iter()
            .filter(|(_, h)| *h == Hit::Panel)
            .fold(self.pill, |z, (r, _)| z.union(r))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn rect_of(&self, h: Hit) -> Option<Rect> {
        self.hits.iter().find(|(_, x)| *x == h).map(|(r, _)| *r)
    }
}

/// Longest end of `s` that fits in `max` pixels, an ellipsis in front when cut (live transcript:
/// the newest words stay).
pub fn fit_tail(t: &mut dyn Text, s: &str, px: f32, bold: bool, max: f32) -> String {
    if t.measure(s, px, bold) <= max {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        let c: String = std::iter::once('\u{2026}').chain(chars[mid..].iter().copied()).collect();
        if t.measure(&c, px, bold) <= max { hi = mid } else { lo = mid + 1 }
    }
    std::iter::once('\u{2026}').chain(chars[lo..].iter().copied()).collect()
}

/// Longest start of `s` that fits, an ellipsis after when cut.
pub fn fit_end(t: &mut dyn Text, s: &str, px: f32, bold: bool, max: f32) -> String {
    if t.measure(s, px, bold) <= max {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let c: String = chars[..mid].iter().copied().chain(std::iter::once('\u{2026}')).collect();
        if t.measure(&c, px, bold) <= max { lo = mid } else { hi = mid - 1 }
    }
    chars[..lo]
        .iter()
        .copied()
        .collect::<String>()
        .trim_end()
        .chars()
        .chain(std::iter::once('\u{2026}'))
        .collect()
}

/// Word wrap into at most `lines` lines; the last one ends with an ellipsis when text is left.
pub fn wrap(t: &mut dyn Text, s: &str, px: f32, max: f32, lines: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let cand = if cur.is_empty() { w.to_string() } else { format!("{cur} {w}") };
        if t.measure(&cand, px, false) <= max {
            cur = cand;
            i += 1;
            continue;
        }
        if cur.is_empty() {
            // One word wider than the line: cut it.
            out.push(fit_end(t, w, px, false, max));
            i += 1;
        } else {
            out.push(std::mem::take(&mut cur));
        }
        if out.len() == lines {
            break;
        }
    }
    if !cur.is_empty() && out.len() < lines {
        out.push(cur);
        cur = String::new();
    }
    let left = i < words.len() || !cur.is_empty();
    if left && let Some(last) = out.last_mut() {
        let mut l = last.clone();
        l.push_str(" \u{2026}");
        *last = fit_end(t, &l, px, false, max);
        if !last.ends_with('\u{2026}') {
            last.push('\u{2026}');
        }
    }
    out
}

/// What the pill's text says and which buttons it carries.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    /// The newest words matter (live transcript): cut from the left.
    pub tail: bool,
    pub muted: bool,
    pub alert: bool,
    pub buttons: Vec<Hit>,
    pub dashed: bool,
}

fn secs(d: Duration) -> u64 {
    d.as_secs()
}

/// The pill's state line, by the priority in section 8.4 of the UI spec.
pub fn line(st: &UiState, now: Instant) -> Line {
    let mut l = Line {
        text: String::new(),
        tail: false,
        muted: false,
        alert: false,
        buttons: Vec::new(),
        dashed: false,
    };
    let running = st.busy || st.card.is_some();
    if let Some(e) = &st.error {
        l.text = e.text.clone();
        l.alert = true;
        l.buttons.push(Hit::Dismiss);
        if running {
            l.buttons.push(Hit::Stop);
        }
        return l;
    }
    if st.card.is_some() {
        l.text = "Waiting for you".into();
        l.buttons.push(Hit::Stop);
        return l;
    }
    if let Some(g) = st.stopped {
        l.dashed = true;
        if g == 0 {
            l.text = "Stopping".into();
            l.muted = true;
        } else {
            l.text = if st.resume_code.is_empty() {
                "Stopped. Say \u{201c}resume\u{201d} or click Resume".into()
            } else {
                format!("Stopped. Say \u{201c}resume, {}\u{201d} or click Resume", st.resume_code)
            };
            l.buttons.push(Hit::Resume);
        }
        return l;
    }
    if st.busy {
        l.buttons.push(Hit::Stop);
    }
    if !st.partial.is_empty() {
        l.text = st.partial.clone();
        l.tail = true;
        return l;
    }
    if st.confirm_quit {
        l.text = "Quit skyclimb? Say yes to quit".into();
        return l;
    }
    if st.mode_pending {
        l.text = "Switching modes".into();
        l.muted = true;
        return l;
    }
    if st.busy {
        if !st.step.is_empty() {
            l.text = st.step.clone();
        } else if let Some(s) = st.thinking_since {
            let n = secs(now.saturating_duration_since(s));
            l.text = if n >= 3 { format!("Thinking {n} s") } else { "Thinking".into() };
        } else {
            l.text = "Working".into();
        }
        return l;
    }
    if !st.notice.is_empty() {
        l.text = st.notice.clone();
        return l;
    }
    match st.listen {
        Listen::Listening if !st.capturing => {
            l.text = "Opening the microphone".into();
            l.muted = true;
        }
        Listen::Listening => l.text = "Listening".into(),
        Listen::Asleep => {
            l.text = "Asleep. Click the mic to listen".into();
            l.muted = true;
        }
        Listen::MicOff => {
            l.text = "Mic off. Click the mic to turn it on".into();
            l.muted = true;
        }
    }
    l
}

/// A short line about the control under the pointer: with its hotkey, and without it for when
/// that does not fit the text region.
fn hover_hint(h: Hit, st: &UiState) -> Option<(String, String)> {
    let with = |s: &str, k: &str| {
        let long = if k.is_empty() { s.to_string() } else { format!("{s}  {k}") };
        (long, s.to_string())
    };
    Some(match h {
        Hit::Mic => match st.listen {
            Listen::Listening => with("Go to sleep", &st.hint),
            Listen::Asleep => with("Start listening", &st.hint),
            Listen::MicOff => with("Turn the mic on", &st.hint),
        },
        Hit::MicArrow => with("Choose a microphone", ""),
        Hit::Type => with("Type a request", &st.type_key),
        Hit::Mode if st.guide => with("Guide mode. Click for act", ""),
        Hit::Mode => with("Act mode. Click for guide", ""),
        Hit::More => with("More", ""),
        Hit::Stop => with("Stop", &st.stop_key),
        Hit::Resume => with("Let it act again", ""),
        _ => return None,
    })
}

const SHADOW_BLUR: f32 = 16.0;
const SHADOW_DY: f32 = 4.0;
/// Pill height, logical pixels: the same collapsed and expanded, so nothing moves up or down.
const PILL_H: f32 = 40.0;
/// The hit target of every control on the pill, logical pixels: icon controls are this square,
/// text buttons this tall.
pub const TARGET: f32 = 32.0;
/// Between the pill edge and its controls.
const EDGE: f32 = 4.0;
const GAP: f32 = 8.0;
/// Between neighbouring controls.
const SEP: f32 = 4.0;
/// The text region: its least width at rest, its width while anything runs or is said, and
/// while typing. Text that does not fit is cut with an ellipsis inside it.
const TEXT_REST: f32 = 160.0;
const TEXT_BUSY: f32 = 320.0;
const TEXT_TYPING: f32 = 360.0;
/// The level meter at the start of the text region.
const BARS: f32 = 18.0;

struct B<'a> {
    k: f32,
    th: &'a Theme,
    ops: Vec<Op>,
    hits: Vec<(Rect, Hit)>,
}

impl B<'_> {
    fn s(&self, v: f32) -> f32 {
        (v * self.k).round()
    }
    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, x: f32, cy: f32, s: &str, px: f32, bold: bool, col: Rgba, clip: (f32, f32)) {
        if s.is_empty() {
            return;
        }
        self.ops.push(Op::Text {
            x,
            cy,
            s: s.to_string(),
            px: px * self.k,
            bold,
            col,
            clip,
        });
    }
    /// A text button: `r` is the hit target, the face is drawn 2 logical pixels in from its top
    /// and bottom.
    #[allow(clippy::too_many_arguments)]
    fn button(&mut self, r: Rect, label: &str, icon: Option<Icon>, primary: bool, hit: Hit, view: &View, text: &mut dyn Text, alpha: f32) {
        let th = *self.th;
        let hover = view.hover == Some(hit);
        let pressed = view.pressed == Some(hit);
        let fill = if primary {
            th.text.alpha(if pressed {
                0.7
            } else if hover {
                0.86
            } else {
                1.0
            })
        } else if pressed {
            th.text2.alpha(0.5)
        } else if hover {
            th.line
        } else {
            th.surface2
        };
        let ink = if primary { th.surface } else { th.text };
        let inset = self.s(2.0);
        let face = Rect::new(r.x, r.y + inset, r.w, r.h - 2.0 * inset);
        self.ops.push(Op::Fill(face, self.s(6.0), fill.alpha(alpha)));
        let px = 13.0 * self.k;
        let tw = text.measure(label, px, true);
        let iw = if icon.is_some() { self.s(16.0) } else { 0.0 };
        let gap = if icon.is_some() && !label.is_empty() { self.s(6.0) } else { 0.0 };
        let mut x = face.cx() - (iw + gap + tw) / 2.0;
        if let Some(i) = icon {
            let ir = Rect::new(x, face.cy() - iw / 2.0, iw, iw);
            self.ops.push(Op::Icon(i, ir, ink.alpha(alpha), self.k));
            x += iw + gap;
        }
        self.text(x, face.cy(), label, 13.0, true, ink.alpha(alpha), (r.x, r.right()));
        self.hits.push((r, hit));
    }
    /// A round icon control filling its target. `lit`: its panel is open. `size`: the icon,
    /// logical pixels.
    #[allow(clippy::too_many_arguments)]
    fn icon_button(&mut self, r: Rect, icon: Icon, size: f32, hit: Hit, view: &View, lit: bool, ink: Rgba, alpha: f32, live: bool) {
        let th = *self.th;
        let fill = if view.pressed == Some(hit) {
            Some(th.text2.alpha(0.45))
        } else if view.hover == Some(hit) || lit {
            Some(th.surface2)
        } else {
            None
        };
        if let Some(c) = fill {
            self.ops.push(Op::Fill(r, r.h.min(r.w) / 2.0, c.alpha(alpha)));
        }
        let s = self.s(size);
        self.ops.push(Op::Icon(
            icon,
            Rect::new(r.cx() - s / 2.0, r.cy() - s / 2.0, s, s),
            ink.alpha(alpha),
            self.k,
        ));
        if live {
            self.hits.push((r, hit));
        }
    }
}

fn button_label(h: Hit) -> (&'static str, Option<Icon>, bool) {
    match h {
        Hit::Stop => ("Stop", Some(Icon::Stop), false),
        Hit::Resume => ("Resume", Some(Icon::Play), true),
        Hit::Dismiss => ("OK", None, false),
        _ => ("", None, false),
    }
}

fn mic_icon(l: Listen) -> Icon {
    match l {
        Listen::Listening => Icon::Mic,
        Listen::Asleep => Icon::MicAsleep,
        Listen::MicOff => Icon::MicSlash,
    }
}

/// Something runs, waits or is being said: the extra controls stay in.
fn busy_like(st: &UiState) -> bool {
    st.busy || st.card.is_some() || st.stopped.is_some() || st.error.is_some() || !st.partial.is_empty()
}

fn mode_label(st: &UiState) -> &'static str {
    if st.guide { "Guide" } else { "Act" }
}

/// The level meter shows: the microphone is open and listening.
fn bars_on(st: &UiState) -> bool {
    st.listen == Listen::Listening && !st.typing && st.capturing
}

/// The buttons in the slot left of the menu button, left to right.
fn slot_hits(st: &UiState, now: Instant) -> Vec<Hit> {
    if st.typing { vec![Hit::Send] } else { line(st, now).buttons }
}

/// Small steady marks at the right of the text: bypass (always while it is on), then the queue.
fn marks(st: &UiState) -> String {
    let mut m: Vec<String> = Vec::new();
    if st.bypass {
        m.push("bypass".into());
    }
    if st.queued > 0 && !st.typing {
        m.push(format!("{} queued", st.queued));
    }
    m.join(" \u{b7} ")
}

/// A control's width, logical pixels (at least the target size).
fn ctl_w(h: Hit, st: &UiState, k: f32, t: &mut dyn Text) -> f32 {
    match h {
        Hit::Stop | Hit::Resume | Hit::Dismiss => {
            let (l, i, _) = button_label(h);
            let w = t.measure(l, 13.0 * k, true) / k + if i.is_some() { 22.0 } else { 0.0 } + 24.0;
            w.max(if h == Hit::Dismiss { 48.0 } else { 72.0 }).ceil()
        }
        Hit::Mode => (t.measure(mode_label(st), 12.0 * k, true) / k + 20.0).max(TARGET).ceil(),
        _ => TARGET,
    }
}

/// The geometry this state asks for. `open`: the extra controls are wanted (the pointer dwelt on
/// the bar, or a panel is open); they come out only while nothing runs.
pub fn geom(st: &UiState, open: bool, k: f32, text: &mut dyn Text, now: Instant) -> Geom {
    let hits = slot_hits(st, now);
    let slot_w = if hits.is_empty() {
        0.0
    } else {
        hits.iter().map(|h| ctl_w(*h, st, k, text)).sum::<f32>() + 6.0 * (hits.len() - 1) as f32
    };
    let quiet = !busy_like(st) && !st.typing && st.notice.is_empty() && !st.confirm_quit && !st.mode_pending;
    let text_w = if st.typing {
        TEXT_TYPING
    } else if quiet {
        let mut n = text.measure(&line(st, now).text, 13.0 * k, false) / k;
        if bars_on(st) {
            n += BARS + GAP;
        }
        let m = marks(st);
        if !m.is_empty() {
            n += text.measure(&m, 12.0 * k, false) / k + GAP;
        }
        n.ceil().clamp(TEXT_REST, TEXT_BUSY)
    } else {
        TEXT_BUSY
    };
    Geom {
        text_w,
        slot_w,
        extras: open && !st.typing && !busy_like(st),
    }
}

/// Lays out the window for this state at scale `k` (1.0 = 96 dpi).
///
/// The pill is a fixed core, left to right: the mic button, the text region, the slot for Stop,
/// Resume, OK or Send, and the menu button. Its size comes from the [`Geom`] only, so with the
/// geometry held no button rectangle moves, whatever the text or state does. The extra controls
/// (microphone list, mode, type) sit outside the core and grow away from it: to the right, or to
/// the left for a bar placed at the right. The anchor is on the core, so the core stays where it
/// is on screen when they come out.
pub fn layout(st: &UiState, view: &View, k: f32, th: &Theme, text: &mut dyn Text, now: Instant) -> Frame {
    let mut b = B {
        k,
        th,
        ops: Vec::new(),
        hits: Vec::new(),
    };
    let pad = b.s(SHADOW_BLUR + 6.0);
    let ln = line(st, now);
    let g = view
        .geom
        .unwrap_or_else(|| geom(st, view.inside || view.panel != Panel::None, k, text, now));
    let expand = view.expand.unwrap_or(if g.extras { 1.0 } else { 0.0 }).clamp(0.0, 1.0);
    let ph = b.s(PILL_H);
    let tg = b.s(TARGET);
    let edge = b.s(EDGE);
    let gap = b.s(GAP);
    let sep = b.s(SEP);
    let body_px = 13.0 * k;

    // The slot: its buttons right aligned against the menu button. A button that needs more room
    // than the held slot takes it from the text region, never from the pill's size.
    let slot = slot_hits(st, now);
    let slot_ws: Vec<f32> = slot.iter().map(|h| b.s(ctl_w(*h, st, k, text))).collect();
    let need = slot_ws.iter().sum::<f32>() + b.s(6.0) * slot_ws.len().saturating_sub(1) as f32;
    let text_w = b.s(g.text_w);
    let slot_w = b.s(g.slot_w);
    let slot_eff = slot_w.max(need);
    let text_eff = (text_w - (slot_eff - slot_w)).max(b.s(20.0));
    let core_w = edge + tg + gap + text_eff + gap + slot_eff + edge + tg + edge;

    // The extra controls.
    let mode_w = b.s(ctl_w(Hit::Mode, st, k, text));
    let ext_w = tg + sep + mode_w + sep + tg + edge;
    let grow_right = view.align != HAlign::Right;

    // Placed first with the core's top left at (0, 0), then moved into the window.
    let core0 = Rect::new(0.0, 0.0, core_w, ph);
    let ext0 = if grow_right {
        Rect::new(core_w, 0.0, ext_w, ph)
    } else {
        Rect::new(-ext_w, 0.0, ext_w, ph)
    };
    let out = expand > 0.0;
    let full0 = if out { core0.union(&ext0) } else { core0 };

    // Panels: centred on the core, or flush with its anchored side.
    let card_w = b.s(420.0);
    let panel_w = match (st.card.is_some(), view.panel, st.help) {
        (true, _, _) => Some(card_w),
        (_, Panel::Menu, _) => Some(b.s(256.0)),
        (_, Panel::Mics, _) => Some(b.s(360.0)),
        (_, Panel::Help, _) | (_, Panel::None, true) => Some(b.s(400.0)),
        _ => None,
    };
    let panel_x0 = panel_w.map(|pw_| {
        match view.align {
            HAlign::Left => core0.x,
            HAlign::Center => core0.cx() - pw_ / 2.0,
            HAlign::Right => core0.right() - pw_,
        }
        .round()
    });
    let (mut min_x, mut max_x) = (full0.x, full0.right());
    if let (Some(x), Some(pw_)) = (panel_x0, panel_w) {
        min_x = min_x.min(x);
        max_x = max_x.max(x + pw_);
    }
    let dx = pad - min_x;
    let w = max_x - min_x + 2.0 * pad;

    // Panel contents are laid out first at y = 0, then moved into place.
    let mut panel_ops: Vec<Op> = Vec::new();
    let mut panel_hits: Vec<(Rect, Hit)> = Vec::new();
    let mut panel_h = 0.0;
    let mut card_drawn = false;
    if let (Some(pw_), Some(x0)) = (panel_w, panel_x0) {
        let mut pb = B {
            k,
            th,
            ops: Vec::new(),
            hits: Vec::new(),
        };
        let px0 = x0 + dx;
        panel_h = if let Some(c) = &st.card {
            card_drawn = true;
            card(&mut pb, c, st, view, px0, pw_, text, now)
        } else if view.panel == Panel::Menu {
            menu(&mut pb, st, view, px0, pw_, text)
        } else if view.panel == Panel::Mics {
            mics(&mut pb, st, view, px0, pw_, text)
        } else {
            help(&mut pb, px0, pw_, text)
        };
        panel_ops = pb.ops;
        panel_hits = pb.hits;
    }
    let pgap = b.s(10.0);
    let h = 2.0 * pad + ph + if panel_h > 0.0 { panel_h + pgap } else { 0.0 };
    let (pill_y, panel_y) = if view.top {
        (pad, pad + ph + pgap)
    } else {
        (pad + if panel_h > 0.0 { panel_h + pgap } else { 0.0 }, pad)
    };
    let core = core0.moved(dx, pill_y);
    let ext = ext0.moved(dx, pill_y);
    let ext_drawn = (ext_w * expand).round();
    let pill = if !out {
        core
    } else if grow_right {
        Rect::new(core.x, core.y, core_w + ext_drawn, ph)
    } else {
        Rect::new(core.x - ext_drawn, core.y, core_w + ext_drawn, ph)
    };
    let anchor = (
        match view.align {
            HAlign::Left => core.x,
            HAlign::Center => core.cx(),
            HAlign::Right => core.right(),
        },
        if view.top { core.y } else { core.bottom() },
    );

    // Panel shadow, surface and contents.
    let mut panel_rect = None;
    if let (true, Some(pw_), Some(x0)) = (panel_h > 0.0, panel_w, panel_x0) {
        let pr = Rect::new(x0 + dx, panel_y, pw_, panel_h);
        panel_rect = Some(pr);
        let rad = b.s(10.0);
        b.ops.push(Op::Shadow(pr, rad, b.s(SHADOW_BLUR), b.s(SHADOW_DY), th.shadow));
        b.ops.push(Op::Fill(pr, rad, th.surface));
        let edge_col = if st.card.is_some() { th.attn.alpha(0.75) } else { th.line };
        b.ops.push(Op::Stroke(pr, rad, k.max(1.0), edge_col, None));
        b.hits.push((pr, Hit::Panel));
        for op in panel_ops {
            b.ops.push(shift(op, panel_y));
        }
        for (r, hh) in panel_hits {
            b.hits.push((r.moved(0.0, panel_y), hh));
        }
    }

    // The pill.
    b.ops
        .push(Op::Shadow(pill, pill.h / 2.0, b.s(SHADOW_BLUR), b.s(SHADOW_DY), th.shadow));
    b.ops.push(Op::Fill(pill, pill.h / 2.0, th.surface));
    let edge_col = if ln.alert {
        th.live.alpha(0.8)
    } else if st.card.is_some() {
        th.attn.alpha(0.8)
    } else if ln.dashed {
        th.text2
    } else {
        th.line
    };
    b.ops
        .push(Op::Stroke(pill, pill.h / 2.0, k.max(1.0), edge_col, ln.dashed.then(|| b.s(5.0))));
    b.hits.push((pill, Hit::Body));

    // Mic button: the whole target is live, the face is 2 logical pixels in.
    let mic = Rect::new(core.x + edge, core.y + edge, tg, tg);
    let face = mic.inset(b.s(2.0));
    let (mic_fill, mic_ink) = match (st.listen, ln.alert) {
        (_, true) => (th.live.alpha(0.16), th.live),
        (Listen::Listening, _) if st.capturing => (th.live, Rgba::hex(0xFFFFFF)),
        (Listen::Listening, _) => (th.surface2, th.text2),
        (Listen::Asleep, _) => (Rgba(0.0, 0.0, 0.0, 0.0), th.asleep),
        (Listen::MicOff, _) => (th.surface2, th.text2),
    };
    let mic_hover = view.hover == Some(Hit::Mic);
    let mic_pressed = view.pressed == Some(Hit::Mic);
    b.ops.push(Op::Fill(
        face,
        face.h / 2.0,
        if (mic_hover || mic_pressed) && mic_fill.3 == 0.0 {
            th.surface2
        } else {
            mic_fill
        },
    ));
    if st.listen == Listen::Asleep {
        b.ops.push(Op::Stroke(face, face.h / 2.0, (1.5 * k).max(1.0), th.asleep, None));
    }
    if mic_pressed {
        b.ops.push(Op::Fill(face, face.h / 2.0, Rgba(0.0, 0.0, 0.0, 0.28)));
    } else if mic_hover && mic_fill.3 > 0.0 {
        b.ops
            .push(Op::Fill(face, face.h / 2.0, Rgba(1.0, 1.0, 1.0, if th.dark { 0.12 } else { 0.0 })));
        b.ops
            .push(Op::Fill(face, face.h / 2.0, Rgba(0.0, 0.0, 0.0, if th.dark { 0.0 } else { 0.10 })));
    }
    let is = b.s(16.0);
    let icon = if ln.alert { Icon::Alert } else { mic_icon(st.listen) };
    b.ops.push(Op::Icon(
        icon,
        Rect::new(face.cx() - is / 2.0, face.cy() - is / 2.0, is, is),
        mic_ink,
        k,
    ));
    b.hits.push((mic, Hit::Mic));

    // The text region: level meter, text, marks.
    let tx0 = mic.right() + gap;
    let tend = tx0 + text_eff;
    let mut x = tx0;
    // When a held region is narrow (a Stop button came in while the pointer was near), the
    // words come first: the meter and the marks give way.
    let roomy = text_eff >= b.s(140.0);
    if bars_on(st) && roomy {
        let br = Rect::new(x, core.cy() - b.s(8.0), b.s(BARS), b.s(16.0));
        let col = if st.hearing { th.live } else { th.text2 };
        b.ops.push(Op::Bars {
            r: br,
            level: st.level,
            col,
            dim: th.text2.alpha(0.55),
        });
        x = br.right() + gap;
    }
    // The bypass mark always stays.
    let mk = if roomy {
        marks(st)
    } else if st.bypass {
        "bypass".to_string()
    } else {
        String::new()
    };
    let mut tlim = tend;
    if !mk.is_empty() {
        let mw = text.measure(&mk, 12.0 * k, false);
        let mx = (tend - mw).max(x);
        b.text(mx, core.cy(), &mk, 12.0, false, th.text2, (mx, tend));
        tlim = mx - gap;
    }
    let room = (tlim - x).max(0.0);
    let hint = if !st.typing && st.partial.is_empty() && st.card.is_none() && st.error.is_none() {
        view.hover.and_then(|h| hover_hint(h, st))
    } else {
        None
    };
    let hinted = hint.is_some();
    let (shown, tail, muted) = if st.typing {
        if st.typed.is_empty() {
            ("Type a request. Enter sends, Esc closes".to_string(), false, true)
        } else {
            (format!("{}|", st.typed), true, false)
        }
    } else if let Some((long, short)) = hint {
        let s = if text.measure(&long, body_px, false) <= room { long } else { short };
        (s, false, true)
    } else {
        (ln.text.clone(), ln.tail, ln.muted)
    };
    let fitted = if tail {
        fit_tail(text, &shown, body_px, false, room)
    } else {
        fit_end(text, &shown, body_px, false, room)
    };
    let col = if ln.alert && !hinted && !st.typing {
        th.text
    } else if muted {
        th.text2
    } else {
        th.text
    };
    b.text(x, core.cy(), &fitted, 13.0, false, col, (x, tlim.max(x)));

    // The slot, then the menu button at the core's end.
    let more = Rect::new(core.right() - edge - tg, core.y + edge, tg, tg);
    let mut cx = more.x - edge - need;
    for (h, cw) in slot.iter().zip(slot_ws) {
        let r = Rect::new(cx, core.y + edge, cw, tg);
        match h {
            Hit::Stop | Hit::Resume | Hit::Dismiss => {
                let (label, icon, primary) = button_label(*h);
                let armed = *h != Hit::Resume || view.resume_armed;
                b.button(r, label, icon, primary, *h, view, text, if armed { 1.0 } else { 0.45 });
            }
            Hit::Send => b.icon_button(r, Icon::Send, 16.0, Hit::Send, view, false, th.text, 1.0, true),
            _ => {}
        }
        cx += cw + b.s(6.0);
    }
    b.icon_button(
        more,
        Icon::Dots,
        16.0,
        Hit::More,
        view,
        view.panel == Panel::Menu,
        th.text,
        1.0,
        true,
    );

    // The extra controls, drawn once the pill has grown over them, live once fully out.
    if out {
        let live = expand >= 1.0;
        let mut ex = if grow_right { ext.x } else { ext.x + edge };
        let y = core.y + edge;
        let arrow = Rect::new(ex, y, tg, tg);
        ex = arrow.right() + sep;
        let mode = Rect::new(ex, y, mode_w, tg);
        ex = mode.right() + sep;
        let typ = Rect::new(ex, y, tg, tg);
        let inside = |r: &Rect| r.x >= pill.x - 0.5 && r.right() <= pill.right() + 0.5;
        if inside(&arrow) {
            let chev = if view.top { Icon::Chevron } else { Icon::ChevronUp };
            let lit = view.panel == Panel::Mics;
            b.icon_button(arrow, chev, 10.0, Hit::MicArrow, view, lit, th.text2, expand, live);
        }
        if inside(&mode) {
            let face = Rect::new(mode.x, mode.cy() - b.s(12.0), mode.w, b.s(24.0));
            let fill = if view.pressed == Some(Hit::Mode) {
                th.text2.alpha(0.45)
            } else if view.hover == Some(Hit::Mode) {
                th.line
            } else {
                th.surface2
            };
            b.ops.push(Op::Fill(face, face.h / 2.0, fill.alpha(expand)));
            let label = mode_label(st);
            let tw = text.measure(label, 12.0 * k, true);
            b.text(
                face.cx() - tw / 2.0,
                face.cy(),
                label,
                12.0,
                true,
                th.text.alpha(expand),
                (face.x, face.right()),
            );
            if live {
                b.hits.push((mode, Hit::Mode));
            }
        }
        if inside(&typ) {
            b.icon_button(typ, Icon::Keyboard, 16.0, Hit::Type, view, false, th.text, expand, live);
        }
    }
    Frame {
        w: w.round(),
        h: h.round(),
        pill,
        core,
        card: if card_drawn { panel_rect } else { None },
        hits: b.hits,
        ops: b.ops,
        anchor,
        card_drawn,
        resume_drawn: slot.contains(&Hit::Resume),
    }
}

/// One frame of [`hover_sequence`].
#[cfg_attr(not(test), allow(dead_code))]
pub struct Shot {
    pub name: &'static str,
    pub frame: Frame,
    /// The window's top left on screen.
    pub origin: (f32, f32),
    /// The pointer on screen.
    pub pointer: (f32, f32),
    /// The geometry was held for this frame (pointer near, controls out, or a button down).
    pub held: bool,
}

/// Where the scripted pointer is.
#[derive(Clone, Copy)]
enum Ptr {
    Far,
    /// Under the pill's centre, this many logical pixels below its edge.
    Below(f32),
    On(Hit),
}

type Change = fn(&mut UiState);

/// The bar through one hover, run with the same intent, hold and layout code as the window; only
/// the clock and the pointer are scripted. The pointer comes close, a notice arrives, it rests on
/// the mic, the controls come out, words and states change under it, the mic is held down, the
/// pointer leaves and the bar settles.
#[cfg_attr(not(test), allow(dead_code))]
pub fn hover_sequence(k: f32, th: &Theme, align: HAlign, text: &mut dyn Text) -> Vec<Shot> {
    let t0 = Instant::now();
    let screen = (1200.0f32, 900.0f32);
    let mut st = UiState {
        visible: true,
        listen: Listen::Listening,
        capturing: true,
        level: 2,
        hint: "Ctrl+Alt+Space".into(),
        type_key: "Ctrl+Alt+T".into(),
        stop_key: "Ctrl+Alt+Backspace".into(),
        voice_on: true,
        cues_on: true,
        ..Default::default()
    };
    let steps: Vec<(&'static str, u64, Ptr, bool, Change)> = vec![
        ("01-resting", 0, Ptr::Far, false, |_| {}),
        ("02-approach", 400, Ptr::Below(12.0), false, |_| {}),
        ("03-approach-notice", 450, Ptr::Below(12.0), false, |s| {
            s.notice = "Using Headset Microphone (Jabra Evolve2 65)".into()
        }),
        ("04-on-mic", 600, Ptr::On(Hit::Mic), false, |s| s.notice.clear()),
        ("05-dwell-60ms", 660, Ptr::On(Hit::Mic), false, |_| {}),
        ("06-dwell-140ms", 740, Ptr::On(Hit::Mic), false, |_| {}),
        ("07-expanding", 810, Ptr::On(Hit::Mic), false, |_| {}),
        ("08-expanded", 900, Ptr::On(Hit::More), false, |_| {}),
        ("09-transcript", 1000, Ptr::On(Hit::More), false, |s| {
            s.hearing = true;
            s.level = 4;
            s.partial = "open the march report".into();
        }),
        ("10-transcript-longer", 1100, Ptr::On(Hit::More), false, |s| {
            s.partial = "open the march report in excel and export it as a pdf to the shared folder".into()
        }),
        ("11-busy", 1200, Ptr::On(Hit::Mic), false, |s| {
            s.hearing = false;
            s.level = 1;
            s.partial.clear();
            s.busy = true;
            s.step = "Clicking \"Export\" in Excel".into();
            s.queued = 1;
        }),
        ("12-mic-held", 1300, Ptr::On(Hit::Mic), true, |s| {
            s.step = "Typing into \"File name\" in Excel".into()
        }),
        ("13-stopped", 1400, Ptr::On(Hit::Mic), false, |s| {
            s.busy = false;
            s.step.clear();
            s.queued = 0;
            s.stopped = Some(3);
        }),
        ("14-asleep", 1500, Ptr::On(Hit::Mic), false, |s| {
            s.stopped = None;
            s.listen = Listen::Asleep;
            s.capturing = false;
        }),
        ("15-leaving", 1600, Ptr::Below(60.0), false, |_| {}),
        ("16-away-300ms", 1900, Ptr::Far, false, |_| {}),
        ("17-away-700ms", 2300, Ptr::Far, false, |_| {}),
        ("18-collapsing", 2370, Ptr::Far, false, |_| {}),
        ("19-collapsed", 2500, Ptr::Far, false, |_| {}),
    ];
    let mut intent = Intent::Out;
    let mut settle = Settle::default();
    let mut last: Option<(Frame, (f32, f32))> = None;
    let mut out = Vec::new();
    for (name, ms, ptr, down, change) in steps {
        let now = t0 + Duration::from_millis(ms);
        change(&mut st);
        let far = (screen.0, screen.1 + 400.0 * k);
        let pointer = match (ptr, &last) {
            (Ptr::On(h), Some((f, o))) => f.rect_of(h).map_or(far, |r| (o.0 + r.cx(), o.1 + r.cy())),
            (Ptr::Below(d), Some((f, o))) => (o.0 + f.core.cx(), o.1 + f.pill.bottom() + d * k),
            _ => far,
        };
        let (on, near) = match &last {
            Some((f, o)) => {
                let p = f.pill.moved(o.0, o.1);
                (p.contains(pointer.0, pointer.1), p.outset(NEAR * k).contains(pointer.0, pointer.1))
            }
            None => (false, false),
        };
        intent = intent.step(now, on, near, LEAVE, true);
        let held = near || intent != Intent::Out || down;
        let want = geom(&st, intent.open(), k, text, now);
        let (g, e, _) = settle.step(want, held, now);
        let mut view = View {
            inside: intent.open(),
            align,
            geom: Some(g),
            expand: Some(e),
            ..Default::default()
        };
        let f = layout(&st, &view, k, th, text, now);
        let origin = ((screen.0 - f.anchor.0).round(), (screen.1 - f.anchor.1).round());
        view.hover = f.hit(pointer.0 - origin.0, pointer.1 - origin.1).filter(|h| *h != Hit::Body);
        if down {
            view.pressed = view.hover;
        }
        let f = layout(&st, &view, k, th, text, now);
        last = Some((f.clone(), origin));
        out.push(Shot {
            name,
            frame: f,
            origin,
            pointer,
            held,
        });
    }
    out
}

fn shift(op: Op, dy: f32) -> Op {
    match op {
        Op::Shadow(r, a, bl, d, al) => Op::Shadow(r.moved(0.0, dy), a, bl, d, al),
        Op::Fill(r, a, c) => Op::Fill(r.moved(0.0, dy), a, c),
        Op::Stroke(r, a, w, c, d) => Op::Stroke(r.moved(0.0, dy), a, w, c, d),
        Op::Text {
            x,
            cy,
            s,
            px,
            bold,
            col,
            clip,
        } => Op::Text {
            x,
            cy: cy + dy,
            s,
            px,
            bold,
            col,
            clip,
        },
        Op::Icon(i, r, c, k) => Op::Icon(i, r.moved(0.0, dy), c, k),
        Op::Bars { r, level, col, dim } => Op::Bars {
            r: r.moved(0.0, dy),
            level,
            col,
            dim,
        },
    }
}

/// The approval card; returns its height. Laid out at y = 0.
#[allow(clippy::too_many_arguments)]
fn card(b: &mut B, c: &Card, st: &UiState, view: &View, x0: f32, w: f32, text: &mut dyn Text, now: Instant) -> f32 {
    let th = *b.th;
    let k = b.k;
    let p = b.s(16.0);
    let mut y = p;
    let row = b.s(18.0);
    let title = if c.more > 0 {
        format!("Needs your OK \u{b7} {} more waiting", c.more)
    } else {
        "Needs your OK".to_string()
    };
    b.text(x0 + p, y + row / 2.0, &title, 12.0, true, th.attn, (x0, x0 + w));
    let left = c.expires.saturating_duration_since(now);
    let s = left.as_secs() + u64::from(left.subsec_millis() > 0);
    let tl = format!("{}:{:02} left", s / 60, s % 60);
    let tw = text.measure(&tl, 12.0 * k, false);
    b.text(x0 + w - p - tw, y + row / 2.0, &tl, 12.0, false, th.text2, (x0, x0 + w));
    y += row + b.s(8.0);
    let lh = b.s(19.0);
    let body = c.question.trim_end_matches("? Shall I go ahead?").trim_end_matches('?');
    for l in wrap(text, body, 14.0 * k, w - 2.0 * p, 8) {
        b.text(x0 + p, y + lh / 2.0, &l, 14.0, false, th.text, (x0 + p, x0 + w - p));
        y += lh;
    }
    y += b.s(12.0);
    // Time left.
    let bar = Rect::new(x0 + p, y, w - 2.0 * p, b.s(4.0));
    b.ops.push(Op::Fill(bar, bar.h / 2.0, th.line));
    let frac = if c.total.is_zero() {
        0.0
    } else {
        (left.as_secs_f32() / c.total.as_secs_f32()).clamp(0.0, 1.0)
    };
    if frac > 0.0 {
        b.ops.push(Op::Fill(
            Rect::new(bar.x, bar.y, (bar.w * frac).max(bar.h), bar.h),
            bar.h / 2.0,
            th.attn,
        ));
    }
    y += bar.h + b.s(14.0);
    // Buttons on the right, the voice line on the left.
    let bh = b.s(TARGET);
    let px = 13.0 * k;
    let yes_label = format!("Yes, {}", c.verb);
    let yes_w = (text.measure(&yes_label, px, true) + 28.0 * k).max(72.0 * k).round();
    let no_w = (text.measure("No", px, true) + 28.0 * k).max(72.0 * k).round();
    let yes = Rect::new(x0 + w - p - yes_w, y, yes_w, bh);
    let no = Rect::new(yes.x - b.s(8.0) - no_w, y, no_w, bh);
    let alpha = if view.armed { 1.0 } else { 0.4 };
    b.button(no, "No", None, false, Hit::No, view, text, alpha);
    b.button(yes, &yes_label, None, true, Hit::Yes, view, text, alpha);
    let hint = match (c.hint, st.listen) {
        (_, Listen::MicOff) | (_, Listen::Asleep) | (VoiceHint::MicOff, _) => "Mic is off: click Yes or No".to_string(),
        (VoiceHint::Wait, _) if !c.code.is_empty() => {
            format!("After the question, say \u{201c}yes, {}\u{201d} or \u{201c}no\u{201d}", c.code)
        }
        (VoiceHint::Wait, _) if c.voice_first => {
            "After the question, say \u{201c}yes, please go ahead\u{201d} or \u{201c}no\u{201d}".to_string()
        }
        (VoiceHint::Wait, _) => "Listen to the question, then answer".to_string(),
        (VoiceHint::Now, _) if !c.code.is_empty() => format!("Say \u{201c}yes, {}\u{201d} or \u{201c}no\u{201d}", c.code),
        (VoiceHint::Now, _) if c.voice_first => "Say \u{201c}yes, please go ahead\u{201d} or \u{201c}no\u{201d}".to_string(),
        (VoiceHint::Now, _) => "Say \u{201c}yes\u{201d} or \u{201c}no\u{201d}".to_string(),
        (VoiceHint::Repeat, _) => "Say \u{201c}repeat the question\u{201d} to answer by voice".to_string(),
    };
    let hmax = no.x - x0 - p - b.s(12.0);
    let lines = wrap(text, &hint, 12.0 * k, hmax, 2);
    let lh2 = b.s(16.0);
    let mut hy = y + bh / 2.0 - lh2 * (lines.len() as f32 - 1.0) / 2.0;
    for l in lines {
        b.text(x0 + p, hy, &l, 12.0, false, th.text2, (x0 + p, no.x));
        hy += lh2;
    }
    y + bh + p
}

struct Item {
    label: String,
    key: String,
    cmd: Option<MenuCmd>,
}

fn menu_items(st: &UiState) -> Vec<Item> {
    let it = |l: &str, k: &str, c: MenuCmd| Item {
        label: l.into(),
        key: k.into(),
        cmd: Some(c),
    };
    let sep = || Item {
        label: String::new(),
        key: String::new(),
        cmd: None,
    };
    let mut v = Vec::new();
    match st.listen {
        Listen::Listening => v.push(it("Go to sleep", &st.hint, MenuCmd::Sleep)),
        _ => v.push(it("Start listening", &st.hint, MenuCmd::Wake)),
    }
    if st.listen == Listen::MicOff {
        v.push(it("Turn the mic on", "", MenuCmd::MicOn));
    } else {
        v.push(it("Turn the mic off", "", MenuCmd::MicOff));
    }
    v.push(it("Microphone", "\u{203a}", MenuCmd::Microphone));
    v.push(it("Type a request", &st.type_key, MenuCmd::Type));
    if st.busy || st.card.is_some() {
        v.push(it("Stop", &st.stop_key, MenuCmd::Stop));
    }
    if st.stopped.is_some_and(|g| g > 0) {
        v.push(it("Resume", "", MenuCmd::Resume));
    }
    v.push(sep());
    if st.guide {
        v.push(it("Switch to act mode", "", MenuCmd::Act));
    } else {
        v.push(it("Switch to guide mode", "", MenuCmd::Guide));
    }
    v.push(if st.voice_on {
        it("Turn voice replies off", "", MenuCmd::VoiceOff)
    } else {
        it("Turn voice replies on", "", MenuCmd::VoiceOn)
    });
    v.push(if st.cues_on {
        it("Turn sounds off", "", MenuCmd::CuesOff)
    } else {
        it("Turn sounds on", "", MenuCmd::CuesOn)
    });
    if !st.strict {
        // Tightens only; loosening is in Settings, behind its code.
        v.push(it("Ask before more", "", MenuCmd::Stricter));
    }
    if !st.claude_model.is_empty() {
        let model = st.claude_model.to_ascii_lowercase();
        let (label, cmd) = if model.contains("sonnet") {
            ("Use opus", MenuCmd::UseOpus)
        } else {
            ("Use sonnet", MenuCmd::UseSonnet)
        };
        v.push(it(label, &format!("Model: {}", st.claude_model), cmd));
    }
    v.push(sep());
    v.push(it("Hide for 1 hour", "", MenuCmd::Hide));
    v.push(it("Settings", "", MenuCmd::Settings));
    v.push(it("What can I say?", "", MenuCmd::Help));
    v.push(sep());
    v.push(it("Quit skyclimb", "", MenuCmd::Quit));
    v
}

fn menu(b: &mut B, st: &UiState, view: &View, x0: f32, w: f32, text: &mut dyn Text) -> f32 {
    let th = *b.th;
    let k = b.k;
    let p = b.s(6.0);
    let mut y = p;
    let rh = b.s(TARGET);
    for item in menu_items(st) {
        let Some(cmd) = item.cmd else {
            let sy = y + b.s(4.0);
            b.ops
                .push(Op::Fill(Rect::new(x0 + b.s(12.0), sy, w - b.s(24.0), k.max(1.0)), 0.0, th.line));
            y += b.s(9.0);
            continue;
        };
        let r = Rect::new(x0 + p, y, w - 2.0 * p, rh);
        let hit = Hit::Menu(cmd);
        if view.hover == Some(hit) {
            b.ops.push(Op::Fill(r, b.s(6.0), th.surface2));
        }
        b.text(r.x + b.s(10.0), r.cy(), &item.label, 13.0, false, th.text, (r.x, r.right()));
        if !item.key.is_empty() {
            let kw = text.measure(&item.key, 12.0 * k, false);
            b.text(
                r.right() - b.s(10.0) - kw,
                r.cy(),
                &item.key,
                12.0,
                false,
                th.text2,
                (r.x, r.right()),
            );
        }
        b.hits.push((r, hit));
        y += rh;
    }
    y + p
}

fn mics(b: &mut B, st: &UiState, view: &View, x0: f32, w: f32, text: &mut dyn Text) -> f32 {
    let th = *b.th;
    let k = b.k;
    let p = b.s(6.0);
    let mut y = b.s(10.0);
    b.text(x0 + b.s(16.0), y + b.s(9.0), "Microphone", 12.0, true, th.text2, (x0, x0 + w));
    y += b.s(24.0);
    let rh = b.s(32.0);
    for (i, m) in st.mics.iter().enumerate() {
        let r = Rect::new(x0 + p, y, w - 2.0 * p, rh);
        let hit = Hit::MicRow(i);
        if view.hover == Some(hit) && m.present {
            b.ops.push(Op::Fill(r, b.s(6.0), th.surface2));
        }
        let rs = b.s(16.0);
        let col = if m.present { th.text } else { th.text2.alpha(0.7) };
        b.ops.push(Op::Icon(
            Icon::Radio(m.chosen),
            Rect::new(r.x + b.s(10.0), r.cy() - rs / 2.0, rs, rs),
            if m.chosen { th.focus } else { th.text2 },
            k,
        ));
        let lx = r.x + b.s(36.0);
        let mut label = if i == 0 { m.label.clone() } else { format!("{}   {}", i, m.label) };
        if !m.present {
            label.push_str(" (not connected)");
        }
        let meter = m.chosen && st.listen == Listen::Listening && st.capturing;
        let right = r.right() - if meter { b.s(40.0) } else { b.s(10.0) };
        let fitted = fit_end(text, &label, 13.0 * k, false, right - lx);
        b.text(lx, r.cy(), &fitted, 13.0, false, col, (lx, right));
        if meter {
            let br = Rect::new(r.right() - b.s(28.0), r.cy() - b.s(8.0), b.s(18.0), b.s(16.0));
            b.ops.push(Op::Bars {
                r: br,
                level: st.level,
                col: th.live,
                dim: th.text2.alpha(0.55),
            });
        }
        b.hits.push((r, hit));
        y += rh;
    }
    if st.mics.is_empty() {
        b.text(
            x0 + b.s(16.0),
            y + b.s(14.0),
            "No microphone found",
            13.0,
            false,
            th.text2,
            (x0, x0 + w),
        );
        y += b.s(28.0);
    }
    y += b.s(4.0);
    b.ops
        .push(Op::Fill(Rect::new(x0 + b.s(12.0), y, w - b.s(24.0), k.max(1.0)), 0.0, th.line));
    y += b.s(8.0);
    b.text(
        x0 + b.s(16.0),
        y + b.s(10.0),
        "No echo filter yet: a headset helps",
        12.0,
        false,
        th.text2,
        (x0, x0 + w),
    );
    y + b.s(20.0) + b.s(10.0)
}

/// What the "what can I say" panel lists: (phrase, what it does).
pub const HELP: &[(&str, &str)] = &[
    ("stop", "stops whatever runs"),
    ("resume", "lets it act again after a stop"),
    ("yes / no", "answers a question"),
    ("repeat the question", "says the question again"),
    ("go to sleep", "pauses listening"),
    ("turn off the microphone", "stops all audio"),
    ("use microphone 2", "switches the input"),
    ("guide mode / act mode", "show me, or do it"),
    ("circle that logo", "marks anything on screen, pictures too"),
    ("what is that on screen 2", "looks at a whole screen"),
    ("add a word", "teaches it a name it mishears"),
    ("talk to me / stop talking", "spoken replies on or off"),
    ("clear the screen", "takes the marks away"),
    ("show that again", "draws the last answer again"),
    ("hide the bar", "hides this bar"),
    ("quit skyclimb", "asks, then quits"),
];

fn help(b: &mut B, x0: f32, w: f32, text: &mut dyn Text) -> f32 {
    let th = *b.th;
    let k = b.k;
    let p = b.s(16.0);
    let mut y = b.s(12.0);
    b.text(x0 + p, y + b.s(9.0), "What you can say", 12.0, true, th.text2, (x0, x0 + w));
    y += b.s(26.0);
    let col = HELP.iter().map(|(s, _)| text.measure(s, 13.0 * k, true)).fold(0.0, f32::max) + b.s(16.0);
    let rh = b.s(22.0);
    for (s, d) in HELP {
        b.text(x0 + p, y + rh / 2.0, s, 13.0, true, th.text, (x0, x0 + w));
        let dx = x0 + p + col;
        let fitted = fit_end(text, d, 13.0 * k, false, x0 + w - p - dx);
        b.text(dx, y + rh / 2.0, &fitted, 13.0, false, th.text2, (dx, x0 + w - p));
        y += rh;
    }
    y += b.s(6.0);
    b.text(x0 + p, y + b.s(8.0), "Click to close", 12.0, false, th.text2, (x0, x0 + w));
    y + b.s(16.0) + b.s(12.0)
}

/// Draws a frame. `bg`, when given, is painted under everything (offscreen renders only).
pub fn paint(f: &Frame, text: &mut dyn Text) -> Canvas {
    let mut cv = Canvas::new(f.w.max(1.0) as usize, f.h.max(1.0) as usize);
    for op in &f.ops {
        match op {
            Op::Shadow(r, rad, blur, dy, a) => cv.shadow(*r, *rad, *blur, *dy, *a),
            Op::Fill(r, rad, c) => cv.fill(*r, *rad, *c),
            Op::Stroke(r, rad, w, c, d) => cv.stroke(*r, *rad, *w, *c, *d),
            Op::Text {
                x,
                cy,
                s,
                px,
                bold,
                col,
                clip,
            } => {
                if let Some(m) = text.mask(s, *px, *bold) {
                    cv.text(&m, *x, (cy - m.h as f32 / 2.0).round(), *col, Some(*clip));
                }
            }
            Op::Icon(i, r, c, k) => icon(&mut cv, *i, *r, *c, *k),
            Op::Bars { r, level, col, dim } => {
                let bw = (r.w / 9.0 * 2.0).max(1.5);
                let gap = (r.w - 5.0 * bw) / 4.0;
                // A fixed gentle shape so five equal bars still read as a meter.
                const SHAPE: [f32; 5] = [0.55, 0.8, 1.0, 0.8, 0.55];
                for (i, s) in SHAPE.iter().enumerate() {
                    let lit = (i as u8) < *level || (*level > 0 && i == 2);
                    let full = if *level == 0 { 0.0 } else { (*level as f32 / 5.0).min(1.0) };
                    let hgt = (r.h * 0.25 + r.h * 0.75 * full * s).max(bw);
                    let x = r.x + i as f32 * (bw + gap);
                    let br = Rect::new(x, r.cy() - hgt / 2.0, bw, hgt);
                    cv.fill(br, bw / 2.0, if lit { *col } else { *dim });
                }
            }
        }
    }
    cv
}

/// Draws an icon in its box (16 logical px designs, `k` scale).
fn icon(cv: &mut Canvas, i: Icon, r: Rect, c: Rgba, k: f32) {
    let sw = (1.5 * k).max(1.0);
    let u = r.w / 16.0;
    let p = |x: f32, y: f32| (r.x + x * u, r.y + y * u);
    match i {
        Icon::Mic | Icon::MicSlash | Icon::MicAsleep => {
            let body = Rect::new(r.x + 5.5 * u, r.y + 1.5 * u, 5.0 * u, 8.5 * u);
            if i == Icon::Mic {
                cv.fill(body, 2.5 * u, c);
            } else {
                cv.stroke(body, 2.5 * u, sw, c, None);
            }
            cv.arc(p(8.0, 7.5), 4.5 * u, 0.0, std::f32::consts::PI, sw, c);
            cv.line(p(8.0, 12.0), p(8.0, 14.5), sw, c);
            if i == Icon::MicSlash {
                cv.line(p(2.5, 2.0), p(13.5, 14.0), sw, c);
            }
        }
        Icon::Chevron => {
            cv.line(p(3.0, 5.5), p(8.0, 10.5), sw, c);
            cv.line(p(8.0, 10.5), p(13.0, 5.5), sw, c);
        }
        Icon::ChevronUp => {
            cv.line(p(3.0, 10.5), p(8.0, 5.5), sw, c);
            cv.line(p(8.0, 5.5), p(13.0, 10.5), sw, c);
        }
        Icon::Stop => cv.fill(Rect::new(r.x + 3.5 * u, r.y + 3.5 * u, 9.0 * u, 9.0 * u), 2.0 * u, c),
        Icon::Play => cv.triangle([p(4.5, 3.0), p(13.0, 8.0), p(4.5, 13.0)], c),
        Icon::Keyboard => {
            cv.stroke(Rect::new(r.x + 1.0 * u, r.y + 3.5 * u, 14.0 * u, 9.5 * u), 2.0 * u, sw, c, None);
            for (x, y) in [(4.5, 6.5), (7.0, 6.5), (9.5, 6.5), (12.0, 6.5), (4.5, 9.0), (12.0, 9.0)] {
                cv.circle(p(x, y), 0.75 * u.max(1.0 / u), c);
            }
            cv.line(p(6.5, 9.8), p(9.5, 9.8), sw, c);
        }
        Icon::Dots => {
            for x in [3.5, 8.0, 12.5] {
                cv.circle(p(x, 8.0), 1.35 * u, c);
            }
        }
        Icon::Send => {
            cv.line(p(8.0, 13.0), p(8.0, 3.5), sw, c);
            cv.line(p(3.5, 8.0), p(8.0, 3.5), sw, c);
            cv.line(p(12.5, 8.0), p(8.0, 3.5), sw, c);
        }
        Icon::Alert => {
            cv.line(p(8.0, 3.0), p(8.0, 9.5), sw * 1.2, c);
            cv.circle(p(8.0, 12.8), 1.1 * u, c);
        }
        Icon::Radio(on) => {
            cv.ring(p(8.0, 8.0), 6.0 * u, sw, c);
            if on {
                cv.circle(p(8.0, 8.0), 3.2 * u, c);
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Text without a platform: every character is `0.5 * px` wide.
    pub struct FakeText;

    impl Text for FakeText {
        fn measure(&mut self, s: &str, px: f32, _bold: bool) -> f32 {
            s.chars().count() as f32 * px * 0.5
        }
        fn mask(&mut self, s: &str, px: f32, bold: bool) -> Option<Rc<TextMask>> {
            let w = self.measure(s, px, bold).ceil() as usize;
            let h = (px * 1.3).ceil() as usize;
            Some(Rc::new(TextMask {
                w,
                h,
                cov: vec![200; w * h],
            }))
        }
    }

    pub fn idle() -> UiState {
        UiState {
            visible: true,
            listen: Listen::Listening,
            capturing: true,
            hint: "Ctrl+Alt+Space".into(),
            voice_on: true,
            cues_on: true,
            ..Default::default()
        }
    }

    fn frame(st: &UiState, v: &View, k: f32) -> Frame {
        layout(st, v, k, &Theme::dark(), &mut FakeText, Instant::now())
    }

    /// A rectangle relative to the frame's anchor: where it is on screen, less a constant.
    fn on_screen(f: &Frame, r: Rect) -> Rect {
        r.moved(-f.anchor.0, -f.anchor.1)
    }

    #[test]
    fn mute_and_menu_are_on_the_resting_pill_at_the_same_place_as_expanded() {
        let st = idle();
        for align in [HAlign::Center, HAlign::Left, HAlign::Right] {
            for k in [1.0, 1.5] {
                let rest = frame(
                    &st,
                    &View {
                        align,
                        ..Default::default()
                    },
                    k,
                );
                let hov = frame(
                    &st,
                    &View {
                        align,
                        inside: true,
                        ..Default::default()
                    },
                    k,
                );
                assert_eq!(rest.pill.h, 40.0 * k);
                assert_eq!(hov.pill.h, rest.pill.h);
                assert!(rest.rect_of(Hit::Mode).is_none() && hov.rect_of(Hit::Mode).is_some());
                for h in [Hit::Mic, Hit::More] {
                    let (a, b) = (rest.rect_of(h).unwrap(), hov.rect_of(h).unwrap());
                    assert_eq!(on_screen(&rest, a), on_screen(&hov, b), "{h:?} moved at {align:?} {k}");
                    assert_eq!(rest.hit(a.cx(), a.cy()), Some(h));
                }
                for h in [Hit::MicArrow, Hit::Mode, Hit::Type] {
                    let r = hov.rect_of(h).unwrap();
                    assert_eq!(hov.hit(r.cx(), r.cy()), Some(h));
                }
                // The anchor is on the core, at its bottom edge.
                assert_eq!(rest.anchor.1, rest.core.bottom());
            }
        }
    }

    #[test]
    fn targets_are_32_px_at_100_and_scale_with_dpi() {
        let now = Instant::now();
        let mut busy = idle();
        busy.busy = true;
        busy.step = "Working".into();
        let mut stopped = idle();
        stopped.stopped = Some(2);
        let mut typing = idle();
        typing.typing = true;
        let mut asking = idle();
        asking.card = Some(test_card(now));
        let open = View {
            inside: true,
            ..Default::default()
        };
        let menu = View {
            panel: Panel::Menu,
            ..Default::default()
        };
        for k in [1.0f32, 1.25, 1.5, 2.0] {
            let min = (32.0 * k).round();
            for (st, v) in [
                (&idle(), &open),
                (&busy, &open),
                (&stopped, &open),
                (&typing, &open),
                (&asking, &open),
                (&idle(), &menu),
            ] {
                let f = layout(st, v, k, &Theme::dark(), &mut FakeText, now);
                let mut n = 0;
                for (r, h) in &f.hits {
                    if matches!(h, Hit::Body | Hit::Panel) {
                        continue;
                    }
                    n += 1;
                    assert!(r.h >= min, "{h:?} is {} high at {k}", r.h);
                    if !matches!(h, Hit::Menu(_) | Hit::MicRow(_)) {
                        assert!(r.w >= min, "{h:?} is {} wide at {k}", r.w);
                    }
                    // What is under the middle of a target is that target.
                    assert_eq!(f.hit(r.cx(), r.cy()), Some(*h));
                }
                assert!(n >= 2);
            }
        }
    }

    #[test]
    fn hover_sequence_holds_every_button_still() {
        for align in [HAlign::Center, HAlign::Left, HAlign::Right] {
            for k in [1.0f32, 1.5] {
                let seq = hover_sequence(k, &Theme::dark(), align, &mut FakeText);
                let at = |n: &str| seq.iter().find(|s| s.name.starts_with(n)).unwrap();
                let scr = |s: &Shot, h: Hit| s.frame.rect_of(h).map(|r| r.moved(s.origin.0, s.origin.1));
                // Every frame from the approach until the pointer has been away 600 ms is held.
                let held: Vec<&Shot> = seq.iter().filter(|s| s.held).collect();
                assert_eq!(held.first().unwrap().name, "02-approach");
                assert_eq!(held.last().unwrap().name, "16-away-300ms");
                for h in [Hit::Mic, Hit::More, Hit::Stop, Hit::Resume, Hit::MicArrow, Hit::Mode, Hit::Type] {
                    let rects: Vec<(&str, Rect)> = seq
                        .iter()
                        .take_while(|s| s.name < "17")
                        .filter_map(|s| scr(s, h).map(|r| (s.name, r)))
                        .collect();
                    for w in rects.windows(2) {
                        assert_eq!(w[0].1, w[1].1, "{h:?} moved from {} to {} at {align:?} {k}", w[0].0, w[1].0);
                    }
                }
                // Mute: one rectangle collapsed (resting, dwelling) and expanded.
                let mic = scr(at("01"), Hit::Mic).unwrap();
                for n in ["04", "05", "08", "10", "12", "14"] {
                    assert_eq!(scr(at(n), Hit::Mic), Some(mic), "{n}");
                }
                // Stop and Resume share the slot's right edge, flush with the menu button.
                let (stop, resume) = (scr(at("11"), Hit::Stop).unwrap(), scr(at("13"), Hit::Resume).unwrap());
                assert_eq!(stop.right(), resume.right());
                // Nothing changes the pill's size while held, except the controls coming out.
                let pill = |n: &str| at(n).frame.pill.moved(at(n).origin.0, at(n).origin.1);
                for n in ["02", "03", "04", "05", "06"] {
                    assert_eq!(pill(n), pill("01"), "{n}");
                }
                for n in ["09", "10", "11", "12", "13", "14", "15", "16"] {
                    assert_eq!(pill(n), pill("08"), "{n}");
                }
                // No expansion on the way in or during the first 120 ms on the pill.
                for n in ["02", "03", "04", "05"] {
                    assert!(at(n).frame.rect_of(Hit::Mode).is_none(), "{n} expanded early");
                }
                assert!(at("08").frame.rect_of(Hit::Mode).is_some());
                // Mid-way out the controls are drawn but not yet live, and the pill is between.
                let mid = &at("07").frame;
                assert!(mid.pill.w > at("04").frame.pill.w && mid.pill.w < at("08").frame.pill.w);
                assert!(mid.rect_of(Hit::Mode).is_none());
                // Held 300 ms after leaving; collapsed and settled after 600 ms away.
                assert!(at("16").frame.rect_of(Hit::Mode).is_some());
                assert!(at("19").frame.rect_of(Hit::Mode).is_none());
                // A press and release at one point lands on the same control across the repaint
                // between them (frame 12 holds the mic down while the step text changes).
                let p = at("12").pointer;
                for n in ["12", "13"] {
                    let s = at(n);
                    assert_eq!(s.frame.hit(p.0 - s.origin.0, p.1 - s.origin.1), Some(Hit::Mic), "{n}");
                }
            }
        }
    }

    #[test]
    fn hover_intent_needs_a_dwell_and_a_padded_leave() {
        let t = Instant::now();
        let ms = |n: u64| t + Duration::from_millis(n);
        // A quick pass over the pill never opens it.
        let mut i = Intent::Out;
        for (n, on) in [(0, true), (40, true), (80, true), (110, false), (200, false)] {
            i = i.step(ms(n), on, on, LEAVE, true);
            assert!(!i.open(), "{n}");
        }
        assert_eq!(i, Intent::Out);
        // A rest of 120 ms opens it.
        let mut i = Intent::Out;
        for n in [0, 30, 60, 90] {
            i = i.step(ms(n), true, true, LEAVE, true);
            assert!(!i.open());
        }
        i = i.step(ms(121), true, true, LEAVE, true);
        assert_eq!(i, Intent::Open);
        // Off the pill but inside the padded area: stays open however long.
        for n in [200, 1000, 5000] {
            i = i.step(ms(n), false, true, LEAVE, true);
            assert_eq!(i, Intent::Open);
        }
        // Outside the padded area: open for 600 ms, then closed.
        i = i.step(ms(6000), false, false, LEAVE, true);
        assert!(i.open());
        i = i.step(ms(6590), false, false, LEAVE, true);
        assert!(i.open());
        // Coming back inside the padded area keeps it open and restarts the wait.
        i = i.step(ms(6595), false, true, LEAVE, true);
        assert_eq!(i, Intent::Open);
        i = i.step(ms(7000), false, false, LEAVE, true);
        i = i.step(ms(7599), false, false, LEAVE, true);
        assert!(i.open());
        i = i.step(ms(7600), false, false, LEAVE, true);
        assert_eq!(i, Intent::Out);
        // Hover expansion off: never opens.
        let mut i = Intent::Out;
        for n in [0, 100, 200, 400] {
            i = i.step(ms(n), true, true, LEAVE, false);
        }
        assert!(!i.open());
    }

    #[test]
    fn held_geometry_ignores_the_state_and_eases_after() {
        let t = Instant::now();
        let ms = |n: u64| t + Duration::from_millis(n);
        let small = Geom {
            text_w: 160.0,
            slot_w: 0.0,
            extras: false,
        };
        let wide = Geom {
            text_w: 320.0,
            slot_w: 80.0,
            extras: false,
        };
        let mut s = Settle::default();
        assert_eq!(s.step(small, false, ms(0)), (small, 0.0, false));
        // Held: the wider geometry is ignored, the extras may come out.
        assert_eq!(s.step(wide, true, ms(10)).0, small);
        let open = Geom { extras: true, ..wide };
        let (g, e, anim) = s.step(open, true, ms(20));
        assert_eq!((g.text_w, g.slot_w), (160.0, 0.0));
        assert!(anim && e == 0.0);
        let (_, e, _) = s.step(open, true, ms(90));
        assert!(e > 0.5 && e < 1.0, "{e}");
        assert_eq!(s.step(open, true, ms(200)), (Geom { extras: true, ..small }, 1.0, false));
        // Thawed: eases to the new geometry over 140 ms, then rests (no animation left).
        let (g, _, anim) = s.step(wide, false, ms(300));
        assert!(anim && g.text_w == 160.0);
        let (g, _, _) = s.step(wide, false, ms(370));
        assert!(g.text_w > 160.0 && g.text_w < 320.0);
        assert_eq!(s.step(wide, false, ms(440)), (wide, 0.0, false));
        assert_eq!(s.step(wide, false, ms(2000)), (wide, 0.0, false));
    }

    #[test]
    fn text_changes_inside_a_held_geometry_never_move_a_button() {
        let mut st = idle();
        let g = geom(&st, false, 1.0, &mut FakeText, Instant::now());
        let v = View {
            geom: Some(g),
            ..Default::default()
        };
        let base = frame(&st, &v, 1.0);
        for p in ["a", "open the march report", &"word ".repeat(80)] {
            st.partial = p.to_string();
            let f = frame(&st, &v, 1.0);
            assert_eq!((f.w, f.h, f.pill), (base.w, base.h, base.pill));
            for h in [Hit::Mic, Hit::More] {
                assert_eq!(f.rect_of(h), base.rect_of(h));
            }
            // The text stays inside its region.
            for op in &f.ops {
                if let Op::Text { clip, .. } = op {
                    assert!(clip.1 <= f.rect_of(Hit::More).unwrap().x);
                }
            }
        }
    }

    #[test]
    fn controls_never_overlap_and_scale_with_dpi() {
        let mut st = idle();
        st.busy = true;
        st.step = "Clicking \"Export\" in Excel".into();
        st.queued = 2;
        for k in [1.0, 1.5, 2.0] {
            let v = View {
                inside: true,
                ..Default::default()
            };
            let f = frame(&st, &v, k);
            let ctl: Vec<&(Rect, Hit)> = f.hits.iter().filter(|(_, h)| !matches!(h, Hit::Body | Hit::Panel)).collect();
            for (i, a) in ctl.iter().enumerate() {
                assert!(
                    a.0.x >= f.pill.x && a.0.right() <= f.pill.right() + 0.5,
                    "{:?} outside the pill",
                    a.1
                );
                for b in &ctl[i + 1..] {
                    assert!(!a.0.overlaps(&b.0), "{:?} overlaps {:?} at {k}", a.1, b.1);
                }
            }
            assert!(f.rect_of(Hit::Stop).is_some());
            assert!(f.pill.w <= 560.0 * k + 1.0, "{} at {k}", f.pill.w);
        }
    }

    #[test]
    fn state_line_follows_priority() {
        let now = Instant::now();
        let mut st = idle();
        assert_eq!(line(&st, now).text, "Listening");
        st.listen = Listen::Asleep;
        assert!(line(&st, now).text.starts_with("Asleep"));
        st.listen = Listen::MicOff;
        assert!(line(&st, now).text.starts_with("Mic off"));
        st.listen = Listen::Listening;
        st.capturing = false;
        assert_eq!(line(&st, now).text, "Opening the microphone", "never Listening over a dead stream");
        st.capturing = true;
        st.busy = true;
        st.thinking_since = Some(now - Duration::from_secs(5));
        assert_eq!(line(&st, now).text, "Thinking 5 s");
        assert_eq!(line(&st, now).buttons, vec![Hit::Stop]);
        st.partial = "export this".into();
        assert!(line(&st, now).tail);
        st.stopped = Some(0);
        let l = line(&st, now);
        assert!(l.dashed && l.buttons.is_empty(), "no Resume before the engine names its stop");
        st.stopped = Some(4);
        assert_eq!(line(&st, now).buttons, vec![Hit::Resume]);
        st.card = Some(test_card(now));
        assert_eq!(line(&st, now).text, "Waiting for you");
        st.error = Some(UiError {
            kind: ErrKind::MicLost,
            text: "Headset disconnected".into(),
        });
        assert!(line(&st, now).alert);
    }

    pub fn test_card(now: Instant) -> Card {
        Card {
            question: "Click \"Send\" in Outlook? Shall I go ahead?".into(),
            verb: "click it".into(),
            expires: now + Duration::from_secs(47),
            total: Duration::from_secs(60),
            hint: VoiceHint::Now,
            more: 0,
            code: "4 7".into(),
            voice_first: false,
        }
    }

    #[test]
    fn card_buttons_sit_away_from_pill_controls() {
        let now = Instant::now();
        let mut st = idle();
        st.card = Some(test_card(now));
        st.approval = Some("q".into());
        st.approval_key = Some(("a1".into(), "n1".into()));
        for top in [false, true] {
            let v = View {
                top,
                armed: true,
                ..Default::default()
            };
            let f = frame(&st, &v, 1.5);
            assert!(f.card_drawn);
            let (yes, no) = (f.rect_of(Hit::Yes).unwrap(), f.rect_of(Hit::No).unwrap());
            for h in [Hit::Stop, Hit::Mic] {
                let r = f.rect_of(h).unwrap();
                assert!(!yes.overlaps(&r) && !no.overlaps(&r));
                // Not stacked straight above or below each other either: a click that slips
                // vertically never lands on the other.
                assert!((yes.cy() - r.cy()).abs() > 30.0);
            }
            assert_eq!(f.hit(yes.cx(), yes.cy()), Some(Hit::Yes));
            let card = f.card.unwrap();
            if top {
                assert!(card.y > f.pill.bottom());
            } else {
                assert!(card.bottom() < f.pill.y);
            }
        }
    }

    #[test]
    fn guarded_controls() {
        assert!(Hit::Yes.guarded(Listen::Listening, false));
        assert!(Hit::Resume.guarded(Listen::Listening, false));
        assert!(Hit::Mic.guarded(Listen::MicOff, false) && Hit::Mic.guarded(Listen::Asleep, false));
        assert!(!Hit::Mic.guarded(Listen::Listening, false), "going to sleep is the safe direction");
        assert!(Hit::Mode.guarded(Listen::Listening, true), "guide to act loosens");
        assert!(!Hit::Mode.guarded(Listen::Listening, false));
        assert!(!Hit::Stop.guarded(Listen::Listening, false));
        assert!(Hit::Menu(MenuCmd::MicOn).guarded(Listen::MicOff, false));
        assert!(!Hit::Menu(MenuCmd::MicOff).guarded(Listen::Listening, false));
        assert!(Hit::MicRow(1).guarded(Listen::Listening, false));
    }

    #[test]
    fn menu_and_mic_list_rows_are_hittable() {
        let mut st = idle();
        st.mics = vec![
            MicRow {
                label: "Default (Realtek Mic Array)".into(),
                present: true,
                chosen: true,
            },
            MicRow {
                label: "Headset Microphone".into(),
                present: true,
                chosen: false,
            },
            MicRow {
                label: "Studio Mic".into(),
                present: false,
                chosen: false,
            },
        ];
        let v = View {
            panel: Panel::Mics,
            ..Default::default()
        };
        let f = frame(&st, &v, 1.0);
        for i in 0..3 {
            let r = f.rect_of(Hit::MicRow(i)).unwrap();
            assert!(r.h >= 28.0);
            assert_eq!(f.hit(r.cx(), r.cy()), Some(Hit::MicRow(i)));
        }
        let v = View {
            panel: Panel::Menu,
            ..Default::default()
        };
        let f = frame(&st, &v, 1.0);
        for c in [
            MenuCmd::Sleep,
            MenuCmd::MicOff,
            MenuCmd::Microphone,
            MenuCmd::Quit,
            MenuCmd::Help,
            MenuCmd::Guide,
        ] {
            assert!(f.rect_of(Hit::Menu(c)).is_some(), "{c:?}");
        }
        assert!(f.rect_of(Hit::Menu(MenuCmd::Resume)).is_none());
    }

    #[test]
    fn fitting_keeps_the_right_end() {
        let mut t = FakeText;
        let s = "export this sheet as a pdf and then mail it";
        let tail = fit_tail(&mut t, s, 10.0, false, 100.0);
        assert!(tail.starts_with('\u{2026}') && tail.ends_with("mail it") && t.measure(&tail, 10.0, false) <= 100.0);
        let end = fit_end(&mut t, s, 10.0, false, 100.0);
        assert!(end.starts_with("export") && end.ends_with('\u{2026}'));
        let w = wrap(&mut t, s, 10.0, 100.0, 2);
        assert_eq!(w.len(), 2);
        assert!(w[1].ends_with('\u{2026}'));
    }

    #[test]
    fn hidden_bar_still_shows_for_a_question_or_a_stop() {
        let mut st = idle();
        st.hidden = true;
        assert!(!st.shown());
        st.stopped = Some(1);
        assert!(st.shown());
        st.stopped = None;
        st.card = Some(test_card(Instant::now()));
        assert!(st.shown());
    }

    #[test]
    fn paints_without_panicking_in_every_state() {
        let now = Instant::now();
        let mut st = idle();
        st.card = Some(test_card(now));
        let f = frame(&st, &View::default(), 1.5);
        let c = paint(&f, &mut FakeText);
        assert_eq!(c.w, f.w as usize);
        assert!(c.px.iter().any(|p| p >> 24 == 255));
    }
}
