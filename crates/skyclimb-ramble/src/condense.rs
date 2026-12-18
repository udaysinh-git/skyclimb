//! A short instruction for the model, built only from the speaker's own words.
//!
//! Filler and resolved repairs are gone, request framing ("can you please",
//! "for me", "thanks") is dropped and references such as "this" or "over here"
//! are tied to a context slot. Nothing is added or reworded. When a repair
//! was not certain, the original words are kept.

use crate::canon::strip_frames;
use crate::predict::Target;
use crate::repair::Cleaned;
use crate::text;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Condensed {
    pub instruction: String,
    pub original: String,
    pub refs: Vec<Ref>,
    /// The instruction is the original words because a repair was unsure.
    pub kept_original: bool,
    /// Repairs changed the meaning: send the original along so the model can check.
    pub repaired: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Ref {
    pub phrase: String,
    pub binds: Target,
}

const REFS: &[(&str, Target)] = &[
    ("this one here", Target::Pointer),
    ("over here", Target::Pointer),
    ("right here", Target::Pointer),
    ("over there", Target::Pointer),
    ("that one", Target::Pointer),
    ("this button", Target::Pointer),
    ("that button", Target::Pointer),
    ("this link", Target::Pointer),
    ("that link", Target::Pointer),
    ("this icon", Target::Pointer),
    ("this thing", Target::Pointer),
    ("that thing", Target::Pointer),
    ("here", Target::Pointer),
    ("this text", Target::Selection),
    ("the selection", Target::Selection),
    ("the selected text", Target::Selection),
    ("what i selected", Target::Selection),
    ("what i highlighted", Target::Selection),
    ("this paragraph", Target::Selection),
    ("this sentence", Target::Selection),
    ("this window", Target::Focused),
    ("this app", Target::Focused),
    ("this tab", Target::Focused),
    ("this page", Target::Focused),
    ("this document", Target::Focused),
    ("this file", Target::Focused),
    ("this email", Target::Focused),
    ("this", Target::Focused),
    ("it", Target::Focused),
];

const HEDGES: &[&str] = &["just", "quickly", "maybe", "kind of", "sort of", "real quick"];

pub fn condense(raw: &str, cl: &Cleaned) -> Condensed {
    let original = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if cl.uncertain || cl.cancelled || cl.open_repair {
        return Condensed {
            instruction: original.clone(),
            original,
            refs: vec![],
            kept_original: true,
            repaired: false,
        };
    }
    let words: Vec<&str> = cl.toks.iter().map(|t| t.w.as_str()).collect();
    let core = strip_frames(&words);
    let mut kept: Vec<&str> = Vec::with_capacity(core.len());
    let mut i = 0;
    while i < core.len() {
        if let Some((_, n)) = text::longest_words(core, i, HEDGES)
            && (i == 0 || kept.last().is_some_and(|w| matches!(*w, "and" | "then")))
        {
            i += n;
            continue;
        }
        kept.push(core[i]);
        i += 1;
    }
    let mut refs = Vec::new();
    // Name each distinct reference once; an app named outright needs no slot.
    let mut i = 0;
    while i < kept.len() {
        if let Some((_, n)) = text::longest_words(&kept, i, text::apps()) {
            i += n;
            continue;
        }
        let hit = REFS
            .iter()
            .filter_map(|(p, t)| text::words_at(&kept, i, p).map(|n| (n, *p, t)))
            .max_by_key(|(n, _, _)| *n);
        if let Some((n, p, t)) = hit {
            if !refs.iter().any(|r: &Ref| r.phrase == p) {
                refs.push(Ref {
                    phrase: p.to_string(),
                    binds: t.clone(),
                });
            }
            i += n;
        } else {
            i += 1;
        }
    }
    let instruction = if kept.is_empty() { original.clone() } else { kept.join(" ") };
    Condensed {
        instruction,
        original,
        refs,
        kept_original: false,
        repaired: !cl.repairs.is_empty(),
    }
}

impl Condensed {
    /// The text to send as the model turn. The original goes along only when a
    /// repair changed the words, so the model can check the reading.
    pub fn prompt(&self) -> String {
        let mut s = self.instruction.clone();
        let refs: Vec<String> = self
            .refs
            .iter()
            .map(|r| {
                let slot = match &r.binds {
                    Target::Pointer => "pointer",
                    Target::Focused => "focused",
                    Target::Selection => "selection",
                    Target::App(a) => a.as_str(),
                };
                format!("{}={slot}", r.phrase)
            })
            .collect();
        if !refs.is_empty() {
            s.push_str(&format!(" [{}]", refs.join(", ")));
        }
        if self.repaired && !self.kept_original {
            s.push_str(&format!("\n(heard: \"{}\")", self.original));
        }
        s
    }
}
