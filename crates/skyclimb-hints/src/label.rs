//! Tag labels and reading them back from speech.
//!
//! Numbers (the default) count up from 1 in reading order, as Windows Voice Access and macOS Voice
//! Control do, but skip every number whose last two digits are 30, 40, 50, 60, 70, 80 or 90. Speech
//! recognisers confuse "thirteen" with "thirty", "fourteen" with "forty" and so on through "nineteen"
//! and "ninety"; the stress difference is small and often lost in a short command. With the -ty forms
//! never shown, a heard "30" can only have been "13", so it resolves to 13 and is reported as a
//! correction instead of clicking the wrong control. The cost is seven numbers per hundred.
//!
//! Letters (optional) use two-letter pairs read with the NATO alphabet ("alpha bravo"), like Vimium's
//! link hints but spoken. All labels in one set have the same length, so no label is the start of
//! another. I, L, O, Q and Z are left out: in a small tag they look like 1, 0 and 2, and Q and Z are
//! the NATO words recognisers miss most. Plain letter names are accepted too, but B, C, D, E, G, P, T
//! and V sound alike, so a pair heard that way is marked unsure.

use std::collections::HashSet;

/// How tags are labelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scheme {
    #[default]
    Numbers,
    Letters,
}

/// Letters used for letter labels, in assignment order.
pub const LETTERS: &[char] = &[
    'A', 'S', 'D', 'F', 'J', 'K', 'E', 'R', 'U', 'H', 'G', 'N', 'M', 'T', 'Y', 'W', 'P', 'C', 'V', 'B', 'X',
];

const NATO: &[(&str, char)] = &[
    ("alpha", 'A'),
    ("alfa", 'A'),
    ("bravo", 'B'),
    ("charlie", 'C'),
    ("delta", 'D'),
    ("echo", 'E'),
    ("foxtrot", 'F'),
    ("fox", 'F'),
    ("golf", 'G'),
    ("hotel", 'H'),
    ("juliet", 'J'),
    ("juliett", 'J'),
    ("kilo", 'K'),
    ("mike", 'M'),
    ("november", 'N'),
    ("papa", 'P'),
    ("romeo", 'R'),
    ("sierra", 'S'),
    ("tango", 'T'),
    ("uniform", 'U'),
    ("victor", 'V'),
    ("whiskey", 'W'),
    ("whisky", 'W'),
    ("xray", 'X'),
    ("x-ray", 'X'),
    ("yankee", 'Y'),
];

/// Letter names that recognisers mix up with each other ("bee", "dee", "tee", ...).
const RHYMING: &[char] = &['B', 'C', 'D', 'E', 'G', 'P', 'T', 'V'];

/// True for numbers shown as labels: 1 and up, without the -ty forms (x30 to x90).
pub fn number_ok(n: u32) -> bool {
    n >= 1 && !matches!(n % 100, 30 | 40 | 50 | 60 | 70 | 80 | 90)
}

/// The teen a heard -ty number most likely was: 30 -> 13, 190 -> 119. `None` for other numbers.
pub fn teen_for(n: u32) -> Option<u32> {
    let t = n % 100;
    matches!(t, 30 | 40 | 50 | 60 | 70 | 80 | 90).then(|| n - t + 10 + t / 10)
}

/// Hands out labels. Labels in `skip` (used earlier in the same hint session) are never given again,
/// so an old number can never point at a different control.
#[derive(Debug, Clone)]
pub struct Pool {
    scheme: Scheme,
    /// Letters: pairs (true) or single letters (false), fixed for the pool's life.
    pairs: bool,
    next: u32,
}

impl Pool {
    /// A pool for a set of about `count` labels. Letters use single letters while they suffice.
    pub fn new(scheme: Scheme, count: usize) -> Pool {
        Pool {
            scheme,
            pairs: count > LETTERS.len(),
            next: 0,
        }
    }

    /// The largest number of labels this pool can give, if bounded.
    pub fn capacity(&self) -> Option<usize> {
        match (self.scheme, self.pairs) {
            (Scheme::Numbers, _) => None,
            (Scheme::Letters, false) => Some(LETTERS.len()),
            (Scheme::Letters, true) => Some(LETTERS.len() * LETTERS.len()),
        }
    }

    /// The next label not in `skip`, or `None` when the pool is exhausted.
    pub fn take(&mut self, skip: &HashSet<String>) -> Option<String> {
        loop {
            let l = self.at(self.next)?;
            self.next += 1;
            if let Some(l) = l
                && !skip.contains(&l)
            {
                return Some(l);
            }
        }
    }

    /// Label number `i` of the sequence: `Some(None)` for a skipped slot, `None` past the end.
    fn at(&self, i: u32) -> Option<Option<String>> {
        match self.scheme {
            Scheme::Numbers => {
                let n = i + 1;
                Some(number_ok(n).then(|| n.to_string()))
            }
            Scheme::Letters => {
                let k = LETTERS.len() as u32;
                if !self.pairs {
                    return (i < k).then(|| Some(LETTERS[i as usize].to_string()));
                }
                if i >= k * k {
                    return None;
                }
                // The first letter changes fastest, so neighbours in reading order differ in the first
                // word spoken (AA, SA, DA, ...), which is the one the listener hears best.
                let (a, b) = (i % k, i / k);
                Some(Some(format!("{}{}", LETTERS[a as usize], LETTERS[b as usize])))
            }
        }
    }
}

