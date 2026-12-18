//! Understands the way people talk to skyclimb.
//!
//! People ramble, hesitate, restart and correct themselves. This crate sits
//! in front of `skyclimb-intent`: for every partial transcript it returns the
//! cleaned words, whether the speaker is still mid-correction, an instant
//! command when a free phrasing means one, early hints for the slow path, and
//! at the end a condensed request for the model. It never acts by itself and
//! never changes an intent's safety class.
//!
//! ```
//! use skyclimb_intent::Context;
//! use skyclimb_ramble::Rambler;
//! let ctx = Context::default();
//! let mut r = Rambler::default();
//! let u = r.feed("uh can you shove this over to the left, no wait, the right side", 1200, &ctx);
//! assert_eq!(u.grammar_text, "snap this window to the right");
//! ```
#![forbid(unsafe_code)]

pub mod canon;
pub mod condense;
pub mod embed;
pub mod predict;
pub mod repair;
pub mod replay;
pub mod text;

pub use canon::{Command, Via};
pub use condense::{Condensed, Ref};
pub use predict::{Hints, Kind, Prefetch, Target};
pub use repair::{Cleaned, Repair, RepairKind, clean, complete_alone};

use serde::Serialize;
use skyclimb_intent::Context;

#[derive(Debug, Clone, Serialize)]
pub struct Update {
    pub cleaned: Cleaned,
    /// No correction is open, the speaker is not hesitating and nothing was
    /// withdrawn or unsure. Downstream must not act on words that are not settled.
    pub settled: bool,
    /// The instant command these words mean so far. It is a reading, not
    /// permission: act on it only when `settled` (and then through the
    /// grammar's own stream gates and the engine's approval policy).
    pub command: Option<Command>,
    /// What to pass to `skyclimb_intent::parse_stream` in place of the raw
    /// hypothesis: the grammar wording of `command`, the raw words while not
    /// settled (so the grammar keeps holding), else the cleaned words.
    pub grammar_text: String,
    pub hints: Hints,
    /// When the current `command` first appeared, in the caller's clock.
    pub command_since_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Final {
    pub update: Update,
    pub condensed: Condensed,
}

/// One utterance at a time. Feed every replacement hypothesis; `finish` with
/// the final text; `reset` between utterances.
#[derive(Debug, Default)]
pub struct Rambler {
    since: Option<(String, u64)>,
}

impl Rambler {
    pub fn reset(&mut self) {
        self.since = None;
    }

    pub fn feed(&mut self, partial: &str, now_ms: u64, ctx: &Context) -> Update {
        self.step(partial, now_ms, ctx, false)
    }

    fn step(&mut self, partial: &str, now_ms: u64, ctx: &Context, last: bool) -> Update {
        let apps: Vec<String> = ctx.apps.iter().chain(&ctx.titles).cloned().collect();
        let mut cl = repair::clean(partial, &apps);
        // Once the clause has ended, a trailing "uh" was only a hesitation.
        if last {
            cl.hesitating = false;
        }
        let readable = !cl.open_repair && !cl.uncertain && !cl.cancelled;
        let settled = readable && !cl.hesitating;
        let mut command = if readable { canon::matched(partial, &cl, ctx) } else { None };
        // While words are still arriving, a last token that can only be the
        // start of a closing word or a filler ("pl", "thank yo", "na") does
        // not hide a command that is already complete.
        let mut cut = partial;
        while command.is_none() && readable && !last {
            let Some(shorter) = trailing_cut(cut) else { break };
            cut = shorter;
            let c2 = repair::clean(cut, &apps);
            if !c2.open_repair && !c2.uncertain && !c2.cancelled {
                command = canon::matched(cut, &c2, ctx);
            }
        }
        let grammar_text = match &command {
            Some(_) if !settled => partial.trim().to_string(),
            Some(c) => c.canonical.clone(),
            None if !settled => partial.trim().to_string(),
            None => {
                if cl.sky {
                    format!("sky {}", cl.text)
                } else {
                    cl.text.clone()
                }
            }
        };
        let command_since_ms = match &command {
            Some(c) => {
                let key = format!("{:?}", c.intent);
                match &self.since {
                    Some((k, t)) if *k == key => Some(*t),
                    _ => {
                        self.since = Some((key, now_ms));
                        Some(now_ms)
                    }
                }
            }
            None => {
                self.since = None;
                None
            }
        };
        let hints = predict::predict(&cl, command.as_ref(), &apps);
        Update {
            cleaned: cl,
            settled,
            command,
            grammar_text,
            hints,
            command_since_ms,
        }
    }

    pub fn finish(&mut self, text: &str, now_ms: u64, ctx: &Context) -> Final {
        let update = self.step(text, now_ms, ctx, true);
        let condensed = condense::condense(text, &update.cleaned);
        self.reset();
        Final { update, condensed }
    }
}

/// Words a speaker trails off with. Their prefixes are what a recogniser shows
/// while one is half heard. Never "and" or "then": those continue a command.
const TRAIL: &[&str] = &[
    "please", "thanks", "thank", "you", "that's", "thats", "it", "na", "yaar", "for", "me", "okay", "ok", "yeah", "uh", "um", "umm", "hmm",
    "so", "now", "real", "quick", "quickly", "alright", "cool", "all",
];

fn trailing_cut(text: &str) -> Option<&str> {
    let t = text.trim_end();
    let (head, last) = t.rsplit_once(' ')?;
    let last = last.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').to_lowercase();
    if last.is_empty() || !TRAIL.iter().any(|w| w.starts_with(last.as_str())) {
        return None;
    }
    // Only a cut that leaves a whole word behind.
    Some(head.trim_end_matches(|c: char| !c.is_alphanumeric()))
}

/// One-shot helpers for typed input and tests.
pub fn understand(text: &str, ctx: &Context) -> Final {
    Rambler::default().finish(text, 0, ctx)
}
