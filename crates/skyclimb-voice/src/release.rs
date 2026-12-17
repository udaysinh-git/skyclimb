//! The release gate: decides when a recognised clause is sent to the agent.
//!
//! A clause from the recogniser already carries two of the three release signals (an acoustic
//! pause, a joining word or the recogniser's endpoint, plus how long its words had been stable).
//! The gate adds the third, a small deterministic completeness check, and the action classes:
//! - a clause ending in a dangling article, conjunction or preposition, or a bare verb that
//!   needs an object ("delete the", "open", "turn on") is held and merged with what follows;
//!   if nothing follows within `hold_max_ms` of silence it is sent as is;
//! - a consequential clause (delete, send, buy, ...) is never sent early: it waits for the end
//!   of the utterance (`consequential_pause_ms` of silence), and so does anything said after it.
//! - everything else (navigation, reading) is sent as soon as it is stable and complete.

use std::time::Instant;

use crate::listen::Cut;

#[derive(Clone, Copy, Debug)]
pub struct ReleaseOpts {
    /// Minimum time the shown words must have been unchanged when the clause was cut.
    pub stable_ms: f64,
    /// Silence that ends an utterance; consequential clauses wait for it.
    pub consequential_pause_ms: u64,
    /// Silence after which an incomplete clause is sent anyway.
    pub hold_max_ms: u64,
}

