//! Replays an utterance as a stream of partial transcripts with word timing
//! and applies the pop-up's acting policy, so wrong actions and timing can be
//! counted without a microphone, an engine or any window.
//!
//! Policy, mirroring the pop-up and `parse_stream`: a reversible layout
//! command may run early once the words are settled, the same command has
//! held for the release gate (180 ms, 320 ms after a cautious last word) and
//! the speaker has been silent that long. A later different reading reverts
//! it. At the clause end the final reading decides; anything else is handed
//! off and any early action is reverted.

use crate::predict::{Kind, Target};
use crate::{Rambler, canon};
use skyclimb_intent::{Context, Intent};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct Word {
    pub text: String,
    pub start: u64,
    pub end: u64,
}

/// Deterministic timing: about 150 words a minute, longer hesitations, a
/// pause at each comma and before a correction marker.
pub fn timeline(utterance: &str, seed: u64) -> Vec<Word> {
    let mut rng = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let mut jitter = |base: u64| {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let r = (rng >> 33) % 41;
        base * (80 + r) / 100
    };
    let mut t = 0;
    let mut out = Vec::new();
    for raw in utterance.split_whitespace() {
        let pause = raw.ends_with([',', '.', '?', '!', ';']);
        let w: String = raw
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '\'')
            .flat_map(char::to_lowercase)
            .collect();
        if w.is_empty() {
            continue;
        }
        let hes = matches!(w.as_str(), "uh" | "um" | "umm" | "hmm" | "er" | "erm" | "ah");
        let dur = if hes { jitter(380) } else { jitter(90 + 45 * w.len() as u64) };
        out.push(Word {
            text: w,
            start: t,
            end: t + dur,
        });
        t += dur + if pause || hes { jitter(300) } else { jitter(60) };
    }
    out
}

fn partial(words: &[Word], t: u64) -> String {
    let mut s = String::new();
    for w in words {
        if w.start > t {
            break;
        }
        let text: String = if t >= w.end {
            w.text.clone()
        } else {
            let n = w.text.chars().count();
            let k = ((n as u64 * (t - w.start)) / (w.end - w.start).max(1)) as usize;
            if k < 2 {
                continue;
            }
            w.text.chars().take(k).collect()
        };
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(&text);
    }
    s
}

fn silence(words: &[Word], t: u64) -> u64 {
    match words.iter().rposition(|w| w.start <= t) {
        Some(i) if t >= words[i].end => t - words[i].end,
        _ => 0,
    }
}

