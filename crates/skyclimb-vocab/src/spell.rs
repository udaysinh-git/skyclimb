//! Spelling by voice: "that's spelled U D A Y S I N H", "spell it capital U D A Y ...",
//! "Rahul is spelled R A H U L". Letters come as the recogniser writes them: single letters,
//! letter names ("you dee ay why"), NATO words ("uniform delta alpha"), "S as in Sierra",
//! "double L", "capital U", digits.

use super::lexicon::{closest_run, is_common, split_word};
use super::words::{Kind, Word, add_word, letters};

/// A parsed spelling command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpellCommand {
    /// The word as spelled ("UdaySinh").
    pub written: String,
    /// The words said before "is spelled", when given ("uday singh is spelled ...").
    pub target: Option<String>,
}

/// The result of applying a spelling to the last phrase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    /// The phrase with the misheard words replaced.
    pub text: String,
    /// The words that were replaced, as heard (store as a sounds-like form).
    pub heard: String,
}

const TRIGGERS: &[&str] = &[
    "that's spelled",
    "that is spelled",
    "thats spelled",
    "it's spelled",
    "it is spelled",
    "its spelled",
    "that's spelt",
    "it's spelt",
    "the spelling is",
    "spelling is",
    "spelled as",
    "spelt as",
    "spell it as",
    "spell it",
    "spell that",
    "spell this",
    "is spelled",
    "is spelt",
    "spelled",
    "spelt",
];

/// Reads a spelling command. None when the text is not one or the letters do not parse.
pub fn parse_command(text: &str) -> Option<SpellCommand> {
    let lower = text.to_lowercase().replace('\u{2019}', "'");
    // The earliest trigger; on the same position the longest.
    let mut hit: Option<(usize, usize)> = None;
    for t in TRIGGERS {
        let mut from = 0;
        while let Some(i) = lower[from..].find(t).map(|i| i + from) {
            let before_ok = i == 0 || !lower.as_bytes()[i - 1].is_ascii_alphanumeric();
            let after = i + t.len();
            let after_ok = after >= lower.len() || !lower.as_bytes()[after].is_ascii_alphanumeric();
            if before_ok && after_ok {
                if hit.is_none_or(|(hi, hl)| i < hi || (i == hi && t.len() > hl)) {
                    hit = Some((i, t.len()));
                }
                break;
            }
            from = i + 1;
        }
    }
    let (i, n) = hit?;
    let head = &text[..i];
    let mut rest = text[i + n..].trim_start_matches(|c: char| c.is_whitespace() || c == ':' || c == ',');
    for lead in ["as ", "like ", "with a ", "with "] {
        if rest.to_lowercase().starts_with(lead) {
            rest = &rest[lead.len()..];
        }
    }
    // "that's spelled wrong" is not a spelling: one everyday word after the trigger.
    let one: Vec<&str> = rest.split_whitespace().collect();
    if one.len() == 1 && is_common(&letters(one[0])) {
        return None;
    }
    let written = spelled(rest)?;
    // "uday singh is spelled ...": the words before name the target. Fillers do not.
    let head_words: Vec<&str> = head
        .split_whitespace()
        .filter(|w| {
            !matches!(
                letters(w).as_str(),
                "no" | "actually" | "and" | "so" | "okay" | "ok" | "um" | "uh" | "well" | "sorry" | "name" | "the" | "his" | "her" | "my"
            )
        })
        .collect();
    let target = (!head_words.is_empty() && head_words.len() <= 4).then(|| head_words.join(" "));
    Some(SpellCommand { written, target })
}

