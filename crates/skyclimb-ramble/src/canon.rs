//! Free phrasings of the instant commands.
//!
//! A small slot parser reads verb, window and destination from the cleaned
//! words using synonym sets, writes the grammar's own wording ("snap this
//! window to the right") and hands that to `skyclimb_intent::parse`. The
//! grammar stays the only authority on intents, slots and safety. Every word
//! must be consumed by the frame: a word the parser does not know ("after the
//! download finishes", "this file", "of excel") means no match, and the
//! utterance goes to the model as before.

use crate::repair::Cleaned;
use crate::text::{self, words_at};
use serde::Serialize;
use skyclimb_intent::{Context, Intent, Parsed, Safety, parse};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Command {
    pub intent: Intent,
    pub safety: Safety,
    /// The text the grammar accepted. Feed this to `parse_stream`.
    pub canonical: String,
    pub via: Via,
    pub remainder: Option<String>,
    pub needs_clause_end: bool,
    /// 100 for the plain grammar on the raw words, 95 once filler and repairs
    /// are removed, 85 for a synonym rewrite. Not a probability.
    pub confidence: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Via {
    /// The grammar accepted the words as heard.
    Grammar,
    /// The grammar accepted the words after filler and repairs were removed.
    Cleaned,
    /// The slot parser rewrote the words into grammar wording.
    Rewrite,
}

fn accept(text: &str, ctx: &Context, via: Via, confidence: u8, compound: bool) -> Option<Command> {
    match parse(text, ctx) {
        Parsed::Intent {
            intent,
            safety,
            needs_clause_end,
            remainder,
            ..
        } if compound || remainder.is_none() => Some(Command {
            intent,
            safety,
            canonical: text.to_string(),
            via,
            remainder,
            needs_clause_end,
            confidence,
        }),
        _ => None,
    }
}

/// The plain grammar on the words as heard, for comparison.
pub fn plain(raw: &str, ctx: &Context) -> Option<Command> {
    accept(raw, ctx, Via::Grammar, 100, true)
}

pub fn matched(raw: &str, cl: &Cleaned, ctx: &Context) -> Option<Command> {
    if cl.uncertain || cl.open_repair || cl.cancelled || cl.toks.is_empty() {
        return None;
    }
    let sky = if cl.sky { "sky " } else { "" };
    // Dictation payloads are the speaker's words: never clean or rewrite them.
    let first: Vec<&str> = cl.toks.iter().take(3).map(|t| t.w.as_str()).collect();
    if text::longest_words(
        strip_frames(&first),
        0,
        &["type", "dictate", "write", "say", "take a note", "note down", "jot down"],
    )
    .is_some()
        || text::longest_words(&first, 0, &["type", "dictate", "write", "say"]).is_some()
    {
        return plain(raw, ctx);
    }
    if cl.repairs.is_empty()
        && cl.dropped == 0
        && let Some(c) = plain(raw, ctx)
    {
        return Some(c);
    }
    let cleaned = format!("{sky}{}", cl.text);
    if let Some(c) = accept(&cleaned, ctx, Via::Cleaned, 95, true) {
        return Some(c);
    }
    let owned: Vec<&str> = cl.toks.iter().map(|t| t.w.as_str()).collect();
    let words = strip_frames(&owned);
    if words.is_empty() {
        return None;
    }
    let extra: Vec<String> = ctx.apps.iter().chain(&ctx.titles).cloned().collect();
    if let Some(canon) = frame(words, &extra) {
        return accept(&format!("{sky}{canon}"), ctx, Via::Rewrite, 85, false);
    }
    // Compound: rewrite the first clause, keep the rest as said.
    for k in 1..words.len() {
        if !matches!(words[k], "and" | "then") {
            continue;
        }
        let mut r = k + 1;
        while r < words.len() && matches!(words[r], "then" | "and") {
            r += 1;
        }
        if r >= words.len() {
            break;
        }
        if let Some(canon) = frame(&words[..k], &extra) {
            let text = format!("{sky}{canon} and {}", words[r..].join(" "));
            if let Some(c) = accept(&text, ctx, Via::Rewrite, 85, true)
                && c.remainder.is_some()
            {
                return Some(c);
            }
        }
    }
    None
}

const START: &[&str] = &[
    "can you please",
    "could you please",
    "would you please",
    "will you please",
    "can you",
    "could you",
    "would you",
    "will you",
    "can u",
    "could u",
    "please",
    "kindly",
    "i want you to",
    "i need you to",
    "i'd like you to",
    "i would like you to",
    "go ahead and",
    "do me a favour and",
    "do me a favor and",
    "let's",
    "lets",
    "just",
    "quickly",
    "now",
    "then",
    "so",
    "okay",
    "ok",
    "hey",
    "try to",
    "try and",
    "you can",
    "i want to",
    "i need to",
    "i'd like to",
    "i would like to",
    "and",
    "also",
];

const END: &[&str] = &[
    "please",
    "for me",
    "thanks",
    "thank you",
    "thank you so much",
    "thanks a lot",
    "right now",
    "now",
    "quickly",
    "real quick",
    "if you can",
    "if you could",
    "will you",
    "would you",
    "okay",
    "ok",
    "yeah",
    "that's it",
    "that's all",
    "as well",
    "for a sec",
    "for a second",
    "already",
    "real fast",
    "then",
];

pub fn strip_frames<'a, 'b>(mut w: &'b [&'a str]) -> &'b [&'a str] {
    while let Some((_, n)) = text::longest_words(w, 0, START) {
        w = &w[n..];
    }
    loop {
        // Longest ending first, and never split a phrase such as "for now".
        let hit = END
            .iter()
            .filter_map(|p| {
                let n = p.split(' ').count();
                (w.len() > n && words_at(w, w.len() - n, p).is_some()).then_some(n)
            })
            .max()
            .filter(|&n| !(w.len() > n && matches!((w[w.len() - n - 1], w[w.len() - n]), ("for", "now") | ("right", "now"))));
        match hit {
            Some(n) => w = &w[..w.len() - n],
            None => break,
        }
    }
    w
}