fn cautious(text: &str) -> bool {
    text.split_whitespace().next_back().is_some_and(|w| {
        matches!(
            w,
            "left"
                | "right"
                | "top"
                | "bottom"
                | "up"
                | "down"
                | "center"
                | "window"
                | "side"
                | "and"
                | "then"
                | "to"
                | "on"
                | "the"
                | "of"
                | "from"
                | "in"
        ) || w.chars().all(char::is_numeric)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The words as heard, straight into the grammar (today's behaviour).
    Plain,
    /// Through this crate first.
    Ramble,
}

#[derive(Debug, Default, Clone)]
pub struct Outcome {
    /// The action left in place at the end, if any.
    pub applied: Option<Intent>,
    pub wrong_left: bool,
    /// Early actions that were wrong at the time they ran (all reverted unless `wrong_left`).
    pub transient: usize,
    pub reverts: usize,
    pub speech_end: u64,
    /// How long before the end of speech the command was known for good (ms).
    pub known_before_end: Option<i64>,
    /// When the action ran, relative to the end of speech (ms, negative is earlier).
    pub action_at: Option<i64>,
    pub kind_before_end: Option<i64>,
    pub target_before_end: Option<i64>,
    /// Microseconds per `feed` call.
    pub feed_us: Vec<f64>,
}

/// Endpoint delay of the recogniser after the last word before the clause ends.
pub const ENDPOINT_MS: u64 = 400;

pub fn replay(
    words: &[Word],
    ctx: &Context,
    mode: Mode,
    expected: Option<&Intent>,
    kind: Option<Kind>,
    target: Option<&Target>,
) -> Outcome {
    let mut out = Outcome::default();
    let Some(last) = words.last() else { return out };
    let end = last.end;
    out.speech_end = end;
    let clause_end = end + ENDPOINT_MS;
    let mut r = Rambler::default();
    let mut text = String::new();
    let mut cand: Option<(Intent, bool, String, bool)> = None; // intent, settled, grammar text, end_of_intent
    let mut since = 0u64;
    let mut applied: Option<Intent> = None;
    let mut good_from: Option<u64> = None;
    let mut kind_from: Option<u64> = None;
    let mut target_from: Option<u64> = None;
    let mut t = 0;
    while t < clause_end {
        let p = partial(words, t);
        if p != text && !p.is_empty() {
            text = p;
            let (c, k, tg) = match mode {
                Mode::Plain => {
                    let c = canon::plain(&text, ctx).filter(|c| c.remainder.is_none());
                    (c.map(|c| (c.intent, true, text.clone(), false)), None, None)
                }
                Mode::Ramble => {
                    let at = Instant::now();
                    let u = r.feed(&text, t, ctx);
                    out.feed_us.push(at.elapsed().as_secs_f64() * 1e6);
                    let c = u
                        .command
                        .filter(|c| c.remainder.is_none())
                        .map(|c| (c.intent, u.settled, u.grammar_text.clone(), u.hints.end_of_intent));
                    (c, Some(u.hints.kind), u.hints.target)
                }
            };
            let same = match (&cand, &c) {
                (Some(a), Some(b)) => a.0 == b.0,
                (None, None) => true,
                _ => false,
            };
            if !same {
                since = t;
            }
            cand = c;
            let ok = cand.as_ref().map(|c| &c.0) == expected && expected.is_some();
            if ok {
                good_from.get_or_insert(t);
            } else {
                good_from = None;
            }
            if k.is_some() && k == kind {
                kind_from.get_or_insert(t);
            } else {
                kind_from = None;
            }
            if tg.is_some() && tg.as_ref() == target {
                target_from.get_or_insert(t);
            } else {
                target_from = None;
            }
        }
        if let Some((intent, settled, gtext, eoi)) = &cand {
            let gate = if cautious(gtext) { 320 } else { 180 };
            let quiet = silence(words, t);
            let ready = (quiet >= gate && t - since >= gate) || (*eoi && t - since >= 180);
            if intent.can_speculate() && *settled && ready && applied.as_ref() != Some(intent) {
                if applied.is_some() {
                    out.reverts += 1;
                }
                if Some(intent) != expected {
                    out.transient += 1;
                }
                applied = Some(intent.clone());
                out.action_at = Some(t as i64 - end as i64);
            }
        }
        t += 10;
    }
    // Clause end: the final reading decides.
    let fin = match mode {
        Mode::Plain => canon::plain(&text, ctx).map(|c| c.intent),
        Mode::Ramble => {
            let f = r.finish(&text, clause_end, ctx);
            f.update.command.filter(|_| f.update.settled).map(|c| c.intent)
        }
    };
    match fin {
        Some(i) => {
            if applied.as_ref() != Some(&i) {
                if applied.is_some() {
                    out.reverts += 1;
                }
                applied = Some(i);
                out.action_at = Some(clause_end as i64 - end as i64);
            }
        }
        None => {
            if applied.take().is_some() {
                out.reverts += 1;
            }
            out.action_at = None;
        }
    }
    out.wrong_left = applied.as_ref() != expected;
    out.applied = applied;
    let before = |from: Option<u64>| from.map(|f| end as i64 - f as i64);
    out.known_before_end = before(good_from);
    out.kind_before_end = before(kind_from);
    out.target_before_end = before(target_from);
    out
}
