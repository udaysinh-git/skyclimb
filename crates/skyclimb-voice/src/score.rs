//! Scoring for `bench`: a normaliser that makes "Forty percent." equal "40%", word error rate,
//! exact-command match, and the critical words a desktop command must get right (negations,
//! the main verb, numbers, app names).

/// Words that flip or qualify a command. Counted, so an extra "not" is as wrong as a missing one.
const NEGATIONS: &[&str] = &["not", "never", "no"];

const VERBS: &[&str] = &[
    "open",
    "close",
    "delete",
    "remove",
    "turn",
    "switch",
    "scroll",
    "set",
    "type",
    "go",
    "cancel",
    "stop",
    "save",
    "send",
    "copy",
    "paste",
    "select",
    "click",
    "minimize",
    "maximize",
    "mute",
    "unmute",
    "play",
    "pause",
    "search",
    "find",
    "sort",
    "show",
    "hide",
    "undo",
    "redo",
    "refresh",
    "reload",
    "zoom",
    "move",
    "rename",
    "create",
    "start",
    "launch",
    "quit",
    "exit",
    "print",
    "read",
    "increase",
    "decrease",
    "add",
    "empty",
    "pin",
    "unpin",
    "enable",
    "disable",
    "reply",
    "forward",
    "install",
    "uninstall",
    "restart",
    "lock",
    "drag",
    "press",
    "write",
];

/// App names, written without spaces (compared against the transcript with spaces removed,
/// so "note pad" still counts as notepad).
const APPS: &[&str] = &[
    "chrome",
    "edge",
    "firefox",
    "notepad",
    "word",
    "excel",
    "powerpoint",
    "outlook",
    "teams",
    "spotify",
    "whatsapp",
    "slack",
    "settings",
    "calculator",
    "fileexplorer",
    "explorer",
    "vscode",
    "terminal",
    "paint",
    "photos",
    "youtube",
    "gmail",
    "discord",
    "telegram",
    "onenote",
    "taskmanager",
];