#[derive(Clone)]
struct P<'a, 'b> {
    w: &'b [&'a str],
    i: usize,
    apps: &'b [String],
    /// Window that a pronoun stands for ("take chrome and put it ...").
    subst: Option<String>,
}

impl P<'_, '_> {
    fn done(&self) -> bool {
        self.i >= self.w.len()
    }
    fn eat(&mut self, phrase: &str) -> bool {
        match words_at(self.w, self.i, phrase) {
            Some(n) => {
                self.i += n;
                true
            }
            None => false,
        }
    }
    fn eat_any(&mut self, list: &[&str]) -> Option<usize> {
        let (k, n) = text::longest_words(self.w, self.i, list)?;
        self.i += n;
        Some(k)
    }
    fn skip(&mut self, list: &[&str]) {
        while self.eat_any(list).is_some() {}
    }
    fn peek(&self) -> Option<&str> {
        self.w.get(self.i).copied()
    }
}

const CURRENT: &[&str] = &[
    "this window here",
    "this window",
    "this app",
    "this program",
    "this one here",
    "this one",
    "this thing",
    "this guy",
    "this",
    "it",
    "that window",
    "that app",
    "that one",
    "that",
    "the current window",
    "the current one",
    "the current app",
    "current window",
    "the active window",
    "active window",
    "the window",
    "whatever's open",
    "whatever is open",
    "the one in front",
    "the front window",
    "the window in front",
    "the focused window",
    "my window",
];
const PRONOUN: &[&str] = &["it", "that", "this", "them"];

const OTHER: &[&str] = &[
    "the other window",
    "the other one",
    "the other app",
    "other window",
    "the previous window",
    "the previous one",
    "previous window",
    "the last window",
    "the last one",
    "the one before",
    "the window before",
    "the one i was on before",
    "the window i was on before",
    "the window i was just on",
    "the one i was just on",
    "the one i was just in",
];

const ORDINALS: &[&str] = &[
    "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth",
];

