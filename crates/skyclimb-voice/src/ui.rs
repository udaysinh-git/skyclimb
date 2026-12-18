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
#[derive(Clone, Debug, Default)]
pub struct View {
    pub hover: Option<Hit>,
    /// The pointer is over the window (controls showing).
    pub inside: bool,
    pub panel: Panel,
    pub align: HAlign,
    /// The pill sits at the top of its monitor: panels open below it.
    pub top: bool,
    /// The approval buttons have been on screen for the arming delay.
    pub armed: bool,
    pub resume_armed: bool,
    /// Size animation: 0 just started, 1 done. With `from` the pill size it grows from.
    pub grow: f32,
    pub from: Option<(f32, f32)>,
    pub dragging: bool,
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

#[derive(Clone, Debug)]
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
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub w: f32,
    pub h: f32,
    pub pill: Rect,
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

    #[cfg(test)]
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

/// A short line about the control under the pointer, with its hotkey.
fn hover_hint(h: Hit, st: &UiState) -> Option<String> {
    let key = |k: &str| if k.is_empty() { String::new() } else { format!("  {k}") };
    Some(match h {
        Hit::Mic => match st.listen {
            Listen::Listening => format!("Go to sleep{}", key(&st.hint)),
            Listen::Asleep => format!("Start listening{}", key(&st.hint)),
            Listen::MicOff => format!("Turn the mic on{}", key(&st.hint)),
        },
        Hit::MicArrow => "Choose a microphone".into(),
        Hit::Type => format!("Type a request{}", key(&st.type_key)),
        Hit::Mode => {
            if st.guide {
                "Guide mode: click for act mode".into()
            } else {
                "Act mode: click for guide mode".into()
            }
        }
        Hit::More => "More".into(),
        Hit::Stop => format!("Stop{}", key(&st.stop_key)),
        Hit::Resume => "Let it act again".into(),
        _ => return None,
    })
}

const SHADOW_BLUR: f32 = 16.0;
const SHADOW_DY: f32 = 4.0;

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
    /// A text button: returns its width.
    #[allow(clippy::too_many_arguments)]
    fn button(&mut self, r: Rect, label: &str, icon: Option<Icon>, primary: bool, hit: Hit, view: &View, text: &mut dyn Text, alpha: f32) {
        let th = *self.th;
        let hover = view.hover == Some(hit);
        let fill = if primary {
            th.text.alpha(if hover { 0.88 } else { 1.0 })
        } else if hover {
            th.line
        } else {
            th.surface2
        };
        let ink = if primary { th.surface } else { th.text };
        self.ops.push(Op::Fill(r, self.s(6.0), fill.alpha(alpha)));
        let px = 13.0 * self.k;
        let tw = text.measure(label, px, true);
        let iw = if icon.is_some() { self.s(16.0) } else { 0.0 };
        let gap = if icon.is_some() && !label.is_empty() { self.s(6.0) } else { 0.0 };
        let mut x = r.cx() - (iw + gap + tw) / 2.0;
        if let Some(i) = icon {
            let ir = Rect::new(x, r.cy() - iw / 2.0, iw, iw);
            self.ops.push(Op::Icon(i, ir, ink.alpha(alpha), self.k));
            x += iw + gap;
        }
        self.text(x, r.cy(), label, 13.0, true, ink.alpha(alpha), (r.x, r.right()));
        self.hits.push((r, hit));
    }
    fn icon_button(&mut self, r: Rect, icon: Icon, hit: Hit, view: &View, alpha: f32) {
        let th = *self.th;
        if view.hover == Some(hit) {
            self.ops.push(Op::Fill(r, r.h / 2.0, th.surface2.alpha(alpha)));
        }
        let s = self.s(16.0);
        self.ops.push(Op::Icon(
            icon,
            Rect::new(r.cx() - s / 2.0, r.cy() - s / 2.0, s, s),
            th.text.alpha(alpha),
            self.k,
        ));
        self.hits.push((r, hit));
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

/// Lays out the window for this state at scale `k` (1.0 = 96 dpi).
pub fn layout(st: &UiState, view: &View, k: f32, th: &Theme, text: &mut dyn Text, now: Instant) -> Frame {
    let mut b = B {
        k,
        th,
        ops: Vec::new(),
        hits: Vec::new(),
    };
    let pad = b.s(SHADOW_BLUR + 6.0);
    let ln = line(st, now);
    let busy_like = st.busy || st.card.is_some() || st.stopped.is_some() || st.error.is_some() || !st.partial.is_empty();
    let expanded = view.inside || view.panel != Panel::None || st.typing || busy_like || view.dragging;
    let ph = if expanded { b.s(40.0) } else { b.s(32.0) };
    let mic_d = if expanded { b.s(28.0) } else { b.s(24.0) };
    let edge = (ph - mic_d) / 2.0;
    let gap = b.s(8.0);
    let body_px = 13.0 * k;

    // Widths of the parts, left to right.
    let arrow_w = if expanded { b.s(16.0) } else { 0.0 };
    let bars_w = if st.listen == Listen::Listening && !st.typing && st.capturing {
        b.s(18.0)
    } else {
        0.0
    };
    let max_w = if st.typing { b.s(480.0) } else { b.s(560.0) };
    let right_controls: Vec<Hit> = if st.typing {
        vec![Hit::Send]
    } else {
        let mut v = ln.buttons.clone();
        if expanded && !busy_like {
            v.extend([Hit::Mode, Hit::Type, Hit::More]);
        } else if expanded {
            v.push(Hit::More);
        }
        v
    };
    let mode_label = if st.guide { "Guide" } else { "Act" };
    let ctl_w = |h: Hit, t: &mut dyn Text| -> f32 {
        match h {
            Hit::Stop | Hit::Resume | Hit::Dismiss => {
                let (l, i, _) = button_label(h);
                let w = t.measure(l, body_px, true) + if i.is_some() { 22.0 * k } else { 0.0 } + 24.0 * k;
                w.max(if h == Hit::Dismiss { 48.0 * k } else { 72.0 * k }).round()
            }
            Hit::Mode => (t.measure(mode_label, 12.0 * k, true) + 20.0 * k).round(),
            _ => (28.0 * k).round(),
        }
    };
    let ctl_widths: Vec<f32> = right_controls.iter().map(|h| ctl_w(*h, text)).collect();
    let ctls_total: f32 = ctl_widths.iter().sum::<f32>() + b.s(6.0) * ctl_widths.len().saturating_sub(1) as f32;
    // Small steady marks at the right of the text: bypass (always while it is on), then the queue.
    let queued = {
        let mut m: Vec<String> = Vec::new();
        if st.bypass {
            m.push("bypass".into());
        }
        if st.queued > 0 && !st.typing {
            m.push(format!("{} queued", st.queued));
        }
        m.join(" · ")
    };
    let queued_w = if queued.is_empty() {
        0.0
    } else {
        text.measure(&queued, 12.0 * k, false) + gap
    };

    // The text: hover hint, typed text, or the state line.
    let hover_text = if expanded && !st.typing && st.partial.is_empty() && st.card.is_none() && st.error.is_none() {
        view.hover.and_then(|h| hover_hint(h, st))
    } else {
        None
    };
    let (shown, tail, muted) = if st.typing {
        if st.typed.is_empty() {
            ("Type a request. Enter sends, Esc closes".to_string(), false, true)
        } else {
            (format!("{}|", st.typed), true, false)
        }
    } else if let Some(h) = &hover_text {
        (h.clone(), false, true)
    } else {
        (ln.text.clone(), ln.tail, ln.muted)
    };
    let lead = edge + mic_d + arrow_w + if bars_w > 0.0 { gap + bars_w } else { 0.0 } + gap;
    let trail = if right_controls.is_empty() {
        b.s(14.0)
    } else {
        b.s(12.0) + ctls_total + edge
    };
    let natural = text.measure(&shown, body_px, false);
    let min_text = if expanded { b.s(150.0) } else { 0.0 };
    let want = lead + natural.max(min_text) + queued_w + trail;
    let pw = want.clamp(if expanded { b.s(300.0) } else { b.s(96.0) }, max_w).round();
    let text_max = (pw - lead - trail - queued_w).max(b.s(20.0));

    // Panels.
    let card_w = b.s(420.0);
    let panel_w = match (st.card.is_some(), view.panel, st.help) {
        (true, _, _) => Some(card_w),
        (_, Panel::Menu, _) => Some(b.s(256.0)),
        (_, Panel::Mics, _) => Some(b.s(360.0)),
        (_, Panel::Help, _) | (_, Panel::None, true) => Some(b.s(400.0)),
        _ => None,
    };
    let inner_w = pw.max(panel_w.unwrap_or(0.0));
    let w = inner_w + 2.0 * pad;

    // Panel contents are laid out first at y = 0, then moved into place.
    let mut panel_ops: Vec<Op> = Vec::new();
    let mut panel_hits: Vec<(Rect, Hit)> = Vec::new();
    let mut panel_h = 0.0;
    let mut card_drawn = false;
    if let Some(pw_) = panel_w {
        let mut pb = B {
            k,
            th,
            ops: Vec::new(),
            hits: Vec::new(),
        };
        let px0 = match view.align {
            HAlign::Left => pad,
            HAlign::Center => pad + (inner_w - pw_) / 2.0,
            HAlign::Right => pad + inner_w - pw_,
        };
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
    let pill_x = match view.align {
        HAlign::Left => pad,
        HAlign::Center => pad + (inner_w - pw) / 2.0,
        HAlign::Right => pad + inner_w - pw,
    };
    let pill = Rect::new(pill_x, pill_y, pw, ph);
    let anchor = (
        match view.align {
            HAlign::Left => pill.x,
            HAlign::Center => pill.cx(),
            HAlign::Right => pill.right(),
        },
        if view.top { pill.y } else { pill.bottom() },
    );

    // Panel shadow, surface and contents.
    let mut panel_rect = None;
    if panel_h > 0.0 {
        let pr = Rect::new(
            match view.align {
                HAlign::Left => pad,
                HAlign::Center => pad + (inner_w - panel_w.unwrap_or(0.0)) / 2.0,
                HAlign::Right => pad + inner_w - panel_w.unwrap_or(0.0),
            },
            panel_y,
            panel_w.unwrap_or(0.0),
            panel_h,
        );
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

    // The pill, possibly mid-way through a size change.
    let drawn = match view.from {
        Some((fw, fh)) if view.grow < 1.0 => {
            let t = 1.0 - (1.0 - view.grow.clamp(0.0, 1.0)).powi(3);
            let dw = fw + (pw - fw) * t;
            let dh = fh + (ph - fh) * t;
            let x = match view.align {
                HAlign::Left => pill.x,
                HAlign::Center => pill.cx() - dw / 2.0,
                HAlign::Right => pill.right() - dw,
            };
            let y = if view.top { pill.y } else { pill.bottom() - dh };
            Rect::new(x, y, dw, dh)
        }
        _ => pill,
    };
    let fade = if view.from.is_some() && view.grow < 1.0 {
        view.grow.clamp(0.0, 1.0)
    } else {
        1.0
    };
    b.ops
        .push(Op::Shadow(drawn, drawn.h / 2.0, b.s(SHADOW_BLUR), b.s(SHADOW_DY), th.shadow));
    b.ops.push(Op::Fill(drawn, drawn.h / 2.0, th.surface));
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
        .push(Op::Stroke(drawn, drawn.h / 2.0, k.max(1.0), edge_col, ln.dashed.then(|| b.s(5.0))));
    b.hits.push((pill, Hit::Body));
    let clip = (drawn.x + edge, drawn.right() - edge);

    // Mic button.
    let mic = Rect::new(pill.x + edge, pill.y + edge, mic_d, mic_d);
    let (mic_fill, mic_ink) = match (st.listen, ln.alert) {
        (_, true) => (th.live.alpha(0.16), th.live),
        (Listen::Listening, _) if st.capturing => (th.live, Rgba::hex(0xFFFFFF)),
        (Listen::Listening, _) => (th.surface2, th.text2),
        (Listen::Asleep, _) => (Rgba(0.0, 0.0, 0.0, 0.0), th.asleep),
        (Listen::MicOff, _) => (th.surface2, th.text2),
    };
    let mic_hover = view.hover == Some(Hit::Mic);
    b.ops.push(Op::Fill(
        mic,
        mic_d / 2.0,
        if mic_hover && mic_fill.3 == 0.0 { th.surface2 } else { mic_fill },
    ));
    if st.listen == Listen::Asleep {
        b.ops.push(Op::Stroke(mic, mic_d / 2.0, (1.5 * k).max(1.0), th.asleep, None));
    }
    if mic_hover && mic_fill.3 > 0.0 {
        b.ops
            .push(Op::Fill(mic, mic_d / 2.0, Rgba(1.0, 1.0, 1.0, if th.dark { 0.10 } else { 0.0 })));
        b.ops
            .push(Op::Fill(mic, mic_d / 2.0, Rgba(0.0, 0.0, 0.0, if th.dark { 0.0 } else { 0.08 })));
    }
    let is = b.s(16.0);
    let icon = if ln.alert { Icon::Alert } else { mic_icon(st.listen) };
    b.ops.push(Op::Icon(
        icon,
        Rect::new(mic.cx() - is / 2.0, mic.cy() - is / 2.0, is, is),
        mic_ink,
        k,
    ));
    b.hits.push((mic, Hit::Mic));
    let mut x = mic.right();
    if arrow_w > 0.0 {
        let ar = Rect::new(x, pill.y + edge, arrow_w, mic_d);
        if view.hover == Some(Hit::MicArrow) || view.panel == Panel::Mics {
            b.ops.push(Op::Fill(ar.inset(b.s(1.0)), b.s(6.0), th.surface2.alpha(fade)));
        }
        let cs = b.s(10.0);
        let chev = if view.top { Icon::Chevron } else { Icon::ChevronUp };
        b.ops.push(Op::Icon(
            chev,
            Rect::new(ar.cx() - cs / 2.0, ar.cy() - cs / 2.0, cs, cs),
            th.text2.alpha(fade),
            k,
        ));
        b.hits.push((ar, Hit::MicArrow));
        x = ar.right();
    }
    if bars_w > 0.0 {
        x += gap;
        let br = Rect::new(x, pill.cy() - b.s(8.0), bars_w, b.s(16.0));
        let col = if st.hearing { th.live } else { th.text2 };
        b.ops.push(Op::Bars {
            r: br,
            level: st.level,
            col,
            dim: th.text2.alpha(0.55),
        });
        x = br.right();
    }
    x += gap;

    // Text.
    let fitted = if tail {
        fit_tail(text, &shown, body_px, false, text_max)
    } else {
        fit_end(text, &shown, body_px, false, text_max)
    };
    let col = if ln.alert && hover_text.is_none() && !st.typing {
        th.text
    } else if muted {
        th.text2
    } else {
        th.text
    };
    b.text(
        x,
        pill.cy(),
        &fitted,
        13.0,
        false,
        col,
        (clip.0, clip.1.min(x + text_max + b.s(2.0))),
    );
    if st.typing {
        let tr = Rect::new(x, pill.y, text_max, ph);
        b.hits.push((tr, Hit::Body));
    }
    let mut x = x + text_max;
    if !queued.is_empty() {
        x += gap;
        b.text(x, pill.cy(), &queued, 12.0, false, th.text2, clip);
        x += queued_w - gap;
    }
    // Right controls, right aligned.
    let mut cx = pill.right() - edge - ctls_total;
    let _ = x;
    for (h, cw) in right_controls.iter().zip(ctl_widths) {
        let alpha = if matches!(h, Hit::Mode | Hit::Type | Hit::More) {
            fade
        } else {
            1.0
        };
        match h {
            Hit::Stop | Hit::Resume | Hit::Dismiss => {
                let r = Rect::new(cx, pill.cy() - b.s(14.0), cw, b.s(28.0));
                let (label, icon, primary) = button_label(*h);
                let armed = *h != Hit::Resume || view.resume_armed;
                b.button(r, label, icon, primary, *h, view, text, if armed { alpha } else { alpha * 0.45 });
            }
            Hit::Mode => {
                let r = Rect::new(cx, pill.cy() - b.s(12.0), cw, b.s(24.0));
                let hover = view.hover == Some(Hit::Mode);
                b.ops
                    .push(Op::Fill(r, r.h / 2.0, if hover { th.line } else { th.surface2 }.alpha(alpha)));
                let tw = text.measure(mode_label, 12.0 * k, true);
                b.text(
                    r.cx() - tw / 2.0,
                    r.cy(),
                    mode_label,
                    12.0,
                    true,
                    th.text.alpha(alpha),
                    (r.x, r.right()),
                );
                b.hits.push((r, Hit::Mode));
            }
            Hit::Type => {
                let r = Rect::new(cx, pill.cy() - b.s(14.0), cw, b.s(28.0));
                b.icon_button(r, Icon::Keyboard, Hit::Type, view, alpha);
            }
            Hit::More => {
                let r = Rect::new(cx, pill.cy() - b.s(14.0), cw, b.s(28.0));
                b.icon_button(r, Icon::Dots, Hit::More, view, alpha);
            }
            Hit::Send => {
                let r = Rect::new(cx, pill.cy() - b.s(14.0), cw, b.s(28.0));
                b.icon_button(r, Icon::Send, Hit::Send, view, alpha);
            }
            _ => {}
        }
        cx += cw + b.s(6.0);
    }
    Frame {
        w: w.round(),
        h: h.round(),
        pill,
        card: if card_drawn { panel_rect } else { None },
        hits: b.hits,
        ops: b.ops,
        anchor,
        card_drawn,
        resume_drawn: ln.buttons.contains(&Hit::Resume),
    }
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
    let bh = b.s(28.0);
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
    let rh = b.s(30.0);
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
    ("voice replies off", "quiet replies"),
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

    #[test]
    fn resting_is_small_and_hover_shows_controls() {
        let st = idle();
        let rest = frame(&st, &View::default(), 1.0);
        assert!(rest.pill.h == 32.0 && rest.pill.w < 200.0, "{:?}", rest.pill);
        assert!(rest.rect_of(Hit::More).is_none());
        let v = View {
            inside: true,
            ..Default::default()
        };
        let hov = frame(&st, &v, 1.0);
        assert_eq!(hov.pill.h, 40.0);
        for h in [Hit::Mic, Hit::MicArrow, Hit::Mode, Hit::Type, Hit::More] {
            let r = hov.rect_of(h).unwrap_or_else(|| panic!("{h:?} missing"));
            assert!(r.w >= 14.0 && r.h >= 24.0, "{h:?} {r:?}");
            assert_eq!(hov.hit(r.cx(), r.cy()), Some(h));
        }
        // The anchor is the pill's bottom centre.
        assert_eq!(hov.anchor, (hov.pill.cx(), hov.pill.bottom()));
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
            assert!(f.pill.w <= 560.0 * k + 1.0);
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