const UNITS: &[&str] = &[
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
const TENS: &[&str] = &["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
const ORDINALS: &[(&str, u64)] = &[
    ("first", 1),
    ("second", 2),
    ("third", 3),
    ("fourth", 4),
    ("fifth", 5),
    ("sixth", 6),
    ("seventh", 7),
    ("eighth", 8),
    ("ninth", 9),
    ("tenth", 10),
    ("eleventh", 11),
    ("twelfth", 12),
    ("thirteenth", 13),
    ("fourteenth", 14),
    ("fifteenth", 15),
    ("sixteenth", 16),
    ("seventeenth", 17),
    ("eighteenth", 18),
    ("nineteenth", 19),
    ("twentieth", 20),
    ("thirtieth", 30),
    ("fortieth", 40),
    ("fiftieth", 50),
    ("hundredth", 100),
];

fn ordinal(n: u64) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// Splits off "n't" and the like so "don't" and "do not" compare equal.
fn expand(word: &str) -> Vec<String> {
    match word {
        "can't" | "cannot" => return vec!["can".into(), "not".into()],
        "won't" => return vec!["will".into(), "not".into()],
        "shan't" => return vec!["shall".into(), "not".into()],
        "ok" => return vec!["okay".into()],
        _ => {}
    }
    if let Some(base) = word.strip_suffix("n't") {
        return vec![base.to_string(), "not".into()];
    }
    vec![word.to_string()]
}

/// Lower case, punctuation off, contractions expanded, "%" as "percent", number words as
/// digits ("forty two" -> "42", "one hundred and fifty" -> "150", "second" -> "2nd").
pub fn normalise(s: &str) -> Vec<String> {
    let s = s.to_lowercase().replace(['\u{2019}', '\u{2018}'], "'");
    let mut raw: Vec<String> = Vec::new();
    for w in s.split(|c: char| c.is_whitespace() || c == '-' || c == '/') {
        // Digits keep inner commas and points ("1,000", "2.5"); everything else loses punctuation.
        let w = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '%' && c != '\'');
        let w = w.trim_matches('\'');
        if w.is_empty() {
            continue;
        }
        let (body, pct) = match w.strip_suffix('%') {
            Some(b) => (b, true),
            None => (w, false),
        };
        let body: String = if body.chars().any(|c| c.is_ascii_digit()) {
            body.chars().filter(|c| c.is_alphanumeric() || *c == '.').collect()
        } else {
            body.chars().filter(|c| c.is_alphanumeric() || *c == '\'').collect()
        };
        if !body.is_empty() {
            raw.extend(expand(&body));
        }
        if pct {
            raw.push("percent".into());
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        if let Some((value, used, ord)) = number_at(&raw[i..]) {
            out.push(if ord { ordinal(value) } else { value.to_string() });
            i += used;
            continue;
        }
        if raw[i] == "per" && raw.get(i + 1).is_some_and(|w| w == "cent") {
            out.push("percent".into());
            i += 2;
            continue;
        }
        out.push(raw[i].clone());
        i += 1;
    }
    out
}

/// Parses a run of number words at the start of `w`: (value, words used, is ordinal).
fn number_at(w: &[String]) -> Option<(u64, usize, bool)> {
    #[derive(PartialEq, Clone, Copy)]
    enum Last {
        None,
        Unit,
        Tens,
        Hundred,
        Thousand,
    }
    let (mut total, mut cur, mut used, mut last) = (0u64, 0u64, 0usize, Last::None);
    let mut ord = false;
    while used < w.len() {
        let t = w[used].as_str();
        if let Some(n) = UNITS.iter().position(|u| *u == t) {
            // "one two" is two numbers; "forty two" and "hundred five" are one.
            if last == Last::Unit || (last == Last::Tens && n >= 10) {
                break;
            }
            cur += n as u64;
            last = Last::Unit;
        } else if let Some(n) = TENS.iter().position(|u| !u.is_empty() && *u == t) {
            if matches!(last, Last::Unit | Last::Tens) {
                break;
            }
            cur += 10 * n as u64;
            last = Last::Tens;
        } else if t == "hundred" && matches!(last, Last::Unit | Last::Tens | Last::None) && used > 0 {
            cur = cur.max(1) * 100;
            last = Last::Hundred;
        } else if t == "thousand" && last != Last::None {
            total += cur.max(1) * 1000;
            cur = 0;
            last = Last::Thousand;
        } else if t == "and" && matches!(last, Last::Hundred | Last::Thousand) && w.get(used + 1).is_some_and(|n| is_number_word(n)) {
            // "one hundred and fifty"
        } else if let Some((_, n)) = ORDINALS.iter().find(|(o, _)| *o == t) {
            if matches!(last, Last::Unit) {
                break;
            }
            cur += n;
            used += 1;
            ord = true;
            break;
        } else {
            break;
        }
        used += 1;
    }
    if used == 0 {
        return None;
    }
    // A dangling "and" is not part of the number.
    if w[used - 1] == "and" {
        used -= 1;
    }
    Some((total + cur, used, ord))
}

fn is_number_word(t: &str) -> bool {
    UNITS.contains(&t) || TENS.iter().any(|u| !u.is_empty() && *u == t) || ORDINALS.iter().any(|(o, _)| *o == t)
}

/// Word-level edit distance: (errors, reference words).
pub fn wer(reference: &[String], hyp: &[String]) -> (usize, usize) {
    (
        align(reference, hyp).iter().filter(|o| !matches!(o, Op::Same(_))).count(),
        reference.len(),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Same(String),
    Sub(String, String),
    Del(String),
    Ins(String),
}

/// Levenshtein alignment of reference against hypothesis.
pub fn align(r: &[String], h: &[String]) -> Vec<Op> {
    let (n, m) = (r.len(), h.len());
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let sub = d[i - 1][j - 1] + usize::from(r[i - 1] != h[j - 1]);
            d[i][j] = sub.min(d[i - 1][j] + 1).min(d[i][j - 1] + 1);
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        if i > 0 && j > 0 && d[i][j] == d[i - 1][j - 1] + usize::from(r[i - 1] != h[j - 1]) {
            ops.push(if r[i - 1] == h[j - 1] {
                Op::Same(h[j - 1].clone())
            } else {
                Op::Sub(r[i - 1].clone(), h[j - 1].clone())
            });
            i -= 1;
            j -= 1;
        } else if i > 0 && d[i][j] == d[i - 1][j] + 1 {
            ops.push(Op::Del(r[i - 1].clone()));
            i -= 1;
        } else {
            ops.push(Op::Ins(h[j - 1].clone()));
            j -= 1;
        }
    }
    ops.reverse();
    ops
}

/// The hypothesis with differences marked: wrong or extra words in [brackets], missing
/// reference words as (-word).
pub fn marked(reference: &[String], hyp: &[String]) -> String {
    align(reference, hyp)
        .into_iter()
        .map(|o| match o {
            Op::Same(w) => w,
            Op::Sub(_, h) | Op::Ins(h) => format!("[{h}]"),
            Op::Del(r) => format!("(-{r})"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Same command after normalisation, ignoring where the spaces fall ("note pad" = "notepad").
pub fn exact(reference: &[String], hyp: &[String]) -> bool {
    reference.concat() == hyp.concat()
}

fn is_number(t: &str) -> bool {
    t.starts_with(|c: char| c.is_ascii_digit())
}

fn count(v: &[String], t: &str) -> usize {
    v.iter().filter(|w| *w == t).count()
}

/// The critical words of a reference command, by kind, for reporting.
pub fn critical_words(reference: &[String]) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if let Some(v) = reference.iter().find(|w| VERBS.contains(&w.as_str())) {
        out.push(("verb", v.clone()));
    }
    for w in reference {
        if NEGATIONS.contains(&w.as_str()) {
            out.push(("negation", w.clone()));
        }
        if is_number(w) {
            out.push(("number", w.clone()));
        }
    }
    for app in apps_in(reference) {
        out.push(("app", app));
    }
    out
}

fn apps_in(words: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    for app in APPS {
        // Whole-word match on the reference (one or two words joined).
        let hit = words.iter().any(|w| w == app) || words.windows(2).any(|p| p.concat() == *app);
        if hit && !found.iter().any(|f: &String| f.contains(app) || app.contains(f.as_str())) {
            found.push(app.to_string());
        }
    }
    found
}

/// Critical-word failures of `hyp` against `reference`, described with reference words only
/// (so they can be saved without the transcript).
pub fn critical_failures(reference: &[String], hyp: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let hyp_joined = hyp.concat();
    if let Some(v) = reference.iter().find(|w| VERBS.contains(&w.as_str()))
        && !hyp.contains(v)
    {
        out.push(format!("verb '{v}' missing"));
    }
    for n in NEGATIONS {
        let (r, h) = (count(reference, n), count(hyp, n));
        if r > h {
            out.push(format!("negation '{n}' missing"));
        } else if h > r {
            out.push(format!("extra negation '{n}'"));
        }
    }
    let mut rn: Vec<&String> = reference.iter().filter(|w| is_number(w)).collect();
    let mut hn: Vec<&String> = hyp.iter().filter(|w| is_number(w)).collect();
    rn.sort();
    hn.sort();
    if rn != hn {
        if rn.is_empty() {
            out.push("extra number".into());
        } else {
            out.push(format!(
                "number {} wrong",
                rn.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            ));
        }
    }
    for app in apps_in(reference) {
        if !hyp_joined.contains(&app) {
            out.push(format!("app '{app}' missing"));
        }
    }
    out
}

pub fn median(v: &[f64]) -> Option<f64> {
    let mut s: Vec<f64> = v.iter().copied().filter(|x| x.is_finite()).collect();
    if s.is_empty() {
        return None;
    }
    s.sort_by(|a, b| a.total_cmp(b));
    Some(if s.len() % 2 == 1 {
        s[s.len() / 2]
    } else {
        (s[s.len() / 2 - 1] + s[s.len() / 2]) / 2.0
    })
}

pub fn worst(v: &[f64]) -> Option<f64> {
    v.iter().copied().filter(|x| x.is_finite()).max_by(|a, b| a.total_cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> String {
        normalise(s).join(" ")
    }

    #[test]
    fn numbers_and_percent() {
        assert_eq!(n("Set the volume to forty percent."), "set the volume to 40 percent");
        assert_eq!(n("set the volume to 40%"), "set the volume to 40 percent");
        assert_eq!(n("forty-two"), "42");
        assert_eq!(n("one hundred and fifty per cent"), "150 percent");
        assert_eq!(n("add twelve and thirty five"), "add 12 and 35");
        assert_eq!(n("add forty two and seventeen"), "add 42 and 17");
        assert_eq!(n("one two three"), "1 2 3");
        assert_eq!(n("two thousand and five"), "2005");
        assert_eq!(n("1,000 files"), "1000 files");
        assert_eq!(n("close the second tab"), "close the 2nd tab");
        assert_eq!(n("close the 2nd tab"), "close the 2nd tab");
        assert_eq!(n("twenty first"), "21st");
        assert_eq!(n("rock and roll"), "rock and roll");
    }

    #[test]
    fn punctuation_case_contractions() {
        assert_eq!(n("Don't close this window!"), "do not close this window");
        assert_eq!(n("do not close this window"), "do not close this window");
        assert_eq!(n("I can\u{2019}t, OK?"), "i can not okay");
        assert_eq!(n("  Go   back. "), "go back");
        assert_eq!(n("date-modified"), "date modified");
    }

    #[test]
    fn wer_and_exact() {
        let r = normalise("set the volume to forty percent");
        assert_eq!(wer(&r, &normalise("Set the volume to 40%.")), (0, 6));
        assert!(exact(&r, &normalise("Set the volume to 40%.")));
        assert_eq!(wer(&r, &normalise("set volume to fourteen percent")), (2, 6));
        assert!(exact(&normalise("type hello in notepad"), &normalise("type hello in note pad")));
        assert_eq!(wer(&normalise("go back"), &[]), (2, 2));
        assert_eq!(wer(&[], &normalise("go")), (1, 0));
    }

    #[test]
    fn marking() {
        let r = normalise("close the second tab");
        assert_eq!(marked(&r, &normalise("close a second tab now")), "close [a] 2nd tab [now]");
        assert_eq!(marked(&r, &normalise("close second tab")), "close (-the) 2nd tab");
    }

    #[test]
    fn critical() {
        let r = normalise("don't close this window");
        assert!(critical_failures(&r, &normalise("do not close this window")).is_empty());
        assert_eq!(
            critical_failures(&r, &normalise("close this window")),
            vec!["negation 'not' missing"]
        );
        assert_eq!(
            critical_failures(&normalise("close this window"), &normalise("don't close this window")),
            vec!["extra negation 'not'"]
        );
        let r = normalise("set the volume to forty percent");
        assert_eq!(
            critical_failures(&r, &normalise("set the volume to fourteen percent")),
            vec!["number 40 wrong"]
        );
        assert!(critical_failures(&r, &normalise("set the volume to 40%")).is_empty());
        let r = normalise("switch to chrome and open a new tab");
        assert_eq!(
            critical_failures(&r, &normalise("which to crown and open a new tab")),
            vec!["verb 'switch' missing", "app 'chrome' missing"]
        );
        assert!(
            critical_failures(
                &normalise("type hello world in notepad"),
                &normalise("type hello world in note pad")
            )
            .is_empty()
        );
        let kinds: Vec<&str> = critical_words(&normalise("don't open file explorer twice"))
            .iter()
            .map(|(k, _)| *k)
            .collect();
        assert_eq!(kinds, vec!["verb", "negation", "app"]);
    }

    #[test]
    fn stats() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), Some(2.5));
        assert_eq!(median(&[]), None);
        assert_eq!(worst(&[1.0, f64::NAN, 5.0]), Some(5.0));
    }
}