/// A window reference in grammar wording.
fn window(p: &mut P) -> Option<String> {
    let save = p.i;
    if p.eat_any(OTHER).is_some() {
        return Some("the other window".into());
    }
    if let Some(k) = p.eat_any(CURRENT) {
        if let Some(s) = &p.subst
            && PRONOUN.contains(&CURRENT[k])
        {
            return Some(s.clone());
        }
        return Some("this window".into());
    }
    let article = p.eat("the");
    if let Some(w) = p.peek()
        && let Some(n) = text::ordinal(w)
    {
        p.i += 1;
        if p.eat("window") || p.eat("one") {
            return Some(format!("the {} window", ORDINALS[n - 1]));
        }
        p.i = save;
        return None;
    }
    let extra: Vec<&str> = p.apps.iter().map(String::as_str).collect();
    let name = text::longest_words(p.w, p.i, text::apps())
        .map(|(k, n)| (text::apps()[k], n))
        .into_iter()
        .chain(text::longest_words(p.w, p.i, &extra).map(|(k, n)| (extra[k], n)))
        .max_by_key(|&(_, n)| n);
    if let Some((name, n)) = name {
        p.i += n;
        let suffix = p.eat("window") || p.eat("app") || p.eat("browser") || p.eat("one");
        // Keep the speaker's form: bare common words like "word" stay bare so
        // the grammar can still refuse them.
        return Some(if article || suffix {
            format!("the {name} window")
        } else {
            name.to_string()
        });
    }
    p.i = save;
    None
}

fn app(p: &mut P) -> Option<String> {
    let save = p.i;
    p.eat("the");
    let extra: Vec<&str> = p.apps.iter().map(String::as_str).collect();
    let found = text::longest_words(p.w, p.i, text::apps())
        .map(|(k, n)| (text::apps()[k], n))
        .into_iter()
        .chain(text::longest_words(p.w, p.i, &extra).map(|(k, n)| (extra[k], n)))
        .max_by_key(|&(_, n)| n);
    match found {
        Some((name, n)) => {
            p.i += n;
            let _ = p.eat("app") || p.eat("application") || p.eat("program");
            Some(name.to_string())
        }
        None => {
            p.i = save;
            None
        }
    }
}

const CONNECT: &[&str] = &[
    "over to",
    "over",
    "to",
    "on",
    "onto",
    "into",
    "in",
    "towards",
    "toward",
    "across",
    "all the way",
    "way",
    "the",
    "up to",
    "down to",
    "right to",
];

const ZONE_MOD: &[&str] = &[
    "hand side",
    "hand",
    "side",
    "half",
    "part",
    "portion",
    "corner",
    "quarter",
    "edge",
    "area",
    "section",
    "of the screen",
    "of my screen",
    "of the monitor",
    "of the display",
    "of the desktop",
    "there",
];

/// A destination: a zone or a monitor, in grammar wording.
enum Dest {
    Zone(String),
    Monitor(String),
}

fn dest(p: &mut P, snap: bool) -> Option<Dest> {
    let save = p.i;
    p.skip(CONNECT);
    if p.eat("my") {
        p.skip(&["the"]);
    }
    // Monitors.
    let mon = |p: &mut P| p.eat_any(&["monitor", "screen", "display"]).is_some();
    let which = p.eat_any(&[
        "other", "next", "second", "2nd", "third", "3rd", "first", "1st", "primary", "main", "previous",
    ]);
    if let Some(k) = which {
        if mon(p) {
            let name = [
                "other", "next", "second", "second", "third", "third", "first", "first", "primary", "primary", "previous",
            ][k];
            return Some(Dest::Monitor(format!("the {name} monitor")));
        }
        p.i = save;
        return None;
    }
    if mon(p) {
        let n = match p.peek() {
            Some("1" | "one") => Some("1"),
            Some("2" | "two") => Some("2"),
            Some("3" | "three") => Some("3"),
            _ => None,
        };
        if let Some(n) = n {
            p.i += 1;
            return Some(Dest::Monitor(format!("monitor {n}")));
        }
        p.i = save;
        return None;
    }
    // Zones.
    let vert = p
        .eat_any(&["top", "upper", "bottom", "lower"])
        .map(|k| if k < 2 { "top" } else { "bottom" });
    let horiz = p.eat_any(&["left", "right"]).map(|k| ["left", "right"][k]);
    let center = if vert.is_none() && horiz.is_none() {
        p.eat_any(&["center", "centre", "middle"]).is_some()
    } else {
        false
    };
    let third = if horiz.is_some() || center {
        if p.eat("third") || p.eat("1 third") || p.eat("one third") {
            Some("third")
        } else if p.eat("two thirds") || p.eat("2 thirds") {
            Some("two thirds")
        } else {
            None
        }
    } else {
        None
    };
    let mut qualified = false;
    while p.eat_any(ZONE_MOD).is_some() {
        qualified = true;
    }
    let zone = match (vert, horiz, center, third) {
        (None, Some(h), false, Some(t)) => format!("{h} {t}"),
        (None, None, true, Some("third")) => "center third".into(),
        (Some(v), Some(h), _, None) => format!("{v} {h}"),
        (None, Some(h), _, None) => h.into(),
        (Some(v), None, _, None) => {
            // "put this on top" may mean always on top: only snap, or a
            // qualified "top half", means the top zone.
            if !snap && !qualified {
                p.i = save;
                return None;
            }
            v.into()
        }
        (None, None, true, None) => "center".into(),
        _ => {
            p.i = save;
            return None;
        }
    };
    Some(Dest::Zone(zone))
}