fn letter_name(t: &str) -> Option<char> {
    Some(match t {
        "a" | "ay" | "eh" | "aye" | "alpha" | "alfa" => 'a',
        "b" | "be" | "bee" | "bravo" => 'b',
        "c" | "see" | "sea" | "si" | "cee" | "charlie" => 'c',
        "d" | "dee" | "di" | "delta" => 'd',
        "e" | "ee" | "echo" => 'e',
        "f" | "ef" | "eff" | "foxtrot" => 'f',
        "g" | "gee" | "ji" | "jee" | "golf" => 'g',
        "h" | "aitch" | "haitch" | "etch" | "edge" | "age" | "hotel" => 'h',
        "i" | "eye" | "india" => 'i',
        "j" | "jay" | "juliet" | "juliett" => 'j',
        "k" | "kay" | "kilo" => 'k',
        "l" | "el" | "elle" | "ell" | "lima" => 'l',
        "m" | "em" | "mike" => 'm',
        "n" | "en" | "november" => 'n',
        "o" | "oh" | "owe" | "oscar" => 'o',
        "p" | "pee" | "pea" | "papa" => 'p',
        "q" | "queue" | "cue" | "cu" | "kyu" | "quebec" => 'q',
        "r" | "are" | "ar" | "aar" | "romeo" => 'r',
        "s" | "es" | "ess" | "sierra" => 's',
        "t" | "tee" | "tea" | "ti" | "tango" => 't',
        "u" | "you" | "yu" | "yoo" | "uniform" => 'u',
        "v" | "vee" | "vi" | "victor" => 'v',
        "w" | "dubya" | "doubleu" | "whiskey" | "whisky" => 'w',
        "x" | "ex" | "eks" | "xray" => 'x',
        "y" | "why" | "wye" | "wai" | "yankee" => 'y',
        "z" | "zed" | "zee" | "zulu" => 'z',
        "zero" => '0',
        "one" => '1',
        "two" => '2',
        "three" => '3',
        "four" => '4',
        "five" => '5',
        "six" => '6',
        "seven" => '7',
        "eight" => '8',
        "nine" => '9',
        _ if t.len() == 1 && t.as_bytes()[0].is_ascii_digit() => t.as_bytes()[0] as char,
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Any,
    Upper,
    Lower,
}

/// Letters spelled out ("u d a y s i n h", "you dee ay why", "capital U D A Y") as a word.
/// One run-on token is taken as it is ("UdaySinh"). Without case words the first letter is a
/// capital and the rest lower case. None when it does not read as spelling.
pub fn spelled(text: &str) -> Option<String> {
    let raw: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '-' | ';' | '!' | '?' | '"'))
        .filter(|w| !w.is_empty())
        .collect();
    if raw.is_empty() {
        return None;
    }
    if raw.len() == 1 {
        let t = raw[0].trim_matches(|c: char| !c.is_alphanumeric());
        if t.chars().count() >= 2 && t.chars().all(|c| c.is_ascii_alphanumeric()) && letter_name(&t.to_lowercase()).is_none() {
            // A whole word: as written, with a capital first letter when all lower case.
            if t.chars().all(|c| !c.is_ascii_uppercase()) {
                let mut c = t.chars();
                return c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str());
            }
            return Some(t.to_string());
        }
    }
    let toks: Vec<String> = raw.iter().map(|w| w.to_lowercase().replace('\'', "")).collect();
    let mut out: Vec<(char, Case)> = Vec::new();
    let mut case = Case::Any;
    let mut any_case_word = false;
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i].as_str();
        let next = toks.get(i + 1).map(String::as_str);
        match t {
            "capital" | "cap" | "caps" | "big" | "uppercase" => {
                case = Case::Upper;
                any_case_word = true;
                i += 1;
                continue;
            }
            "upper" | "lower" if next == Some("case") => {
                case = if t == "upper" { Case::Upper } else { Case::Lower };
                any_case_word = true;
                i += 2;
                continue;
            }
            "small" | "lowercase" => {
                case = Case::Lower;
                any_case_word = true;
                i += 1;
                continue;
            }
            "then" | "and" | "letter" | "the" => {
                // Fillers between letters; "and" may also be the letter n, read as filler only
                // when another letter follows.
                if t == "and" && next.is_none() {
                    out.push(('n', case));
                }
                i += 1;
                continue;
            }
            "x" | "ex" if next == Some("ray") => {
                out.push(('x', case));
                case = Case::Any;
                i += 2;
                continue;
            }
            "double" | "triple" => {
                let times = if t == "double" { 2 } else { 3 };
                if t == "double" && matches!(next, Some("you" | "u" | "yu")) {
                    // "double you" is W unless a letter name for u follows ("double u u").
                    out.push(('w', case));
                    case = Case::Any;
                    i += 2;
                    continue;
                }
                let c = letter_name(next?)?;
                for _ in 0..times {
                    out.push((c, case));
                }
                case = Case::Any;
                i += 2;
                continue;
            }
            _ => {}
        }
        // A token of capitals glued together by the recogniser ("UDAY").
        let orig = raw[i].trim_matches(|c: char| !c.is_alphanumeric());
        let c = match letter_name(t) {
            Some(c) => c,
            None if orig.len() >= 2 && orig.len() <= 12 && orig.chars().all(|c| c.is_ascii_uppercase()) => {
                for ch in orig.chars() {
                    out.push((ch.to_ascii_lowercase(), case));
                }
                case = Case::Any;
                i += 1;
                continue;
            }
            None => return None,
        };
        out.push((c, case));
        case = Case::Any;
        i += 1;
        // "S as in Sierra", "S for sugar": the example word is skipped.
        let n1 = toks.get(i).map(String::as_str);
        if n1 == Some("for") && toks.get(i + 1).is_some() {
            i += 2;
        } else if n1 == Some("as") && toks.get(i + 1).map(String::as_str) == Some("in") && toks.get(i + 2).is_some() {
            i += 3;
        }
    }
    if out.len() < 2 {
        return None;
    }
    let s: String = out
        .iter()
        .enumerate()
        .map(|(k, &(c, cs))| match cs {
            Case::Upper => c.to_ascii_uppercase(),
            Case::Lower => c,
            Case::Any if !any_case_word && k == 0 => c.to_ascii_uppercase(),
            Case::Any => c,
        })
        .collect();
    Some(s)
}

