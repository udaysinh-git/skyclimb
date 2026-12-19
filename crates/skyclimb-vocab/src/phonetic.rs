//! A phonetic key tuned for names said in Indian English, and a weighted edit distance over it.
//!
//! Each word becomes a short string of phone classes: consonants as upper-case letters, vowels
//! as one of `A E I O U` (a run of vowel letters is one vowel). Spellings of one sound fold
//! together (`ph` = `f`, `ck` = `k`, `ng` = `n`, aspirated `bh dh gh jh kh th` = `b d g j k t`,
//! `v` = `w`). Sounds that Indian English speakers and the recogniser often swap stay apart but
//! cost little to exchange (`s`/`sh`, `ch`/`sh`, `j`/`z`, `g`/`j`, one vowel for another), and
//! the sounds a recogniser most often drops or adds (vowels, `h`, `y`) cost little to insert.

/// Most phones a key keeps; longer input is cut (names are short).
pub const MAX_PHONES: usize = 48;

pub fn is_vowel(p: u8) -> bool {
    matches!(p, b'A' | b'E' | b'I' | b'O' | b'U')
}

fn vowel_letter(c: u8) -> bool {
    matches!(c, b'a' | b'e' | b'i' | b'o' | b'u')
}

/// The vowel a run of vowel letters sounds like (the run may end in a vowel `y` or a `w`).
fn vowel_of(run: &[u8]) -> u8 {
    let two = |a: u8, b: u8| run.len() >= 2 && run[0] == a && run[1] == b;
    match run[0] {
        b'a' if two(b'a', b'i') || two(b'a', b'y') || two(b'a', b'e') => b'E',
        b'a' if two(b'a', b'u') || two(b'a', b'w') => b'O',
        b'a' => b'A',
        b'e' if two(b'e', b'e') || two(b'e', b'a') || two(b'e', b'i') => b'I',
        b'e' if two(b'e', b'u') || two(b'e', b'w') => b'U',
        b'e' => b'E',
        b'i' => b'I',
        b'o' if two(b'o', b'o') || two(b'o', b'u') => b'U',
        b'o' => b'O',
        b'u' => b'U',
        _ => b'I', // a vowel `y`
    }
}

/// Appends the phones of one word (lower-case ASCII letters; anything else is skipped) to `out`.
/// Repeated phones collapse, also across a word boundary, so "jack kim" keys like "jackim".
pub fn encode(word: &[u8], out: &mut Vec<u8>) {
    let n = word.len();
    let at = |i: usize| -> u8 { if i < n { word[i] } else { 0 } };
    // A final silent e ("code", "skype"), not in short words ("the", "be").
    let end = if n > 3 && word[n - 1] == b'e' && !vowel_letter(word[n - 2]) && word[n - 2] != b'y' {
        n - 1
    } else {
        n
    };
    fn push(p: u8, out: &mut Vec<u8>) {
        if out.len() < MAX_PHONES && out.last() != Some(&p) {
            out.push(p);
        }
    }
    let mut i = 0;
    while i < end {
        let c = word[i];
        let nx = at(i + 1);
        // `y` is a consonant at the start of a syllable ("yash", "priya"), a vowel otherwise.
        let y_consonant = c == b'y' && i + 1 < end && vowel_letter(nx);
        if vowel_letter(c) || (c == b'y' && !y_consonant) {
            let mut j = i + 1;
            while j < end {
                let d = word[j];
                // A `y` or `w` closes the run unless a vowel follows it ("maya", "kawa").
                let glide = (d == b'y' || d == b'w') && !(j + 1 < end && vowel_letter(word[j + 1]));
                if vowel_letter(d) || glide {
                    j += 1;
                    if glide {
                        break;
                    }
                } else {
                    break;
                }
            }
            push(vowel_of(&word[i..j]), out);
            i = j;
            continue;
        }
        let mut step = 1;
        let p: Option<u8> = match c {
            // A final "mb" is one sound ("climb", "thumb").
            b'b' if i + 1 == end && i > 0 && word[i - 1] == b'm' => None,
            b'b' => {
                if nx == b'h' {
                    step = 2;
                }
                Some(b'B')
            }
            b'c' => match nx {
                b'h' if at(i + 2) == b'r' => {
                    step = 2;
                    Some(b'K')
                }
                b'h' => {
                    step = 2;
                    Some(b'C')
                }
                b'e' | b'i' | b'y' => Some(b'S'),
                b'k' | b'q' => {
                    step = 2;
                    Some(b'K')
                }
                _ => Some(b'K'),
            },
            b'd' => match nx {
                b'h' => {
                    step = 2;
                    Some(b'D')
                }
                b'g' if matches!(at(i + 2), b'e' | b'i' | b'y') => {
                    step = 2;
                    Some(b'J')
                }
                _ => Some(b'D'),
            },
            b'f' => Some(b'F'),
            b'g' => match nx {
                b'h' if i == 0 => {
                    step = 2;
                    Some(b'G')
                }
                // "night", "singh": a silent gh after a vowel or n.
                b'h' => {
                    step = 2;
                    None
                }
                b'e' | b'i' | b'y' => Some(b'J'),
                _ => Some(b'G'),
            },
            b'h' => {
                let prev_vowel = i > 0 && (vowel_letter(word[i - 1]) || word[i - 1] == b'y');
                let next_vowel = vowel_letter(nx) || (nx == b'y' && i + 1 < end);
                // Spoken at the start of a syllable; silent after a vowel ("shah", "sinh").
                (next_vowel && (i == 0 || prev_vowel)).then_some(b'H')
            }
            b'j' => {
                if nx == b'h' {
                    step = 2;
                }
                Some(b'J')
            }
            b'k' => match nx {
                b'n' if i == 0 => None,
                b'h' => {
                    step = 2;
                    Some(b'K')
                }
                _ => Some(b'K'),
            },
            b'l' => Some(b'L'),
            b'm' => Some(b'M'),
            b'n' => {
                if nx == b'g' && !vowel_letter(at(i + 2)) {
                    // "ng" and "ngh" are one nasal: "singh" = "sinh" = "sing".
                    step = if at(i + 2) == b'h' { 3 } else { 2 };
                }
                Some(b'N')
            }
            b'p' => {
                if nx == b'h' {
                    step = 2;
                    Some(b'F')
                } else {
                    Some(b'P')
                }
            }
            b'q' => Some(b'K'),
            b'r' => Some(b'R'),
            b's' => match nx {
                b'h' => {
                    step = 2;
                    Some(b'X')
                }
                b'c' if at(i + 2) == b'h' => {
                    step = 3;
                    Some(b'X')
                }
                _ => Some(b'S'),
            },
            b't' => match nx {
                b'h' => {
                    step = 2;
                    Some(b'T')
                }
                b'c' if at(i + 2) == b'h' => {
                    step = 3;
                    Some(b'C')
                }
                // "-tion", "-tial": the i is part of the sh sound.
                b'i' if i > 0 && matches!(at(i + 2), b'o' | b'a') => {
                    step = 2;
                    Some(b'X')
                }
                _ => Some(b'T'),
            },
            b'v' => Some(b'V'),
            b'w' => {
                if nx == b'h' {
                    step = 2;
                    Some(b'V')
                } else if vowel_letter(nx) || i == 0 {
                    Some(b'V')
                } else {
                    None
                }
            }
            b'x' => {
                if i == 0 {
                    Some(b'S')
                } else {
                    push(b'K', out);
                    Some(b'S')
                }
            }
            b'y' => Some(b'Y'),
            b'z' => Some(b'Z'),
            _ => None,
        };
        if let Some(p) = p {
            push(p, out);
        }
        i += step;
    }
}