const MOVE: &[&str] = &[
    "move", "put", "shift", "send", "place", "push", "dock", "snap", "throw", "shove", "chuck", "stick", "slide", "drag", "park", "toss",
    "pop", "fling", "scoot", "get", "bring", "take", "keep",
];

fn place(p: &mut P) -> Option<String> {
    let k = p.eat_any(MOVE)?;
    let snap = matches!(MOVE[k], "snap" | "dock");
    let save = p.i;
    let w = match window(p) {
        Some(w) => w,
        None => {
            p.i = save;
            "this window".into()
        }
    };
    p.skip(&["over", "across"]);
    match dest(p, snap)? {
        Dest::Zone(z) => Some(format!("snap {w} to the {z}")),
        Dest::Monitor(m) => Some(format!("move {w} to {m}")),
    }
}

/// "take this window and put it on the left": the pronoun stands for the window.
fn take(p: &mut P) -> Option<String> {
    p.eat_any(&["take", "grab", "get", "pick"])?;
    let w = window(p)?;
    p.eat("up");
    if !p.eat("and") {
        return None;
    }
    p.eat("then");
    let mut rest = P {
        w: &p.w[p.i..],
        i: 0,
        apps: p.apps,
        subst: Some(w),
    };
    let canon = one(&mut rest)?;
    p.i = p.w.len();
    Some(canon)
}

fn state(p: &mut P) -> Option<String> {
    const MAX: &[&str] = &[
        "maximize",
        "maximise",
        "max out",
        "max",
        "blow up",
        "blow",
        "expand",
        "enlarge",
        "full screen",
        "fullscreen",
    ];
    const MIN: &[&str] = &["minimize", "minimise", "hide", "tuck away", "tuck"];
    const RESTORE: &[&str] = &["restore", "unmaximize", "un maximize", "shrink back"];
    let opt_window = |p: &mut P| {
        let save = p.i;
        window(p).unwrap_or_else(|| {
            p.i = save;
            "this window".into()
        })
    };
    if p.eat_any(MAX).is_some() {
        let w = opt_window(p);
        p.skip(&["up", "out", "to full screen", "to fill the screen", "all the way"]);
        return Some(format!("maximize {w}"));
    }
    if p.eat_any(MIN).is_some() {
        let w = opt_window(p);
        p.skip(&["away", "down", "to the taskbar", "for now", "for a bit", "for a second"]);
        return Some(format!("minimize {w}"));
    }
    if p.eat_any(RESTORE).is_some() {
        let w = opt_window(p);
        p.skip(&["down", "back", "to normal size", "to normal", "to its normal size"]);
        return Some(format!("restore {w}"));
    }
    let save = p.i;
    if p.eat_any(&["make", "get", "turn"]).is_some() {
        let w = window(p)?;
        p.skip(&["go", "be", "take up", "fill"]);
        if p.eat_any(&[
            "bigger",
            "big",
            "full screen",
            "fullscreen",
            "full size",
            "full",
            "huge",
            "as big as possible",
            "the whole screen",
            "the entire screen",
            "the screen",
            "maximized",
            "maximised",
        ])
        .is_some()
        {
            return Some(format!("maximize {w}"));
        }
        if p.eat_any(&["normal size", "regular size", "normal", "its normal size"]).is_some() {
            return Some(format!("restore {w}"));
        }
        if p.eat_any(&["out of the way", "out of my way"]).is_some() {
            return Some(format!("minimize {w}"));
        }
        p.i = save;
        return None;
    }
    if p.eat_any(&["put", "send"]).is_some() {
        let w = window(p)?;
        if p.eat_any(&["away", "to the taskbar", "down to the taskbar"]).is_some() {
            return Some(format!("minimize {w}"));
        }
    }
    p.i = save;
    None
}

