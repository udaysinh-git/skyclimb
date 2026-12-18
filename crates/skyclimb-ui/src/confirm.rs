//! The inline confirm row's code (spec 13.3): three random digits shown on screen, which the
//! user types or speaks back before a change that loosens safety takes effect.
//!
//! The window is excluded from screen capture, so neither the agent nor a recording can read
//! the code. A code lasts two minutes and three wrong tries; then a new one is shown.

use std::time::{Duration, Instant};

pub const LIFETIME: Duration = Duration::from_secs(120);
pub const TRIES: u8 = 3;

#[derive(Debug, Clone)]
pub struct Code {
    digits: [u8; 3],
    made: Instant,
    wrong: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Confirmed,
    /// Wrong digits; tries remain with the same code.
    Wrong,
    /// Wrong too often or too old: a new code is now shown.
    NewCode,
}

impl Code {
    /// A code from `random` (any u32 source; the window uses the system generator).
    pub fn new(random: u32, now: Instant) -> Code {
        let n = random % 1000;
        Code {
            digits: [(n / 100) as u8, (n / 10 % 10) as u8, (n % 10) as u8],
            made: now,
            wrong: 0,
        }
    }

    /// "4 7 2", as shown and as it would be said.
    pub fn spaced(&self) -> String {
        self.digits.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(" ")
    }

    pub fn expired(&self, now: Instant) -> bool {
        now.duration_since(self.made) >= LIFETIME
    }

    /// Checks three digits. `fresh` is called for a new random number when the code must change.
    pub fn check(&mut self, typed: &str, now: Instant, fresh: impl FnOnce() -> u32) -> Verdict {
        let ok = typed.len() == 3 && typed.bytes().zip(self.digits).all(|(c, d)| c == b'0' + d);
        if self.expired(now) {
            *self = Code::new(fresh(), now);
            return Verdict::NewCode;
        }
        if ok {
            return Verdict::Confirmed;
        }
        self.wrong += 1;
        if self.wrong >= TRIES {
            *self = Code::new(fresh(), now);
            return Verdict::NewCode;
        }
        Verdict::Wrong
    }
}

/// Digits from a spoken phrase: "confirm four seven two", "4 7 2", "472". Other words are
/// ignored except that a phrase with any word that is neither a digit nor "confirm" gives None,
/// so "don't confirm 472" never counts.
pub fn spoken_digits(phrase: &str) -> Option<String> {
    let mut out = String::new();
    for w in phrase
        .split(|c: char| c.is_whitespace() || c == ',' || c == '.' || c == '-')
        .filter(|w| !w.is_empty())
    {
        let w = w.to_ascii_lowercase();
        let d = match w.as_str() {
            "confirm" if out.is_empty() => continue,
            "zero" | "oh" | "o" => "0",
            "one" => "1",
            "two" | "to" | "too" => "2",
            "three" => "3",
            "four" | "for" => "4",
            "five" => "5",
            "six" => "6",
            "seven" => "7",
            "eight" => "8",
            "nine" => "9",
            x if x.chars().all(|c| c.is_ascii_digit()) => {
                out.push_str(x);
                continue;
            }
            _ => return None,
        };
        out.push_str(d);
    }
    (out.len() == 3).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_code_confirms() {
        let t = Instant::now();
        let mut c = Code::new(472, t);
        assert_eq!(c.spaced(), "4 7 2");
        assert_eq!(c.check("472", t, || 0), Verdict::Confirmed);
    }

    #[test]
    fn leading_zeros_are_kept() {
        let t = Instant::now();
        let mut c = Code::new(7, t);
        assert_eq!(c.spaced(), "0 0 7");
        assert_eq!(c.check("7", t, || 0), Verdict::Wrong);
        assert_eq!(c.check("007", t, || 0), Verdict::Confirmed);
    }

    #[test]
    fn three_wrong_tries_change_the_code() {
        let t = Instant::now();
        let mut c = Code::new(472, t);
        assert_eq!(c.check("471", t, || 0), Verdict::Wrong);
        assert_eq!(c.check("000", t, || 0), Verdict::Wrong);
        assert_eq!(c.check("123", t, || 815), Verdict::NewCode);
        assert_eq!(c.spaced(), "8 1 5");
        // The old code no longer works.
        assert_eq!(c.check("472", t, || 0), Verdict::Wrong);
        assert_eq!(c.check("815", t, || 0), Verdict::Confirmed);
    }

    #[test]
    fn old_codes_expire_even_when_right() {
        let t = Instant::now();
        let mut c = Code::new(472, t);
        assert_eq!(c.check("472", t + LIFETIME, || 99), Verdict::NewCode);
        assert_eq!(c.spaced(), "0 9 9");
    }

    #[test]
    fn spoken_codes() {
        assert_eq!(spoken_digits("confirm four seven two").as_deref(), Some("472"));
        assert_eq!(spoken_digits("Confirm 4 7 2.").as_deref(), Some("472"));
        assert_eq!(spoken_digits("oh oh seven").as_deref(), Some("007"));
        assert_eq!(spoken_digits("472").as_deref(), Some("472"));
        assert_eq!(spoken_digits("don't confirm 472"), None);
        assert_eq!(spoken_digits("confirm four seven"), None);
        assert_eq!(spoken_digits("4 7 2 confirm"), None);
    }
}