/// The key of a whole phrase (words split on anything that is not a letter or digit; digits
/// read as number words).
pub fn key(phrase: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = Vec::new();
    for w in phrase.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()) {
        buf.clear();
        spoken_letters(w, &mut buf);
        for part in buf.split(|b| *b == b' ') {
            encode(part, &mut out);
        }
    }
    out
}

/// Lower-case letters of a word, with digits written out as number words separated by spaces
/// ("portfolio26" -> "portfolio twenty six").
pub fn spoken_letters(word: &str, out: &mut Vec<u8>) {
    let b = word.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_digit() {
            let mut j = i;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            out.push(b' ');
            number_words(&word[i..j], out);
            out.push(b' ');
            i = j;
            continue;
        }
        if c.is_ascii_alphabetic() {
            out.push(c.to_ascii_lowercase());
        }
        i += 1;
    }
}

const UNITS: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 10] = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];

fn number_words(digits: &str, out: &mut Vec<u8>) {
    let v: Option<usize> = (digits.len() <= 2 && !digits.starts_with('0'))
        .then(|| digits.parse().ok())
        .flatten();
    match v {
        Some(v) if v < 20 => out.extend_from_slice(UNITS[v].as_bytes()),
        Some(v) => {
            out.extend_from_slice(TENS[v / 10].as_bytes());
            if v % 10 != 0 {
                out.push(b' ');
                out.extend_from_slice(UNITS[v % 10].as_bytes());
            }
        }
        // Longer numbers are usually read digit by digit ("2024" is read either way; this is
        // only a key).
        None => {
            for (k, d) in digits.bytes().enumerate() {
                if k > 0 {
                    out.push(b' ');
                }
                out.extend_from_slice(UNITS[(d - b'0') as usize].as_bytes());
            }
        }
    }
}

/// Cost of hearing phone `b` where `a` was meant.
pub fn sub_cost(a: u8, b: u8) -> f32 {
    if a == b {
        return 0.0;
    }
    let (x, y) = if a < b { (a, b) } else { (b, a) };
    match (x, y) {
        _ if is_vowel(x) && is_vowel(y) => 0.25,
        (b'S', b'X') | (b'S', b'Z') => 0.3,
        (b'C', b'X') | (b'J', b'Z') | (b'G', b'J') | (b'C', b'J') => 0.4,
        (b'I', b'Y') | (b'U', b'V') => 0.35,
        (b'G', b'K') | (b'F', b'V') | (b'B', b'V') => 0.5,
        (b'D', b'T') | (b'B', b'P') | (b'F', b'P') | (b'M', b'N') | (b'L', b'R') => 0.6,
        (b'C', b'S') | (b'J', b'Y') | (b'K', b'X') => 0.7,
        _ => 1.0,
    }
}