/// Uses the casing of an entry with the same letters ("udaysinh" spelled -> "UdaySinh").
pub fn with_known_case(written: &str, words: &[Word]) -> String {
    let l = letters(written);
    words
        .iter()
        .find(|w| letters(&w.word) == l)
        .map_or_else(|| written.to_string(), |w| w.word.clone())
}

/// Replaces the run of words in `last` that sounds most like `written` (or the run that reads
/// `target`, when the user named it). None when no run is close enough.
pub fn apply(last: &str, written: &str, target: Option<&str>) -> Option<Applied> {
    let toks: Vec<&str> = last.split_whitespace().collect();
    let (start, len) = match target {
        Some(t) => {
            let want = letters(t);
            let mut hit = None;
            'outer: for s in 0..toks.len() {
                let mut acc = String::new();
                for l in 1..=4.min(toks.len() - s) {
                    acc.push_str(&letters(toks[s + l - 1]));
                    if acc == want {
                        hit = Some((s, l));
                        break 'outer;
                    }
                }
            }
            match hit {
                Some(h) => h,
                None => closest_run(last, written).map(|(s, l, _)| (s, l))?,
            }
        }
        None => closest_run(last, written).map(|(s, l, _)| (s, l))?,
    };
    let run = &toks[start..start + len];
    let (lead, _, _) = split_word(run[0]);
    let (_, _, tail) = split_word(run[len - 1]);
    let heard = run.iter().map(|t| split_word(t).1).collect::<Vec<_>>().join(" ");
    let mut out: Vec<String> = toks[..start].iter().map(|s| s.to_string()).collect();
    out.push(format!("{lead}{written}{tail}"));
    out.extend(toks[start + len..].iter().map(|s| s.to_string()));
    Some(Applied {
        text: out.join(" "),
        heard,
    })
}