/// `count` labels in order, skipping `skip`.
pub fn assign(scheme: Scheme, count: usize, skip: &HashSet<String>) -> Vec<String> {
    let mut p = Pool::new(scheme, count);
    (0..count).map_while(|_| p.take(skip)).collect()
}

/// What a spoken label turned into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heard {
    /// The label as written on the tag ("13", "AS").
    pub label: String,
    /// Another label it may have been (the teen for a heard -ty number).
    pub alt: Option<String>,
    /// Read from sounds that recognisers often confuse (plain letter names).
    pub unsure: bool,
}

fn word_digit(w: &str) -> Option<u32> {
    Some(match w {
        "zero" | "oh" | "o" => 0,
        "one" | "won" => 1,
        "two" | "to" | "too" => 2,
        "three" | "tree" => 3,
        "four" | "for" | "fore" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" | "ate" => 8,
        "nine" => 9,
        _ => return None,
    })
}

fn word_teen(w: &str) -> Option<u32> {
    Some(match w {
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "thirteen" => 13,
        "fourteen" => 14,
        "fifteen" => 15,
        "sixteen" => 16,
        "seventeen" => 17,
        "eighteen" => 18,
        "nineteen" => 19,
        _ => return None,
    })
}

fn word_tens(w: &str) -> Option<u32> {
    Some(match w {
        "twenty" => 20,
        "thirty" => 30,
        "forty" | "fourty" => 40,
        "fifty" => 50,
        "sixty" => 60,
        "seventy" => 70,
        "eighty" => 80,
        "ninety" => 90,
        _ => return None,
    })
}

/// Split "twenty-one", "21st", "#7" and "number 7" into plain lowercase words, without filler words.
fn words(s: &str) -> Vec<String> {
    let mut out = raw_words(s);
    out.retain(|w| !matches!(w.as_str(), "number" | "no" | "num" | "and" | "a" | "the" | "item" | "tag"));
    out
}

fn raw_words(s: &str) -> Vec<String> {
    let lower = s.to_lowercase();
    let mut out: Vec<String> = Vec::new();
    for w in lower.split(|c: char| !(c.is_alphanumeric() || c == '-')) {
        for part in w.split('-') {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            // "21st", "3rd": keep the digits.
            let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() && matches!(&p[digits.len()..], "" | "st" | "nd" | "rd" | "th") {
                out.push(digits);
            } else {
                out.push(p.to_string());
            }
        }
    }
    out
}

/// Read a spoken number: "12", "twelve", "one two", "twenty one", "a hundred and five", "one twenty
/// three". `None` when the words are not one number.
pub fn parse_number(s: &str) -> Option<u32> {
    let ws = words(s);
    if ws.is_empty() {
        return None;
    }
    if ws.len() == 1
        && let Ok(n) = ws[0].parse::<u32>()
    {
        return Some(n);
    }
    // All digits written out one by one ("one two" -> 12, "1 2" -> 12).
    let singles: Option<Vec<u32>> = ws
        .iter()
        .map(|w| {
            if w.len() == 1
                && let Some(d) = w.chars().next().and_then(|c| c.to_digit(10))
            {
                return Some(d);
            }
            word_digit(w)
        })
        .collect();
    if let Some(ds) = singles
        && ds.len() <= 4
    {
        return Some(ds.iter().fold(0, |a, d| a * 10 + d));
    }
    // Hundreds, tens and units.
    let mut total = 0u32;
    let mut cur = 0u32;
    let mut i = 0;
    let mut last_kind = 0u8; // 1 digit, 2 teen, 3 tens, 4 hundred
    while i < ws.len() {
        let w = ws[i].as_str();
        if w == "hundred" {
            cur = cur.max(1) * 100;
            last_kind = 4;
        } else if let Some(t) = word_tens(w) {
            if last_kind == 1 && cur < 10 {
                // "one twenty three" -> 123
                cur *= 100;
            }
            if last_kind == 3 || last_kind == 2 {
                return None;
            }
            cur += t;
            last_kind = 3;
        } else if let Some(t) = word_teen(w) {
            if last_kind == 1 && cur < 10 {
                cur *= 100;
            }
            if last_kind == 3 || last_kind == 2 {
                return None;
            }
            cur += t;
            last_kind = 2;
        } else if let Some(d) = word_digit(w).or_else(|| w.parse::<u32>().ok().filter(|&d| d < 10)) {
            if last_kind == 1 || last_kind == 2 {
                return None;
            }
            cur += d;
            last_kind = 1;
        } else if let Ok(n) = w.parse::<u32>() {
            if last_kind != 0 && last_kind != 4 {
                return None;
            }
            cur += n;
            last_kind = 3;
        } else {
            return None;
        }
        i += 1;
    }
    total += cur;
    (total > 0 || ws.iter().any(|w| w == "zero")).then_some(total)
}