impl Default for ReleaseOpts {
    fn default() -> Self {
        Self {
            stable_ms: 250.0,
            consequential_pause_ms: 700,
            hold_max_ms: 1500,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    Incomplete,
    Consequential,
    /// Said after a consequential clause that is still waiting; order is kept.
    BehindConsequential,
    Unstable,
}

impl Hold {
    pub fn as_str(self) -> &'static str {
        match self {
            Hold::Incomplete => "incomplete",
            Hold::Consequential => "consequential",
            Hold::BehindConsequential => "behind_consequential",
            Hold::Unstable => "unstable",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Released {
    pub text: String,
    /// What cut the clause out of the transcript (kept for the log and tests).
    #[allow(dead_code)]
    pub cut: Cut,
    pub speech_end: Option<Instant>,
    /// Which signals released it, for the log ("pause+stable+complete", ...).
    pub signal: String,
    pub held: Option<Hold>,
    pub held_ms: Option<f64>,
}

#[derive(Debug)]
struct Pending {
    text: String,
    cut: Cut,
    speech_end: Option<Instant>,
    hold: Hold,
    since: Instant,
}

#[derive(Debug, Default)]
pub struct Gate {
    opts: ReleaseOpts,
    held: Vec<Pending>,
}

const DANGLING: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "then", "so", "to", "in", "into", "at", "for", "from", "with", "of", "by", "about", "onto",
    "under", "over", "as", "my", "your", "our", "their", "his", "her",
];
/// Verbs that are incomplete when they are the whole clause.
const NEEDS_OBJECT: &[&str] = &[
    "open", "type", "select", "search", "find", "go", "delete", "remove", "launch", "press", "set", "switch", "turn", "click", "write",
    "enter", "show", "start", "send", "move",
];
const CONSEQUENTIAL: &[&str] = &[
    "delete",
    "remove",
    "send",
    "submit",
    "buy",
    "pay",
    "purchase",
    "post",
    "uninstall",
    "format",
    "erase",
    "wipe",
    "publish",
    "order",
    "checkout",
    "transfer",
    "reset",
    "discard",
    "overwrite",
    "shutdown",
    "restart",
    "empty",
    "share",
    "upload",
    "reply",
    "forward",
    "trash",
    "unsubscribe",
    "install",
];
const CONSEQUENTIAL_PAIRS: &[&[&str]] = &[&["shut", "down"], &["log", "out"], &["sign", "out"], &["check", "out"]];

fn words(s: &str) -> Vec<String> {
    s.split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Why a clause looks unfinished, or None if it looks complete.
pub fn dangling(text: &str) -> Option<String> {
    let w = words(text);
    let last = w.last()?;
    if DANGLING.contains(&last.as_str()) {
        return Some(format!("ends with '{last}'"));
    }
    if w.len() == 1 && NEEDS_OBJECT.contains(&last.as_str()) {
        return Some(format!("'{last}' needs an object"));
    }
    if w.len() == 2 && matches!(w[0].as_str(), "turn" | "switch") && matches!(w[1].as_str(), "on" | "off") {
        return Some(format!("'{} {}' needs an object", w[0], w[1]));
    }
    None
}

pub fn is_consequential(text: &str) -> bool {
    let w = words(text);
    if w.iter().any(|x| CONSEQUENTIAL.contains(&x.as_str())) {
        return true;
    }
    CONSEQUENTIAL_PAIRS
        .iter()
        .any(|p| w.windows(p.len()).any(|win| win.iter().zip(p.iter()).all(|(a, b)| a == b)))
}

impl Gate {
    pub fn new(opts: ReleaseOpts) -> Self {
        Self { opts, held: Vec::new() }
    }

    pub fn has_held(&self) -> bool {
        !self.held.is_empty()
    }

    /// Drops everything held (stop / cancel).
    pub fn clear(&mut self) -> usize {
        let n = self.held.len();
        self.held.clear();
        n
    }

    /// Offers a clause. Returns what can be sent now, and the hold reason if it was held.
    pub fn offer(
        &mut self,
        text: String,
        cut: Cut,
        speech_end: Option<Instant>,
        stable_ms: Option<f64>,
        now: Instant,
    ) -> (Vec<Released>, Option<Hold>) {
        let mut text = text;
        // An incomplete clause waiting at the back is continued by this one.
        if let Some(p) = self.held.pop_if(|p| p.hold == Hold::Incomplete) {
            text = format!("{} {}", p.text, text);
        }
        let behind = self
            .held
            .iter()
            .any(|p| matches!(p.hold, Hold::Consequential | Hold::BehindConsequential));
        let hold = if dangling(&text).is_some() {
            Some(Hold::Incomplete)
        } else if is_consequential(&text) {
            Some(Hold::Consequential)
        } else if behind {
            Some(Hold::BehindConsequential)
        } else if cut != Cut::Joiner && stable_ms.is_some_and(|s| s < self.opts.stable_ms) {
            Some(Hold::Unstable)
        } else {
            None
        };
        match hold {
            None => {
                let mut signal = cut.as_str().to_string();
                if let Some(s) = stable_ms {
                    signal.push_str(&format!("+stable{}ms", s.round()));
                }
                signal.push_str("+complete");
                (
                    vec![Released {
                        text,
                        cut,
                        speech_end,
                        signal,
                        held: None,
                        held_ms: None,
                    }],
                    None,
                )
            }
            Some(h) => {
                self.held.push(Pending {
                    text,
                    cut,
                    speech_end,
                    hold: h,
                    since: now,
                });
                (Vec::new(), Some(h))
            }
        }
    }

    /// Called as audio arrives with the current silence length. Releases held clauses whose
    /// wait is over, in order.
    pub fn tick(&mut self, silence_ms: u64, speaking: bool, now: Instant) -> Vec<Released> {
        let mut out = Vec::new();
        if speaking {
            return out;
        }
        while let Some(p) = self.held.first() {
            let ready = match p.hold {
                Hold::Consequential | Hold::BehindConsequential => silence_ms >= self.opts.consequential_pause_ms,
                Hold::Incomplete => silence_ms >= self.opts.hold_max_ms,
                Hold::Unstable => silence_ms as f64 >= self.opts.stable_ms,
            };
            if !ready {
                break;
            }
            let p = self.held.remove(0);
            let signal = match p.hold {
                Hold::Consequential | Hold::BehindConsequential => format!("utterance_end{}ms", silence_ms),
                Hold::Incomplete => format!("hold_timeout{}ms", silence_ms),
                Hold::Unstable => format!("stable_after_pause{}ms", silence_ms),
            };
            out.push(Released {
                text: p.text,
                cut: p.cut,
                speech_end: p.speech_end,
                signal,
                held: Some(p.hold),
                held_ms: Some(now.saturating_duration_since(p.since).as_secs_f64() * 1000.0),
            });
        }
        out
    }

    /// Listening stopped or input ended: everything held goes now, in order.
    pub fn flush(&mut self, now: Instant) -> Vec<Released> {
        self.held
            .drain(..)
            .map(|p| Released {
                text: p.text,
                cut: p.cut,
                speech_end: p.speech_end,
                signal: "listen_stop".into(),
                held: Some(p.hold),
                held_ms: Some(now.saturating_duration_since(p.since).as_secs_f64() * 1000.0),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completeness() {
        for s in ["delete the", "open", "and then", "go to", "turn on", "type", "save it to my"] {
            assert!(dangling(s).is_some(), "{s}");
        }
        for s in [
            "open settings",
            "turn on dark mode",
            "turn it on",
            "close this window",
            "scroll down",
            "save",
        ] {
            assert!(dangling(s).is_none(), "{s}");
        }
    }

    #[test]
    fn consequential() {
        assert!(is_consequential("delete the old file"));
        assert!(is_consequential("send it"));
        assert!(is_consequential("shut down the pc"));
        assert!(!is_consequential("open settings"));
        assert!(!is_consequential("go to personalization"));
    }

    #[test]
    fn incomplete_merges_with_next() {
        let mut g = Gate::new(ReleaseOpts::default());
        let t = Instant::now();
        let (r, h) = g.offer("open".into(), Cut::Pause, None, Some(400.0), t);
        assert!(r.is_empty());
        assert_eq!(h, Some(Hold::Incomplete));
        let (r, _) = g.offer("settings".into(), Cut::Pause, None, Some(400.0), t);
        assert_eq!(r[0].text, "open settings");
    }

    #[test]
    fn consequential_waits_for_utterance_end_and_keeps_order() {
        let mut g = Gate::new(ReleaseOpts::default());
        let t = Instant::now();
        assert!(g.offer("delete the report".into(), Cut::Pause, None, Some(400.0), t).0.is_empty());
        assert!(g.offer("open notepad".into(), Cut::Pause, None, Some(400.0), t).0.is_empty());
        assert!(g.tick(400, false, t).is_empty());
        let r = g.tick(720, false, t);
        assert_eq!(
            r.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
            vec!["delete the report", "open notepad"]
        );
    }

    #[test]
    fn navigation_goes_at_once() {
        let mut g = Gate::new(ReleaseOpts::default());
        let (r, h) = g.offer("open settings".into(), Cut::Joiner, None, None, Instant::now());
        assert_eq!(r.len(), 1);
        assert!(h.is_none());
        assert_eq!(r[0].signal, "joiner+complete");
    }

    #[test]
    fn incomplete_times_out() {
        let mut g = Gate::new(ReleaseOpts::default());
        let t = Instant::now();
        g.offer("open the".into(), Cut::Pause, None, Some(400.0), t);
        assert!(g.tick(1000, false, t).is_empty());
        assert_eq!(g.tick(1600, false, t)[0].text, "open the");
    }
}
