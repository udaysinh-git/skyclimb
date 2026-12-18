//! Early hints from partial words: what kind of request this is, what it is
//! about, and whether the request is already complete while the speaker
//! trails off. Hints only ever allow read-only preparation; see `Prefetch`.

use crate::canon::{Command, strip_frames};
use crate::repair::Cleaned;
use crate::text;
use serde::Serialize;
use skyclimb_intent::Safety;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Kind {
    Unknown,
    /// An instant desktop command matched.
    Command,
    /// A skyclimb control phrase matched (stop, settings, modes).
    Control,
    Question,
    /// "how do I ...": the user wants to be shown, not to have it done.
    Guide,
    /// Words to be typed.
    Dictation,
    /// Anything else the model should do.
    Task,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Target {
    App(String),
    /// The focused window or its focused element.
    Focused,
    /// Whatever is under the pointer ("this one here", "that button").
    Pointer,
    /// The current text selection.
    Selection,
}

/// Preparation that is safe to do on a prediction. None of these change
/// what the user sees in their apps or send input to them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Prefetch {
    /// Read the accessibility snapshot of the window the target names.
    Snapshot(Target),
    /// Keep the model session warm (connection, cached prompt prefix).
    WarmModel,
    /// Draw attention feedback at the pointer. No click, no hover event.
    PointerAttention,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hints {
    pub kind: Kind,
    pub target: Option<Target>,
    /// The request is complete and the speaker is only closing it ("please",
    /// "thanks", "that's it"). The release gate may shorten; it is not skipped.
    pub end_of_intent: bool,
    pub prefetch: Vec<Prefetch>,
}

const GUIDE: &[&str] = &[
    "how do i",
    "how can i",
    "how to",
    "how would i",
    "how should i",
    "how does one",
    "show me how",
    "walk me through",
    "teach me",
    "guide me",
    "where do i",
    "where can i find",
    "where is the",
    "where's the",
    "what do i click",
    "which button",
    "help me find",
    "help me figure out",
    "i don't know how to",
    "i dont know how to",
];

const DICTATION: &[&str] = &[
    "type",
    "type out",
    "dictate",
    "take a note",
    "take a note saying",
    "note down",
    "jot down",
    "write down",
    "write that",
    "reply saying",
    "reply with",
    "say",
];

const QUESTION: &[&str] = &[
    "what",
    "what's",
    "whats",
    "who",
    "who's",
    "why",
    "when",
    "where",
    "which",
    "how",
    "whose",
    "is",
    "are",
    "does",
    "do",
    "did",
    "was",
    "were",
    "can i",
    "could i",
    "should i",
    "am i",
    "is there",
    "are there",
    "tell me",
    "explain",
    "any idea",
];

const TASK_START: &[&str] = &[
    "i want to",
    "i need to",
    "i'd like to",
    "i would like to",
    "let's",
    "lets",
    "help me",
];

fn kind(words: &[&str], cl: &Cleaned) -> Kind {
    // Questions and guides can begin with words the request frames strip.
    let lead = |list: &[&str]| text::longest_words(words, 0, list).is_some();
    if lead(GUIDE) {
        return Kind::Guide;
    }
    let s = strip_frames(words);
    if text::longest_words(s, 0, GUIDE).is_some() {
        return Kind::Guide;
    }
    if text::longest_words(s, 0, DICTATION).is_some() && s.len() >= 2 {
        return Kind::Dictation;
    }
    let negated = text::longest_words(words, 0, &["do not", "don't", "dont", "does not", "doesn't"]).is_some();
    if (lead(QUESTION) && !negated) || (cl.question && !s.is_empty() && !text::verb(s[0])) {
        // "can you open chrome" is a request; "can i open two windows" a question.
        return Kind::Question;
    }
    if s.is_empty() {
        return Kind::Unknown;
    }
    if text::verb(s[0]) || text::longest_words(words, 0, TASK_START).is_some() || s.len() >= 3 {
        return Kind::Task;
    }
    Kind::Unknown
}

const FOCUSED: &[&str] = &[
    "this window",
    "this app",
    "this tab",
    "this page",
    "this document",
    "this file",
    "this doc",
    "this sheet",
    "this spreadsheet",
    "the current window",
    "the current tab",
    "the current page",
    "this email",
    "this chat",
    "this",
    "it",
];
const POINTER: &[&str] = &[
    "over here",
    "right here",
    "here",
    "this one here",
    "that one",
    "that one there",
    "over there",
    "this button",
    "that button",
    "this link",
    "that link",
    "this icon",
    "that icon",
    "this thing",
    "that thing",
    "this field",
    "this box",
];
const SELECTION: &[&str] = &[
    "this text",
    "the selection",
    "the selected text",
    "what i selected",
    "what i've selected",
    "what i highlighted",
    "the highlighted text",
    "this paragraph",
    "this sentence",
    "this line",
    "the selected",
];

pub fn target(words: &[&str], apps: &[String]) -> Option<Target> {
    let extra: Vec<&str> = apps.iter().map(String::as_str).collect();
    let mut fallback = None;
    for i in 0..words.len() {
        if let Some((k, _)) = text::longest_words(words, i, text::apps()) {
            return Some(Target::App(text::apps()[k].to_string()));
        }
        if let Some((k, _)) = text::longest_words(words, i, &extra) {
            return Some(Target::App(extra[k].to_string()));
        }
        if fallback.is_none() {
            let sel = text::longest_words(words, i, SELECTION).map(|(_, n)| (n, Target::Selection));
            let ptr = text::longest_words(words, i, POINTER).map(|(_, n)| (n, Target::Pointer));
            let foc = text::longest_words(words, i, FOCUSED).map(|(_, n)| (n, Target::Focused));
            fallback = [sel, ptr, foc].into_iter().flatten().max_by_key(|(n, _)| *n).map(|(_, t)| t);
        }
    }
    fallback
}

pub fn predict(cl: &Cleaned, cmd: Option<&Command>, apps: &[String]) -> Hints {
    let words: Vec<&str> = cl.toks.iter().map(|t| t.w.as_str()).collect();
    let kind = match cmd {
        Some(c) if c.safety == Safety::Control => Kind::Control,
        Some(Command {
            intent: skyclimb_intent::Intent::Edit { .. },
            ..
        }) => Kind::Dictation,
        Some(_) => Kind::Command,
        None => kind(&words, cl),
    };
    // The target of a pending correction is not known yet.
    let target = if cl.open_repair { None } else { target(&words, apps) };
    let settled = !cl.open_repair && !cl.hesitating && !cl.uncertain && !cl.cancelled;
    let end_of_intent = settled && cl.closed && words.len() >= 2 && !matches!(kind, Kind::Dictation);
    let mut prefetch = Vec::new();
    if let Some(t) = &target {
        prefetch.push(Prefetch::Snapshot(t.clone()));
        if *t == Target::Pointer {
            prefetch.push(Prefetch::PointerAttention);
        }
    }
    if matches!(kind, Kind::Task | Kind::Question | Kind::Guide) || (cmd.is_none() && words.len() >= 3) {
        prefetch.push(Prefetch::WarmModel);
    }
    Hints {
        kind,
        target,
        end_of_intent,
        prefetch,
    }
}