fn close(p: &mut P) -> Option<String> {
    p.eat_any(&[
        "close",
        "shut",
        "kill",
        "quit",
        "exit",
        "dismiss",
        "get rid of",
        "close out",
        "close down",
        "close off",
        "x out",
    ])?;
    let w = window(p)?;
    p.skip(&["down", "out", "off"]);
    Some(format!("close {w}"))
}

fn launch(p: &mut P) -> Option<String> {
    p.eat_any(&[
        "open", "launch", "start", "run", "fire up", "boot up", "load up", "open up", "start up", "spin up",
    ])?;
    p.eat("up");
    let a = app(p)?;
    p.skip(&["up", "for me"]);
    Some(format!("open {a}"))
}

fn focus(p: &mut P) -> Option<String> {
    const TO: &[&str] = &[
        "switch to",
        "switch over to",
        "switch back to",
        "go to",
        "go back to",
        "go over to",
        "hop to",
        "hop over to",
        "hop back to",
        "jump to",
        "jump over to",
        "jump back to",
        "take me to",
        "take me back to",
        "bring up",
        "pull up",
        "show me",
        "focus on",
        "focus",
        "flip to",
        "flip over to",
        "flip back to",
        "change to",
        "back to",
        "get me to",
        "get me back to",
    ];
    let save = p.i;
    if p.eat_any(TO).is_some() {
        let w = window(p)?;
        if w == "this window" {
            return None;
        }
        return Some(format!("switch to {w}"));
    }
    if p.eat("bring") {
        let w = window(p)?;
        if p.eat_any(&["to the front", "to front", "forward", "up front", "back up", "up"])
            .is_some()
            && w != "this window"
        {
            return Some(format!("switch to {w}"));
        }
    }
    p.i = save;
    None
}

fn scroll(p: &mut P) -> Option<String> {
    let lead = p.eat_any(&["scroll", "go", "move", "page"])?;
    let page = lead == 3;
    let dir = p.eat_any(&["down", "up"]).map(|k| ["down", "up"][k]);
    if lead == 0 && dir.is_none() {
        if p.eat_any(&["to the top", "all the way up", "all the way to the top", "right to the top"])
            .is_some()
        {
            return Some("scroll to the top".into());
        }
        if p.eat_any(&[
            "to the bottom",
            "all the way down",
            "all the way to the bottom",
            "right to the bottom",
        ])
        .is_some()
        {
            return Some("scroll to the bottom".into());
        }
        return None;
    }
    let dir = dir?;
    if page {
        return Some(format!("scroll a page {dir}"));
    }
    p.skip(&["some", "more"]);
    let amount = match p.eat_any(&[
        "a little bit",
        "a little",
        "a bit",
        "a tad",
        "a touch",
        "slightly",
        "little bit",
        "little",
        "bit",
        "a lot",
        "lots",
        "a ton",
        "a page",
        "one page",
        "1 page",
        "all the way",
        "to the top",
        "to the bottom",
    ]) {
        None => "",
        Some(0..=7) => " a little",
        Some(8..=10) => " a lot",
        Some(11..=13) => " a page",
        Some(_) => return Some(format!("scroll {}", if dir == "up" { "to the top" } else { "to the bottom" })),
    };
    p.skip(&["more"]);
    // "go down" and "move up" alone are too vague: require an amount.
    if lead != 0 && amount.is_empty() {
        return None;
    }
    Some(format!("scroll {dir}{amount}"))
}