/// Adds a spelled word to the list as the user's, with the misheard words as a sounds-like form.
pub fn remember(list: &mut Vec<Word>, written: &str, heard: Option<&str>) -> Option<usize> {
    add_word(list, written, heard, Kind::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_letter_names() {
        assert_eq!(spelled("U D A Y S I N H").as_deref(), Some("Udaysinh"));
        assert_eq!(spelled("U-D-A-Y-S-I-N-H").as_deref(), Some("Udaysinh"));
        assert_eq!(spelled("u. d. a. y.").as_deref(), Some("Uday"));
        assert_eq!(spelled("you dee ay why es eye en aitch").as_deref(), Some("Udaysinh"));
        assert_eq!(spelled("capital U D A Y capital S I N H").as_deref(), Some("UdaySinh"));
        assert_eq!(spelled("uniform delta alpha yankee").as_deref(), Some("Uday"));
        assert_eq!(spelled("r a h u l").as_deref(), Some("Rahul"));
        assert_eq!(spelled("h e double l o").as_deref(), Some("Hello"));
        assert_eq!(spelled("double you e b").as_deref(), Some("Web"));
        assert_eq!(spelled("S as in Sierra H R E Y A S").as_deref(), Some("Shreyas"));
        assert_eq!(spelled("p for papa r i y a").as_deref(), Some("Priya"));
        assert_eq!(spelled("small z e e v").as_deref(), Some("zeev"));
        assert_eq!(spelled("UDAY SINH").as_deref(), Some("Udaysinh"));
        assert_eq!(spelled("x ray y z").as_deref(), Some("Xyz"));
        assert_eq!(spelled("p o r t f o l i o 2 6").as_deref(), Some("Portfolio26"));
        assert_eq!(spelled("UdaySinh").as_deref(), Some("UdaySinh"));
        assert_eq!(spelled("skyclimb").as_deref(), Some("Skyclimb"));
        assert_eq!(spelled("double you"), None);
        assert_eq!(spelled("open the door"), None);
        assert_eq!(spelled(""), None);
        assert_eq!(spelled("a"), None);
    }

    #[test]
    fn commands_parse() {
        let c = parse_command("that's spelled U D A Y S I N H").unwrap();
        assert_eq!(c.written, "Udaysinh");
        assert_eq!(c.target, None);
        let c = parse_command("No, it's spelled capital U D A Y capital S I N H.").unwrap();
        assert_eq!(c.written, "UdaySinh");
        assert_eq!(c.target, None);
        let c = parse_command("spell it U-D-A-Y-S-I-N-H").unwrap();
        assert_eq!(c.written, "Udaysinh");
        let c = parse_command("Rahul is spelled R A H U L").unwrap();
        assert_eq!(c.written, "Rahul");
        assert_eq!(c.target.as_deref(), Some("Rahul"));
        let c = parse_command("the spelling is you dee ay why").unwrap();
        assert_eq!(c.written, "Uday");
        assert!(parse_command("search for spelling bee winners").is_none());
        assert!(parse_command("open chrome").is_none());
        assert!(parse_command("that's spelled wrong").is_none());
    }

    #[test]
    fn applying_to_the_last_phrase() {
        let a = apply("search up uday singh on github", "UdaySinh", None).unwrap();
        assert_eq!(a.text, "search up UdaySinh on github");
        assert_eq!(a.heard, "uday singh");
        let a = apply("message rahool, saying hi", "Rahul", Some("rahool")).unwrap();
        assert_eq!(a.text, "message Rahul, saying hi");
        assert!(apply("open the settings", "UdaySinh", None).is_none());
        let mut list = vec![Word::new("Rahul")];
        remember(&mut list, "UdaySinh", Some("uday singh"));
        assert_eq!(list[0].word, "UdaySinh");
        assert_eq!(list[0].sounds_like, vec!["uday singh"]);
        assert_eq!(with_known_case("Udaysinh", &list), "UdaySinh");
        assert_eq!(with_known_case("Zeev", &list), "Zeev");
    }
}
