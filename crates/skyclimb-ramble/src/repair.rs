//! Disfluency and self-repair resolution.
//!
//! Three passes over the words of one hypothesis: filler removal, repeat and
//! restart collapse, then repairs ("left, no wait, right"). A repair is
//! resolved only when the words after the marker line up with something
//! before it: a word of the same slot kind (direction, ordinal, number, app,
//! verb), or a restart of the same words. A strong marker with nothing to line
//! up with leaves the words untouched and sets `uncertain`.

use crate::text::{self, Class, Tok, at, class, function, longest};
use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Cleaned {
    /// The cleaned words. `pause` keeps where the speaker broke off.
    #[serde(skip)]
    pub toks: Vec<Tok>,
    pub text: String,
    pub repairs: Vec<Repair>,
    /// A strong correction marker was heard but could not be resolved.
    pub uncertain: bool,
    /// The words end inside a correction: a marker, or a marker plus only
    /// connecting words. Whatever comes next may replace earlier words.
    pub open_repair: bool,
    /// The words end with a hesitation ("uh", "hmm", "let me see").
    pub hesitating: bool,
    /// The words end with closing words ("please", "thanks", "that's it").
    pub closed: bool,
    /// The speaker took the whole request back ("never mind", "scratch that").
    pub cancelled: bool,
    pub question: bool,
    /// Leading "sky" address, kept apart so it never mixes with repairs.
    pub sky: bool,
    /// Filler and repeated words dropped.
    pub dropped: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Repair {
    pub kind: RepairKind,
    pub marker: String,
    pub removed: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum RepairKind {
    /// A slot replaced by one of the same kind: "left, no, right".
    Slot,
    /// The speaker began the same words again.
    Restart,
    /// A new command replaced the clause.
    Clause,
    /// "the right, not the left".
    Negation,
    /// Everything before was withdrawn: "never mind, minimize it".
    Withdraw,
}

const HESITATIONS: &[&str] = &[
    "uh",
    "uhh",
    "uhm",
    "um",
    "umm",
    "ummm",
    "hmm",
    "hmmm",
    "hm",
    "mm",
    "mmm",
    "er",
    "erm",
    "ah",
    "ahh",
    "eh",
    "aa",
    "aah",
    "let me see",
    "let me think",
    "let's see",
    "lets see",
    "what's it called",
    "whats it called",
    "what is it called",
    "how do you say",
];

/// Dropped wherever they occur.
const FILLERS: &[&str] = &[
    "basically",
    "literally",
    "yaar",
    "arre",
    "arey",
    "are yaar",
    "acha",
    "achha",
    "accha",
    "haan",
    "bhai",
    "toh",
    "na",
    "you know",
    "you know what",
    "i guess",
    "ek kaam karo",
    "please do one thing",
    "do one thing",
    "theek hai",
    "thik hai",
    "hai na",
    "you see",
    "or something",
    "or whatever",
];

/// Dropped at the start of a clause or after a pause, when more words follow.
const OPENERS: &[&str] = &[
    "so",
    "well",
    "okay",
    "ok",
    "alright",
    "all right",
    "right so",
    "yeah",
    "yes",
    "actually",
    "chalo",
    "dekho",
    "suno",
    "listen",
    "bas",
    "okay so",
    "ok so",
    "so yeah",
    "and so",
    "oh",
    "hey",
];

/// Dropped at the very end; they close the request.
const CLOSERS: &[&str] = &[
    "yeah",
    "okay",
    "ok",
    "that's it",
    "thats it",
    "that's all",
    "thats all",
    "alright",
    "cool",
    "right now",
];

/// Kept in the cleaned text, but they also close the request.
const POLITE_END: &[&str] = &["please", "thanks", "thank you", "thank you so much", "for me", "thanks a lot"];

/// Markers that announce a correction on their own.
const STRONG: &[&str] = &[
    "no wait",
    "wait no",
    "no no",
    "no no no",
    "nahi nahi",
    "nahi",
    "no sorry",
    "sorry",
    "sorry i mean",
    "i mean",
    "i meant",
    "no i mean",
    "or rather",
    "correction",
    "oh wait",
    "oops",
    "my bad",
    "not that",
    "actually no",
    "no actually",
    "actually make that",
    "actually make it",
    "no make that",
    "no make it",
    "wait wait",
    "hold on",
];

/// Markers that count only when what follows lines up with an earlier slot.
const WEAK: &[&str] = &["no", "actually", "wait", "matlab", "make that", "rather", "instead"];

/// Withdraw everything said so far.
const WITHDRAW: &[&str] = &["never mind", "nevermind", "forget it", "forget that", "scratch that", "cancel that"];

const NEGATE: &[&str] = &["not", "instead of", "rather than", "and not"];

/// Discourse words that may start an utterance before a strong marker could
/// have anything to repair ("sorry, can you...", "i mean, open...").
fn discourse(m: &str) -> bool {
    matches!(m, "sorry" | "i mean" | "actually" | "matlab" | "oh wait" | "my bad")
}

impl Cleaned {
    /// Something was taken back with "never mind", "forget it" or "cancel that", at the start or
    /// in the middle: only the words after it are left in `text`.
    pub fn withdrew(&self) -> bool {
        self.repairs.iter().any(|r| r.kind == RepairKind::Withdraw)
    }
}

/// Words left after a withdrawal count as a request only when they stand on their own: at least
/// two words, starting with a verb or a question word ("please" may come first). "the left one"
/// or "and then close it" are the tail of what was taken back and do nothing.
pub fn complete_alone(text: &str) -> bool {
    let (toks, _) = text::tokenize(text);
    let mut w: Vec<&str> = toks.iter().map(|t| t.w.as_str()).collect();
    if w.first() == Some(&"please") {
        w.remove(0);
    }
    const ASK: &[&str] = &[
        "what", "what's", "whats", "why", "how", "where", "where's", "which", "who", "when", "can", "could", "would", "will", "is", "are",
        "does", "do", "should", "tell", "show", "explain",
    ];
    w.len() >= 2 && (text::verb(w[0]) || ASK.contains(&w[0])) && !matches!(w[0], "and" | "then" | "also")
}

pub fn clean(text: &str, apps: &[String]) -> Cleaned {
    let (mut toks, question) = text::tokenize(text);
    let mut out = Cleaned {
        question,
        ..Default::default()
    };
    // The wake word stays outside every pass.
    if let Some(n) = ["hey sky", "ok sky", "okay sky", "sky"]
        .iter()
        .find(|p| at(&toks, 0, p))
        .map(|p| p.split(' ').count())
    {
        out.sky = true;
        toks.drain(..n);
    }
    let toks = fillers(toks, &mut out);
    let toks = repeats(toks, &mut out);
    let toks = repairs(toks, apps, &mut out);
    // A repair can leave a new repeat behind ("the the right").
    let toks = repeats(toks, &mut out);
    out.text = text::join(&toks);
    out.toks = toks;
    out
}

/// "can you like take this" drops "like"; "would you like", "looks like",
/// "the weather like today" and "do it like this" keep it.
fn like_is_filler(prev2: Option<&str>, prev: Option<&str>, next: Option<&str>) -> bool {
    match prev {
        None => true,
        Some("you") => matches!(prev2, Some("can" | "could" | "will")),
        Some(
            "i" | "we" | "they" | "would" | "i'd" | "we'd" | "you'd" | "don't" | "dont" | "didn't" | "look" | "looks" | "feel" | "feels"
            | "something" | "anything" | "nothing" | "just" | "much" | "more" | "less" | "what" | "seems" | "sounds" | "he" | "she" | "who"
            | "really",
        ) => false,
        Some("so" | "and" | "but" | "is" | "it's" | "its" | "was" | "um" | "uh") => true,
        _ => next.is_some_and(|n| {
            text::verb(n)
                || matches!(
                    n,
                    "the" | "a" | "an" | "it" | "on" | "in" | "to" | "over" | "just" | "really" | "maybe" | "totally" | "some"
                )
        }),
    }
}

fn fillers(toks: Vec<Tok>, out: &mut Cleaned) -> Vec<Tok> {
    let mut kept: Vec<Tok> = Vec::with_capacity(toks.len());
    let mut pause = false;
    let mut i = 0;
    let n = toks.len();
    while i < n {
        pause |= toks[i].pause;
        let start = kept.is_empty() || pause;
        if let Some((_, len)) = longest(&toks, i, HESITATIONS) {
            out.dropped += len;
            i += len;
            pause = true;
            if i == n {
                out.hesitating = true;
            }
            continue;
        }
        if let Some((k, len)) = longest(&toks, i, FILLERS) {
            out.dropped += len;
            i += len;
            pause = true;
            // "open chrome na", "close this yaar": tags that end a request.
            if i == n && !kept.is_empty() && matches!(FILLERS[k], "na" | "yaar" | "hai na") {
                out.closed = true;
            }
            continue;
        }
        if (at(&toks, i, "kind of") || at(&toks, i, "sort of"))
            && !matches!(
                kept.last().map(|t| t.w.as_str()),
                Some("what" | "which" | "this" | "that" | "some" | "any" | "the" | "a")
            )
            && toks.get(i + 2).is_some_and(|t| text::verb(&t.w))
        {
            out.dropped += 2;
            i += 2;
            continue;
        }
        if toks[i].w == "like" {
            let prev = kept.last().map(|t| t.w.as_str());
            let prev2 = kept.len().checked_sub(2).map(|k| kept[k].w.as_str());
            let next = toks.get(i + 1).map(|t| t.w.as_str());
            if next.is_some() && like_is_filler(prev2, prev, next) {
                out.dropped += 1;
                i += 1;
                pause = true;
                continue;
            }
        }
        if let Some((_, len)) = longest(&toks, i, CLOSERS)
            && i + len == n
            && !kept.is_empty()
        {
            out.dropped += len;
            out.closed = true;
            break;
        }
        // Mid-utterance, only openers that can never announce a correction.
        if start
            && let Some((k, len)) = longest(&toks, i, OPENERS)
            && i + len < n
            && (kept.is_empty() || !matches!(OPENERS[k], "actually" | "yes" | "yeah" | "oh" | "hey" | "alright" | "listen"))
        {
            out.dropped += len;
            i += len;
            pause = !kept.is_empty();
            continue;
        }
        let mut t = toks[i].clone();
        t.pause = pause && !kept.is_empty();
        pause = false;
        kept.push(t);
        i += 1;
    }
    if POLITE_END.iter().any(|p| {
        let k = p.split(' ').count();
        kept.len() > k && at(&kept, kept.len() - k, p)
    }) {
        out.closed = true;
    }
    kept
}

fn repeat_exempt(w: &str) -> bool {
    matches!(
        w,
        "stop" | "wait" | "cancel" | "bye" | "very" | "no" | "nahi" | "really" | "ha" | "go"
    ) || text::number(w)
}

fn repeats(mut toks: Vec<Tok>, out: &mut Cleaned) -> Vec<Tok> {
    // Immediate repeats: "put put this", "the the", "can you can you".
    let mut changed = true;
    while changed {
        changed = false;
        'outer: for n in (1..=4).rev() {
            if toks.len() < 2 * n {
                continue;
            }
            for i in 0..=toks.len() - 2 * n {
                let same = (0..n).all(|k| toks[i + k].w == toks[i + n + k].w);
                if same && !(n == 1 && repeat_exempt(&toks[i].w)) && !(n == 2 && at(&toks, i, "no no")) {
                    let pause = toks[i].pause;
                    toks.drain(i..i + n);
                    toks[i].pause = pause;
                    out.dropped += n;
                    changed = true;
                    break 'outer;
                }
            }
        }
    }
    // Restarts: "can you open the, can you open chrome". The abandoned part
    // must be short and end at a break or on a connecting word.
    let mut j = 1;
    while j < toks.len() {
        let mut done = false;
        for i in (j.saturating_sub(7)..j).rev() {
            let k = (0..toks.len() - j)
                .take_while(|&k| i + k < j && toks[i + k].w == toks[j + k].w)
                .count();
            // One repeated word is enough when it is a verb and the abandoned
            // part ends on a connecting word: "move the, move this to the right".
            let short_ok = k == 1 && text::verb(&toks[i].w) && function(&toks[j - 1].w);
            if (k < 2 && !short_ok) || j - i - k > 3 || j - i - k == 0 {
                continue;
            }
            let before = toks[j - 1].w.as_str();
            if matches!(before, "and" | "then" | "also") {
                continue;
            }
            if !(toks[j].pause || function(before)) {
                continue;
            }
            if toks[i..i + k].iter().all(|t| function(&t.w)) {
                continue;
            }
            let pause = toks[i].pause;
            out.repairs.push(Repair {
                kind: RepairKind::Restart,
                marker: String::new(),
                removed: text::join(&toks[i..j]),
            });
            out.dropped += j - i;
            toks.drain(i..j);
            toks[i].pause = pause;
            j = i + 1;
            done = true;
            break;
        }
        if !done {
            j += 1;
        }
    }
    toks
}

/// Index where the clause holding the end of `out` starts.
fn clause_start(out: &[Tok]) -> usize {
    out.iter()
        .rposition(|t| matches!(t.w.as_str(), "and" | "then"))
        .map_or(0, |p| p + 1)
}

/// Contiguous run of `c` ending at `a`, walked back to its first word.
fn run_start(out: &[Tok], mut a: usize, c: Class, apps: &[String]) -> usize {
    while a > 0 && class(&out[a - 1].w, apps) == c && c != Class::Verb {
        a -= 1;
    }
    a
}

fn run_end(toks: &[Tok], mut i: usize, c: Class, apps: &[String]) -> usize {
    while i < toks.len() && class(&toks[i].w, apps) == c {
        i += 1;
    }
    i
}

/// Last word of `out` with slot kind `c`, within reach of the correction.
fn anchor(out: &[Tok], c: Class, apps: &[String]) -> Option<usize> {
    let floor = out.len().saturating_sub(8);
    (floor..out.len()).rev().find(|&k| class(&out[k].w, apps) == c)
}

fn repairs(toks: Vec<Tok>, apps: &[String], cl: &mut Cleaned) -> Vec<Tok> {
    let mut out: Vec<Tok> = Vec::with_capacity(toks.len());
    let n = toks.len();
    let mut i = 0;
    while i < n {
        // Negation: "the right, not the left" keeps the slot already said.
        if let Some((_, len)) = longest(&toks, i, NEGATE)
            && let Some(last) = out.iter().rposition(|t| !function(&t.w))
        {
            let c = class(&out[last].w, apps);
            let mut h = i + len;
            while h < n && function(&toks[h].w) {
                h += 1;
            }
            if matches!(c, Class::Direction | Class::App | Class::Ordinal | Class::Number)
                && h < n
                && class(&toks[h].w, apps) == c
                && last + 3 >= out.len()
            {
                let end = run_end(&toks, h, c, apps);
                let end = if end < n && matches!(toks[end].w.as_str(), "one" | "side" | "half" | "window") {
                    end + 1
                } else {
                    end
                };
                cl.repairs.push(Repair {
                    kind: RepairKind::Negation,
                    marker: text::join(&toks[i..i + len]),
                    removed: text::join(&toks[i..end]),
                });
                i = end;
                continue;
            }
        }
        // Withdrawal of everything said so far.
        if let Some((_, len)) = longest(&toks, i, WITHDRAW) {
            let rest = i + len;
            if rest >= n {
                if !out.is_empty() {
                    cl.cancelled = true;
                }
                out.extend(toks[i..].iter().cloned());
                break;
            }
            // "never mind, close this": the marker goes too, and the caller treats the words after
            // it as a request only when they are complete on their own (see `tail_after_withdraw`).
            cl.repairs.push(Repair {
                kind: RepairKind::Withdraw,
                marker: text::join(&toks[i..rest]),
                removed: text::join(&out),
            });
            out.clear();
            i = rest;
            continue;
        }
        let strong = longest(&toks, i, STRONG);
        let weak = longest(&toks, i, WEAK);
        let (len, is_strong) = match (strong, weak) {
            (Some((_, a)), Some((_, b))) if b > a => (b, false),
            (Some((_, a)), _) => (a, true),
            (None, Some((_, b))) => (b, false),
            (None, None) => {
                out.push(toks[i].clone());
                i += 1;
                continue;
            }
        };
        // "make that" starts a command unless the speaker broke off before it.
        let is_strong = is_strong || (matches!(toks[i].w.as_str(), "make" | "rather") && toks[i].pause && !out.is_empty());
        // Gather a run of markers: "no wait, actually, make that".
        let mut e = i + len;
        while e < n {
            match longest(&toks, e, STRONG).or_else(|| longest(&toks, e, WEAK)) {
                Some((_, l)) => e += l,
                None => break,
            }
        }
        let marker = text::join(&toks[i..e]);
        if out.is_empty() {
            // Nothing to repair yet: a leading "sorry" or "i mean" is discourse.
            if discourse(&marker) && e < n {
                cl.dropped += e - i;
                i = e;
                continue;
            }
            out.extend(toks[i..e].iter().cloned());
            i = e;
            continue;
        }
        if e >= n {
            // The correction has not been said yet.
            cl.open_repair = true;
            out.extend(toks[i..e].iter().cloned());
            break;
        }
        let mut h = e;
        while h < n && function(&toks[h].w) {
            h += 1;
        }
        if h >= n {
            cl.open_repair = true;
            out.extend(toks[i..].iter().cloned());
            break;
        }
        let head = &toks[h].w;
        let c = class(head, apps);
        let lead = h - e;
        let mut start = None;
        let mut kind = RepairKind::Slot;
        if c != Class::Other
            && let Some(a) = anchor(&out, c, apps)
        {
            let a = run_start(&out, a, c, apps);
            // Line the repair's leading words up with the words before the anchor:
            // "on the left, no, the right" keeps "on"; "on the left, no, to the right"
            // replaces "on the" with "to the".
            let mut s = a;
            let mut l = if c == Class::Verb { 0 } else { lead };
            while l > 0 && s > 0 && out[s - 1].w == toks[e + l - 1].w {
                s -= 1;
                l -= 1;
            }
            if l > 0 {
                while s > 0
                    && matches!(
                        out[s - 1].w.as_str(),
                        "to" | "on" | "in" | "into" | "onto" | "at" | "over" | "the" | "a" | "an"
                    )
                {
                    s -= 1;
                }
            }
            start = Some(s);
        }
        if start.is_none() {
            let first = &toks[e].w;
            if (is_strong || !function(first))
                && let Some(r) = out.iter().rposition(|t| &t.w == first)
                && r + 8 >= out.len()
            {
                start = Some(r);
                kind = RepairKind::Restart;
            }
        }
        if start.is_none() && is_strong && text::verb(&toks[e].w) {
            start = Some(clause_start(&out));
            kind = RepairKind::Clause;
        }
        match start {
            Some(s) => {
                cl.repairs.push(Repair {
                    kind,
                    marker,
                    removed: text::join(&out[s..]),
                });
                out.truncate(s);
                i = e;
            }
            None => {
                if is_strong {
                    cl.uncertain = true;
                }
                out.extend(toks[i..e].iter().cloned());
                i = e;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: &str) -> String {
        clean(s, &[]).text
    }

    #[test]
    fn slot_repairs() {
        assert_eq!(
            c("uh so can you like take this window and, hmm, put it on the left, no wait, the right side"),
            "can you take this window and put it on the right side"
        );
        assert_eq!(c("close the second, sorry, third one"), "close the third one");
        assert_eq!(c("open chrome no wait firefox"), "open firefox");
        assert_eq!(c("put this on the left actually make that the right"), "put this on the right");
        assert_eq!(c("minimize, sorry, maximize this"), "maximize this");
        assert_eq!(c("put it on the right not the left"), "put it on the right");
    }

    #[test]
    fn keeps_ordinary_words() {
        assert_eq!(c("i actually enjoyed the movie"), "i actually enjoyed the movie");
        assert_eq!(c("do not close this window"), "do not close this window");
        assert_eq!(c("what do you like about this"), "what do you like about this");
        assert_eq!(c("there is no left panel"), "there is no left panel");
    }

    #[test]
    fn restarts_and_repeats() {
        assert_eq!(c("can you open the, can you open chrome"), "can you open chrome");
        assert_eq!(c("put put this on the the left"), "put this on the left");
        assert_eq!(
            c("move this to the left and move that to the right"),
            "move this to the left and move that to the right"
        );
    }

    #[test]
    fn open_and_closed() {
        assert!(clean("put it on the left no wait", &[]).open_repair);
        assert!(clean("put it on the left uh", &[]).hesitating);
        assert!(clean("put it on the left please", &[]).closed);
        assert!(clean("close chrome never mind", &[]).cancelled);
    }

    #[test]
    fn withdrawals_and_negations() {
        // V-4: a negation is never dropped, and nothing said before a withdrawal survives it.
        for s in [
            "don't close this",
            "do not close this window",
            "please don't send it",
            "no don't close this",
        ] {
            let cl = clean(s, &[]);
            assert!(
                cl.text.contains("don't") || cl.text.contains("do not"),
                "{s:?} lost its negation: {:?}",
                cl.text
            );
            assert!(!cl.withdrew() && !cl.cancelled, "{s:?}");
        }
        for s in [
            "close this, never mind",
            "close this never mind",
            "close chrome, cancel that",
            "put it on the left, no wait, never mind",
        ] {
            assert!(clean(s, &[]).cancelled, "{s:?} must be taken back");
        }
        let cl = clean("never mind, close this", &[]);
        assert!(cl.withdrew() && !cl.cancelled);
        assert_eq!(cl.text, "close this");
        assert!(complete_alone(&cl.text));
        let cl = clean("forget it, the left one", &[]);
        assert!(cl.withdrew());
        assert!(!complete_alone(&cl.text), "a fragment after a withdrawal is not a request");
        let cl = clean("open chrome and, uh, forget it, open firefox", &[]);
        assert_eq!(cl.text, "open firefox");
        assert!(complete_alone(&cl.text));
        let cl = clean("cancel that, and then close it", &[]);
        assert!(!complete_alone(&cl.text), "{:?}", cl.text);
        let cl = clean("never mind, don't close this", &[]);
        assert!(cl.text.starts_with("don't"), "{:?}", cl.text);
        assert_eq!(clean("never mind", &[]).text, "never mind");
    }
}