fn arrange(p: &mut P) -> Option<String> {
    let save = p.i;
    // Swap.
    if p.eat_any(&["swap", "switch", "flip", "exchange", "trade", "interchange"]).is_some() {
        let both = p.eat_any(&[
            "them",
            "these two windows",
            "these 2 windows",
            "these two",
            "these 2",
            "these windows",
            "these",
            "the two windows",
            "the 2 windows",
            "the two",
            "the 2",
            "the windows",
            "both windows",
            "both",
        ]);
        if both.is_some() {
            p.skip(&["around", "over", "places", "sides", "round"]);
            return Some("swap them".into());
        }
        if let Some(a) = window(p)
            && p.eat_any(&["and", "with"]).is_some()
            && let Some(b) = window(p)
        {
            p.skip(&["around", "over", "places", "sides"]);
            return Some(format!("swap {a} and {b}"));
        }
        p.i = save;
        return None;
    }
    // Side by side.
    if p.eat_any(&[
        "put", "arrange", "show", "get", "have", "place", "set", "line up", "lay out", "keep",
    ])
    .is_some()
    {
        let who = if let Some(k) = p.eat_any(&[
            "these two windows",
            "these 2 windows",
            "these two",
            "these 2",
            "the two windows",
            "the 2 windows",
            "both windows",
            "both",
            "them",
            "these windows",
        ]) {
            let _ = k;
            "these 2 windows".to_string()
        } else if p
            .eat_any(&["everything", "all my windows", "all the windows", "all windows"])
            .is_some()
        {
            "everything".to_string()
        } else {
            let a = window(p)?;
            if !p.eat("and") {
                p.i = save;
                return None;
            }
            let b = window(p)?;
            format!("{a} and {b}")
        };
        p.skip(&["up"]);
        let layout = match p.eat_any(&[
            "side by side",
            "next to each other",
            "beside each other",
            "left and right",
            "top and bottom",
            "one on top of the other",
            "in a grid",
            "in columns",
        ])? {
            0..=3 => "side by side",
            4 | 5 => "top and bottom",
            6 => "in a grid",
            _ => "in columns",
        };
        return Some(format!("put {who} {layout}"));
    }
    p.i = save;
    None
}

fn undo(p: &mut P) -> Option<String> {
    if p.eat_any(&["undo", "revert", "reverse"]).is_some() {
        if p.eat_any(&["that", "it", "this"]).is_some() {
            return Some("undo that".into());
        }
        if p.eat_any(&[
            "the layout",
            "my layout",
            "the last layout change",
            "the layout change",
            "the split",
        ])
        .is_some()
        {
            return Some("undo my last layout change".into());
        }
        return None;
    }
    if p.eat_any(&[
        "put it back",
        "put everything back",
        "put things back",
        "put them back",
        "put the windows back",
        "put this back",
    ])
    .is_some()
    {
        p.skip(&[
            "how it was",
            "the way it was",
            "how they were",
            "the way they were",
            "where it was",
            "where they were",
            "to how it was",
        ]);
        return Some("put the windows back".into());
    }
    None
}

fn one(p: &mut P) -> Option<String> {
    for f in [take, focus, place, state, close, launch, scroll, arrange, undo] {
        let mut q = p.clone();
        if let Some(c) = f(&mut q)
            && q.done()
        {
            p.i = q.i;
            return Some(c);
        }
    }
    None
}

/// Grammar wording for the whole of `words`, or None when any word is left over.
pub fn frame(words: &[&str], apps: &[String]) -> Option<String> {
    let mut p = P {
        w: words,
        i: 0,
        apps,
        subst: None,
    };
    one(&mut p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(s: &str) -> Option<String> {
        let w: Vec<&str> = s.split(' ').collect();
        frame(strip_frames(&w), &[])
    }

    #[test]
    fn frames() {
        assert_eq!(
            f("shove this over to the left half").as_deref(),
            Some("snap this window to the left")
        );
        assert_eq!(f("can you get rid of this window for me").as_deref(), Some("close this window"));
        assert_eq!(
            f("take this window and put it on the right side").as_deref(),
            Some("snap this window to the right")
        );
        assert_eq!(f("make chrome full screen").as_deref(), Some("maximize chrome"));
        assert_eq!(f("move this file to the left"), None);
        assert_eq!(f("put this on top"), None);
        assert_eq!(f("close this window after the download finishes"), None);
        assert_eq!(f("hop over to spotify").as_deref(), Some("switch to spotify"));
        assert_eq!(f("scroll down a tad").as_deref(), Some("scroll down a little"));
    }
}