/// Cost of the recogniser adding or dropping phone `p`.
pub fn indel_cost(p: u8) -> f32 {
    match p {
        _ if is_vowel(p) => 0.35,
        b'H' | b'Y' => 0.35,
        b'R' | b'V' => 0.7,
        _ => 1.0,
    }
}

/// Weighted edit distance between two keys. Stops early (returns a value above `limit`) when
/// no alignment can come in under `limit`. No allocation for keys up to `MAX_PHONES`.
pub fn distance(a: &[u8], b: &[u8], limit: f32) -> f32 {
    let (a, b) = (&a[..a.len().min(MAX_PHONES)], &b[..b.len().min(MAX_PHONES)]);
    let mut prev = [0f32; MAX_PHONES + 1];
    let mut cur = [0f32; MAX_PHONES + 1];
    for j in 1..=b.len() {
        prev[j] = prev[j - 1] + indel_cost(b[j - 1]);
    }
    for i in 1..=a.len() {
        cur[0] = prev[0] + indel_cost(a[i - 1]);
        let mut row_min = cur[0];
        for j in 1..=b.len() {
            let v = (prev[j - 1] + sub_cost(a[i - 1], b[j - 1]))
                .min(prev[j] + indel_cost(a[i - 1]))
                .min(cur[j - 1] + indel_cost(b[j - 1]));
            cur[j] = v;
            row_min = row_min.min(v);
        }
        if row_min > limit {
            return limit + 1.0;
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Plain Levenshtein distance over bytes, with an early exit above `limit`.
pub fn letter_distance(a: &[u8], b: &[u8], limit: usize) -> usize {
    const MAX: usize = 64;
    let (a, b) = (&a[..a.len().min(MAX)], &b[..b.len().min(MAX)]);
    let mut prev = [0usize; MAX + 1];
    let mut cur = [0usize; MAX + 1];
    for (j, p) in prev.iter_mut().enumerate().take(b.len() + 1) {
        *p = j;
    }
    for i in 1..=a.len() {
        cur[0] = i;
        let mut row_min = i;
        for j in 1..=b.len() {
            let v = (prev[j - 1] + usize::from(a[i - 1] != b[j - 1]))
                .min(prev[j] + 1)
                .min(cur[j - 1] + 1);
            cur[j] = v;
            row_min = row_min.min(v);
        }
        if row_min > limit {
            return limit + 1;
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(s: &str) -> String {
        String::from_utf8(key(s)).unwrap()
    }

    #[test]
    fn spellings_of_one_name_share_a_key() {
        assert_eq!(k("udaysinh"), k("uday singh"));
        assert_eq!(k("udaysin"), k("UdaySinh"));
        assert_eq!(k("Vikram"), k("wikram"));
        assert_eq!(k("Thakur"), k("takur"));
        assert_eq!(k("Dhruv"), k("druv"));
        assert_eq!(k("photo"), k("foto"));
        assert_eq!(k("knight"), k("nite"));
        assert_eq!(k("Bhavesh"), k("bavesh"));
        assert_eq!(k("jack kim"), k("jackim"));
        assert_eq!(k("Zeev"), k("zeeve"));
        assert_eq!(k("portfolio26"), k("portfolio twenty six"));
        assert_eq!(k("skyclimb"), k("skyclim"));
        assert_ne!(k("bomber"), k("bommer"));
        assert_ne!(k("today"), k("uday"));
    }

    #[test]
    fn keys_look_right() {
        assert_eq!(k("uday singh"), "UDESIN");
        assert_eq!(k("priya"), "PRIYA");
        assert_eq!(k("shreyas"), "XREYAS");
        assert_eq!(k("rahul"), "RAHUL");
        assert_eq!(k("chrome"), "KROM");
        assert_eq!(k("whatsapp"), "VATSAP");
        assert_eq!(k("action"), "AKXON");
    }

    #[test]
    fn indian_english_swaps_are_cheap() {
        assert!(distance(&key("shreya"), &key("sreya"), 9.0) <= 0.3);
        assert!(distance(&key("zoya"), &key("joya"), 9.0) <= 0.4);
        assert!(distance(&key("rahul"), &key("rahool"), 9.0) <= 0.01);
        assert!(distance(&key("you day sinh"), &key("udaysinh"), 9.0) <= 0.4);
        assert!(distance(&key("today sing"), &key("udaysinh"), 9.0) >= 1.0);
        assert!(distance(&key("kamal"), &key("camel"), 9.0) <= 0.3);
    }

    #[test]
    fn distance_exits_early() {
        assert!(distance(b"ABCDEFG", b"XYZ", 1.0) > 1.0);
        assert_eq!(letter_distance(b"kitten", b"sitting", 9), 3);
        assert!(letter_distance(b"aaaaaaaa", b"bbbbbbbb", 2) > 2);
    }
}