/// Read a spoken letter label: NATO words ("alpha sierra"), letter names ("a s", "ay ess"), or the
/// letters written together ("AS").
pub fn parse_letters(s: &str) -> Option<(String, bool)> {
    let mut ws = raw_words(s);
    ws.retain(|w| !matches!(w.as_str(), "the" | "letter" | "letters" | "tag"));
    if ws.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut unsure = false;
    for w in &ws {
        if let Some((_, c)) = NATO.iter().find(|(n, _)| *n == w) {
            out.push(*c);
            continue;
        }
        let name = match w.as_str() {
            "ay" | "eh" => Some('A'),
            "bee" | "be" => Some('B'),
            "see" | "sea" | "cee" => Some('C'),
            "dee" => Some('D'),
            "ee" => Some('E'),
            "ef" | "eff" => Some('F'),
            "gee" => Some('G'),
            "aitch" | "haitch" => Some('H'),
            "jay" => Some('J'),
            "kay" => Some('K'),
            "em" => Some('M'),
            "en" => Some('N'),
            "pee" => Some('P'),
            "ar" | "are" => Some('R'),
            "es" | "ess" => Some('S'),
            "tee" | "tea" => Some('T'),
            "you" | "yu" => Some('U'),
            "vee" => Some('V'),
            "double" => None,
            "ex" => Some('X'),
            "why" | "wye" => Some('Y'),
            _ => None,
        };
        if let Some(c) = name {
            out.push(c);
            unsure |= RHYMING.contains(&c);
            continue;
        }
        if w.len() <= 2 && w.chars().all(|c| c.is_ascii_alphabetic()) {
            for c in w.chars() {
                let c = c.to_ascii_uppercase();
                out.push(c);
                unsure |= RHYMING.contains(&c);
            }
            continue;
        }
        return None;
    }
    (!out.is_empty() && out.len() <= 2).then_some((out, unsure))
}

/// Read a spoken label in `scheme`.
pub fn hear(s: &str, scheme: Scheme) -> Option<Heard> {
    match scheme {
        Scheme::Numbers => {
            let n = parse_number(s)?;
            Some(Heard {
                label: n.to_string(),
                alt: teen_for(n).map(|t| t.to_string()),
                unsure: false,
            })
        }
        Scheme::Letters => {
            let (label, unsure) = parse_letters(s)?;
            Some(Heard { label, alt: None, unsure })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_skip_the_ty_forms() {
        let l = assign(Scheme::Numbers, 40, &HashSet::new());
        assert_eq!(l.len(), 40);
        assert!(!l.contains(&"30".to_string()));
        assert_eq!(l[28], "29");
        assert_eq!(l[29], "31");
        assert_eq!(teen_for(30), Some(13));
        assert_eq!(teen_for(190), Some(119));
        assert_eq!(teen_for(31), None);
        assert!(!number_ok(0) && !number_ok(170) && number_ok(117));
    }

    #[test]
    fn letters_are_prefix_free() {
        let few = assign(Scheme::Letters, 5, &HashSet::new());
        assert!(few.iter().all(|l| l.len() == 1));
        let many = assign(Scheme::Letters, 300, &HashSet::new());
        assert_eq!(many.len(), 300);
        assert!(many.iter().all(|l| l.len() == 2));
        let set: HashSet<&String> = many.iter().collect();
        assert_eq!(set.len(), 300);
        assert!(many.iter().all(|l| !l.contains(['I', 'L', 'O', 'Q', 'Z'])));
        // Bounded: never more than 21 x 21.
        assert_eq!(assign(Scheme::Letters, 1000, &HashSet::new()).len(), 441);
    }

    #[test]
    fn spoken_numbers() {
        for (s, n) in [
            ("12", 12),
            ("twelve", 12),
            ("one two", 12),
            ("twenty one", 21),
            ("twenty-one", 21),
            ("number 7", 7),
            ("#7", 7),
            ("a hundred and five", 105),
            ("one hundred twenty three", 123),
            ("one twenty three", 123),
            ("to", 2),
            ("for", 4),
            ("ate", 8),
            ("3rd", 3),
            ("forty", 40),
            ("two hundred", 200),
        ] {
            assert_eq!(parse_number(s), Some(n), "{s}");
        }
        for s in ["", "save", "twenty thirty", "seven eight nine ten eleven", "one twelve thirteen"] {
            assert_eq!(parse_number(s), None, "{s}");
        }
        let h = hear("thirty", Scheme::Numbers).unwrap();
        assert_eq!((h.label.as_str(), h.alt.as_deref()), ("30", Some("13")));
    }

    #[test]
    fn spoken_letters() {
        assert_eq!(parse_letters("alpha sierra"), Some(("AS".into(), false)));
        assert_eq!(parse_letters("AS"), Some(("AS".into(), false)));
        assert_eq!(parse_letters("bee dee"), Some(("BD".into(), true)));
        assert_eq!(parse_letters("alpha bravo charlie"), None);
        assert_eq!(parse_letters("hello"), None);
    }
}
