//! Written forms to spoken words: numbers, times, dates, money, units, abbreviations, file names
//! and short codes such as "B-12". Works token by token on text that `hygiene::clean` already
//! accepted, so it never sees markdown, links or secrets. Prosody marks (private use characters)
//! pass through untouched.
use super::numbers::{cardinal, decimal, digits, ordinal, year};

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

fn month(s: &str) -> Option<usize> {
    let l = s.to_ascii_lowercase();
    if l.len() < 3 {
        return None;
    }
    MONTHS.iter().position(|m| {
        let m = m.to_ascii_lowercase();
        l == m || (l.len() <= 4 && m.starts_with(&l) && (l.len() == 3 || l == "sept"))
    })
}

/// Abbreviations read only when written with their full stop (or, for titles, before a name).
const ABBR: [(&str, &str); 22] = [
    ("Dr", "Doctor"),
    ("Mr", "Mister"),
    ("Mrs", "Missus"),
    ("Ms", "Miz"),
    ("Prof", "Professor"),
    ("Jr", "Junior"),
    ("Sr", "Senior"),
    ("vs", "versus"),
    ("e.g", "for example"),
    ("i.e", "that is"),
    ("etc", "et cetera"),
    ("approx", "approximately"),
    ("Fig", "figure"),
    ("Mt", "Mount"),
    ("Ave", "Avenue"),
    ("Rd", "Road"),
    ("Dept", "Department"),
    ("Govt", "Government"),
    ("min", "minimum"),
    ("max", "maximum"),
    ("w", "with"),
    ("Hon", "Honourable"),
];
const TITLES: [&str; 5] = ["Dr", "Mr", "Mrs", "Ms", "Prof"];

/// Acronyms that are said as words, not spelled.
const SAID: [&str; 14] = [
    "OK", "NASA", "RAM", "ROM", "SIM", "LAN", "NATO", "SCUBA", "LASER", "RADAR", "COVID", "GIF", "ASCII", "WIFI",
];

/// (unit, singular, plural). Matched case-sensitively, attached ("5km") or as the next token.
const UNITS: [(&str, &str, &str); 39] = [
    ("ms", "millisecond", "milliseconds"),
    ("sec", "second", "seconds"),
    ("secs", "second", "seconds"),
    ("min", "minute", "minutes"),
    ("mins", "minute", "minutes"),
    ("hr", "hour", "hours"),
    ("hrs", "hour", "hours"),
    ("km", "kilometre", "kilometres"),
    ("cm", "centimetre", "centimetres"),
    ("mm", "millimetre", "millimetres"),
    ("kg", "kilogram", "kilograms"),
    ("mg", "milligram", "milligrams"),
    ("ml", "millilitre", "millilitres"),
    ("KB", "kilobyte", "kilobytes"),
    ("kB", "kilobyte", "kilobytes"),
    ("MB", "megabyte", "megabytes"),
    ("GB", "gigabyte", "gigabytes"),
    ("TB", "terabyte", "terabytes"),
    ("Kbps", "kilobit per second", "kilobits per second"),
    ("Mbps", "megabit per second", "megabits per second"),
    ("Gbps", "gigabit per second", "gigabits per second"),
    ("fps", "frame per second", "frames per second"),
    ("Hz", "hertz", "hertz"),
    ("kHz", "kilohertz", "kilohertz"),
    ("MHz", "megahertz", "megahertz"),
    ("GHz", "gigahertz", "gigahertz"),
    ("kW", "kilowatt", "kilowatts"),
    ("mph", "mile per hour", "miles per hour"),
    ("km/h", "kilometre per hour", "kilometres per hour"),
    ("kmph", "kilometre per hour", "kilometres per hour"),
    ("°C", "degree Celsius", "degrees Celsius"),
    ("°F", "degree Fahrenheit", "degrees Fahrenheit"),
    ("°", "degree", "degrees"),
    ("px", "pixel", "pixels"),
    ("dpi", "D P I", "D P I"),
    ("x", "times", "times"),
    ("bn", "billion", "billion"),
    ("lakh", "lakh", "lakh"),
    ("crore", "crore", "crore"),
];
/// Units that are too ambiguous as a separate word and only count when attached: "5m", "3s".
const ATTACHED_UNITS: [(&str, &str, &str); 6] = [
    ("s", "second", "seconds"),
    ("h", "hour", "hours"),
    ("m", "metre", "metres"),
    ("g", "gram", "grams"),
    ("W", "watt", "watts"),
    ("V", "volt", "volts"),
];

/// File extensions and how to say them.
const EXT: [(&str, &str); 44] = [
    ("pdf", "P D F"),
    ("txt", "text"),
    ("doc", "doc"),
    ("docx", "doc X"),
    ("xls", "X L S"),
    ("xlsx", "X L S X"),
    ("ppt", "P P T"),
    ("pptx", "P P T X"),
    ("csv", "C S V"),
    ("json", "jason"),
    ("md", "M D"),
    ("rs", "R S"),
    ("py", "P Y"),
    ("js", "J S"),
    ("ts", "T S"),
    ("tsx", "T S X"),
    ("html", "H T M L"),
    ("css", "C S S"),
    ("png", "P N G"),
    ("jpg", "jay peg"),
    ("jpeg", "jay peg"),
    ("gif", "gif"),
    ("svg", "S V G"),
    ("webp", "web P"),
    ("mp3", "M P three"),
    ("mp4", "M P four"),
    ("wav", "wave"),
    ("mov", "mov"),
    ("mkv", "M K V"),
    ("zip", "zip"),
    ("exe", "E X E"),
    ("dll", "D L L"),
    ("toml", "tommel"),
    ("yaml", "yammel"),
    ("yml", "yammel"),
    ("log", "log"),
    ("ini", "I N I"),
    ("cfg", "config"),
    ("sh", "S H"),
    ("ps1", "P S one"),
    ("bat", "bat"),
    ("xml", "X M L"),
    ("sql", "sequel"),
    ("lock", "lock"),
];

fn is_mark(c: char) -> bool {
    ('\u{E000}'..='\u{E1FF}').contains(&c)
}

/// Splits leading quotes or brackets and trailing punctuation from a token.
fn split(tok: &str) -> (&str, &str, &str) {
    let lead = tok.len() - tok.trim_start_matches(['"', '\'', '(', '\u{201c}', '\u{2018}']).len();
    let rest = &tok[lead..];
    let core = rest.trim_end_matches(['.', ',', '!', '?', ';', ':', ')', '"', '\'', '\u{201d}', '\u{2019}', '\u{2026}']);
    (&tok[..lead], core, &rest[core.len()..])
}

fn spell(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .map(|c| match c.to_digit(10) {
            Some(d) => cardinal(d as u64),
            None => c.to_ascii_uppercase().to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn number_part(s: &str) -> String {
    if s.len() <= 4 && !(s.len() > 1 && s.starts_with('0')) {
        s.parse().map(cardinal).unwrap_or_else(|_| digits(s))
    } else {
        digits(s)
    }
}

/// The value of a plain number token, its spoken form, and whether it is exactly one.
fn number(core: &str) -> Option<(String, bool)> {
    let (sign, body) = match core.strip_prefix('-').or_else(|| core.strip_prefix('\u{2212}')) {
        Some(b) => ("minus ", b),
        None => ("", core),
    };
    if !body.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let words = decimal(body)?;
    Some((format!("{sign}{words}"), body == "1"))
}

fn unit(u: &str, attached: bool) -> Option<(&'static str, &'static str)> {
    UNITS
        .iter()
        .chain(if attached { ATTACHED_UNITS.iter() } else { [].iter() })
        .find(|(k, _, _)| *k == u)
        .map(|(_, s, p)| (*s, *p))
}

fn ampm(s: &str) -> Option<&'static str> {
    match s.to_ascii_lowercase().trim_end_matches('.') {
        "am" | "a.m" => Some("A M"),
        "pm" | "p.m" => Some("P M"),
        _ => None,
    }
}

fn clock(h: u64, m: u64, suffix: Option<&str>) -> Option<String> {
    if h > 24 || m > 59 {
        return None;
    }
    let hour = cardinal(h);
    let mins = match (m, suffix) {
        (0, Some(_)) => String::new(),
        (0, None) if h > 12 => " hundred".into(),
        (0, None) => " o'clock".into(),
        (1..=9, _) => format!(" oh {}", cardinal(m)),
        _ => format!(" {}", cardinal(m)),
    };
    Some(match suffix {
        Some(s) => format!("{hour}{mins} {s}"),
        None => format!("{hour}{mins}"),
    })
}

fn time(core: &str) -> Option<(u64, u64, Option<&'static str>)> {
    let lower = core.to_ascii_lowercase();
    let (body, suffix) = ["am", "pm", "a.m", "p.m"]
        .iter()
        .find_map(|s| lower.strip_suffix(s).map(|b| (b.to_string(), ampm(s))))
        .unwrap_or((lower.clone(), None));
    let (h, m) = body.split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return None;
    }
    Some((h.parse().ok()?, m.parse().ok()?, suffix))
}

fn day_ordinal(s: &str) -> Option<u64> {
    let d = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let suffix = &s[d.len()..];
    if !matches!(suffix.to_ascii_lowercase().as_str(), "" | "st" | "nd" | "rd" | "th") {
        return None;
    }
    d.parse().ok().filter(|d| (1..=31).contains(d))
}

fn year_token(s: &str) -> Option<u64> {
    (s.len() == 4)
        .then(|| s.parse().ok())
        .flatten()
        .filter(|y| (1000..=2099).contains(y))
}

fn date(d: u64, m: usize, y: Option<u64>) -> String {
    match y {
        Some(y) => format!("{} {} {}", ordinal(d), MONTHS[m], year(y)),
        None => format!("{} {}", ordinal(d), MONTHS[m]),
    }
}

/// Numeric dates: ISO (2026-12-18) and day first (18/12/2026, 18/12). A first part above 12
/// with a second part up to 12 is read day first, a second part above 12 month first.
fn numeric_date(core: &str, date_context: bool) -> Option<String> {
    if let [y, m, d] = core.split('-').collect::<Vec<_>>()[..]
        && y.len() == 4
    {
        let (y, m, d): (u64, usize, u64) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
        return (1..=12)
            .contains(&m)
            .then(|| date(d, m - 1, Some(y)))
            .filter(|_| (1..=31).contains(&d));
    }
    let parts: Vec<&str> = core.split('/').collect();
    if !(2..=3).contains(&parts.len()) || parts[..2].iter().any(|p| p.is_empty() || p.len() > 2) {
        return None;
    }
    let a: u64 = parts[0].parse().ok()?;
    let b: u64 = parts[1].parse().ok()?;
    let y = match parts.get(2) {
        Some(y) if y.len() == 4 => Some(y.parse().ok()?),
        Some(y) if y.len() == 2 => Some(2000 + y.parse::<u64>().ok()?),
        Some(_) => return None,
        None if date_context => None,
        None => return None,
    };
    let (d, m) = if b > 12 && a <= 12 { (b, a) } else { (a, b) };
    ((1..=31).contains(&d) && (1..=12).contains(&m)).then(|| date(d, m as usize - 1, y))
}

fn money(core: &str, next: Option<&str>) -> Option<(String, bool)> {
    let (sym, rest) = [("$", 0), ("\u{20b9}", 1), ("\u{a3}", 2), ("\u{20ac}", 3)]
        .iter()
        .find_map(|(s, i)| core.strip_prefix(s).map(|r| (*i, r)))?;
    let names = [
        ("dollar", "dollars", "cent", "cents"),
        ("rupee", "rupees", "paisa", "paise"),
        ("pound", "pounds", "penny", "pence"),
        ("euro", "euros", "cent", "cents"),
    ][sym];
    let (num, scale) = match rest.char_indices().last() {
        Some((i, c @ ('k' | 'K' | 'M' | 'B'))) => (&rest[..i], Some(c)),
        _ => (rest, None),
    };
    let scale_word = scale
        .map(|c| match c {
            'k' | 'K' => "thousand",
            'M' => "million",
            _ => "billion",
        })
        .or_else(|| next.and_then(|n| ["thousand", "million", "billion", "lakh", "crore"].into_iter().find(|w| *w == n)));
    let consumed_next = scale.is_none() && scale_word.is_some();
    if let Some(w) = scale_word {
        let n = decimal(num)?;
        return Some((format!("{n} {w} {}", names.1), consumed_next));
    }
    let (int, frac) = num.split_once('.').unwrap_or((num, ""));
    let whole = decimal(int)?;
    let one = int == "1";
    let mut out = format!("{whole} {}", if one { names.0 } else { names.1 });
    if frac.len() == 2 && frac != "00" {
        let c: u64 = frac.parse().ok()?;
        out.push_str(&format!(" and {} {}", cardinal(c), if c == 1 { names.2 } else { names.3 }));
    } else if !frac.is_empty() && frac != "00" {
        return None;
    }
    Some((out, false))
}

fn file_name(core: &str) -> Option<String> {
    let (base, ext) = core.rsplit_once('.')?;
    let said = EXT.iter().find(|(e, _)| e.eq_ignore_ascii_case(ext))?.1;
    if base.is_empty() || base.chars().all(|c| c.is_ascii_digit() || c == '.') || base.contains(['/', '\\']) {
        return None;
    }
    let base = base.replace(['-', '.'], " ");
    Some(format!("{} dot {said}", normalise_words(&base)))
}

/// "B-12", "A4", "MP3", "COVID-19", "4K", "v2" and version strings such as "2.0.4".
fn code(core: &str) -> Option<String> {
    let t = core.trim_start_matches(['v', 'V']);
    if t.len() < core.len() && !t.is_empty() && t.chars().all(|c| c.is_ascii_digit() || c == '.') && !t.ends_with('.') {
        let parts: Vec<String> = t.split('.').map(number_part).collect();
        return Some(format!("version {}", parts.join(" point ")));
    }
    if core.split('.').count() >= 3 && core.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) {
        return Some(core.split('.').map(number_part).collect::<Vec<_>>().join(" point "));
    }
    let letters_first = core.starts_with(|c: char| c.is_ascii_alphabetic());
    let body = core.replace('-', "");
    let cut = body.find(|c: char| {
        if letters_first {
            c.is_ascii_digit()
        } else {
            c.is_ascii_alphabetic()
        }
    })?;
    let (a, b) = body.split_at(cut);
    let (letters, nums) = if letters_first { (a, b) } else { (b, a) };
    if letters.is_empty()
        || nums.is_empty()
        || !letters.chars().all(|c| c.is_ascii_alphabetic())
        || !nums.chars().all(|c| c.is_ascii_digit())
        || core.matches('-').count() > 1
    {
        return None;
    }
    let said_letters = if letters.len() <= 3 && (letters.chars().all(|c| c.is_ascii_uppercase()) || letters.len() == 1) {
        spell(letters)
    } else {
        letters.to_string()
    };
    let said_nums = number_part(nums);
    Some(if letters_first {
        format!("{said_letters} {said_nums}")
    } else {
        format!("{said_nums} {said_letters}")
    })
}

fn acronym(core: &str, shouting: bool) -> Option<String> {
    if shouting {
        return None;
    }
    let (body, plural) = match core.strip_suffix('s') {
        Some(b) if b.len() >= 2 && b.chars().all(|c| c.is_ascii_uppercase()) => (b, true),
        _ => (core, false),
    };
    if !(2..=5).contains(&body.len()) || !body.chars().all(|c| c.is_ascii_uppercase()) {
        return None;
    }
    if SAID.contains(&body) {
        return (body == "OK").then(|| "okay".to_string());
    }
    if body.len() == 5 {
        return None;
    }
    let s = spell(body);
    Some(if plural { format!("{s}'s") } else { s })
}

/// Only for the base of a file name or similar small fragments.
fn normalise_words(s: &str) -> String {
    s.split_whitespace()
        .map(|w| {
            if w.chars().all(|c| c.is_ascii_digit()) {
                number_part(w)
            } else {
                w.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

const YEAR_CUES: [&str; 12] = [
    "in", "since", "by", "until", "from", "of", "year", "during", "before", "after", "circa", "till",
];
const DATE_CUES: [&str; 8] = ["on", "by", "until", "from", "before", "after", "since", "till"];

/// Expands written forms into spoken words.
pub fn normalise(text: &str) -> String {
    let toks: Vec<&str> = text.split_whitespace().collect();
    let words: Vec<&str> = toks.iter().map(|t| split(t).1).filter(|c| c.len() >= 2).collect();
    let upper = words
        .iter()
        .filter(|w| w.chars().any(|c| c.is_alphabetic()) && w.chars().all(|c| !c.is_lowercase()))
        .count();
    let shouting = words.len() >= 3 && upper * 2 > words.len();
    let mut out: Vec<String> = Vec::with_capacity(toks.len());
    let mut i = 0;
    while i < toks.len() {
        let prev = out.last().map(|s| s.to_ascii_lowercase());
        let (used, s) = token(&toks, i, prev.as_deref(), shouting);
        out.push(s);
        i += used;
    }
    out.join(" ")
}

fn token(toks: &[&str], i: usize, prev: Option<&str>, shouting: bool) -> (usize, String) {
    let tok = toks[i];
    if tok.chars().any(is_mark) {
        return (1, tok.into());
    }
    let (lead, core, trail) = split(tok);
    let next = toks.get(i + 1).map(|t| split(t));
    let next_core = next.map(|n| n.1);
    let wrap = |s: String, trail: &str| format!("{lead}{s}{trail}");

    // Abbreviations: "Dr." anywhere, "Dr" before a capitalised word.
    let dotted = trail.starts_with('.');
    if let Some((k, v)) = ABBR.iter().find(|(k, _)| *k == core) {
        let before_name = TITLES.contains(k) && next_core.is_some_and(|n| n.starts_with(|c: char| c.is_uppercase()));
        let ok = match *k {
            "min" | "max" | "w" => false,
            "vs" => true,
            _ => dotted || before_name,
        };
        if ok {
            let rest = if dotted && *k != "etc" { &trail[1..] } else { trail };
            return (1, wrap((*v).into(), rest));
        }
    }
    if core == "w/" {
        return (1, wrap("with".into(), trail));
    }
    if matches!(core, "No" | "no") && dotted && next_core.is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit())) {
        return (1, wrap("number".into(), &trail[1..]));
    }
    if matches!(core, "Rs" | "INR") && next_core.is_some_and(|n| decimal(n).is_some()) {
        let (_, n, t) = next.unwrap_or_default();
        let one = n == "1";
        return (
            2,
            format!(
                "{lead}{} {}{t}",
                decimal(n).unwrap_or_default(),
                if one { "rupee" } else { "rupees" }
            ),
        );
    }

    // Times: "4:30", "4:30pm", "4:30 pm", "4pm", "4 pm".
    if let Some((h, m, suffix)) = time(core) {
        let (suffix, used, trail) = match (suffix, trail.is_empty(), next) {
            (None, true, Some((_, n, t))) if ampm(n).is_some() => (ampm(n), 2, t),
            _ => (suffix, 1, trail),
        };
        if let Some(s) = clock(h, m, suffix) {
            return (used, wrap(s, trail));
        }
    }
    {
        let lower = core.to_ascii_lowercase();
        let digits_end = lower.find(|c: char| !c.is_ascii_digit()).unwrap_or(lower.len());
        if (1..=2).contains(&digits_end)
            && let Ok(h) = lower[..digits_end].parse::<u64>()
            && h <= 12
        {
            let rest = &lower[digits_end..];
            if let Some(s) = ampm(rest).filter(|_| !rest.is_empty()) {
                return (1, wrap(format!("{} {s}", cardinal(h)), trail));
            }
            if rest.is_empty()
                && trail.is_empty()
                && let Some((_, n, t)) = next
                && let Some(s) = ampm(n)
            {
                return (2, wrap(format!("{} {s}", cardinal(h)), t));
            }
        }
    }

    // Dates.
    if let Some(m) = month(core).filter(|_| core.chars().next().is_some_and(|c| c.is_uppercase()))
        && let Some((_, n, t)) = next
        && let Some(d) = day_ordinal(n)
    {
        let name = MONTHS[m];
        if let Some((_, y, yt)) = toks.get(i + 2).map(|t| split(t))
            && (t.is_empty() || t == ",")
            && let Some(y) = year_token(y)
        {
            return (3, format!("{lead}{name} {} {}{yt}", ordinal(d), year(y)));
        }
        return (2, format!("{lead}{name} {}{t}", ordinal(d)));
    }
    if let Some(d) = day_ordinal(core).filter(|_| trail.is_empty())
        && let Some((_, n, t)) = next
        && let Some(m) = month(n).filter(|_| n.chars().next().is_some_and(|c| c.is_uppercase()))
    {
        if let Some((_, y, yt)) = toks.get(i + 2).map(|t| split(t))
            && t.is_empty()
            && let Some(y) = year_token(y)
        {
            return (3, format!("{lead}{} {} {}{yt}", ordinal(d), MONTHS[m], year(y)));
        }
        return (2, format!("{lead}{} {}{t}", ordinal(d), MONTHS[m]));
    }
    if let Some(s) = numeric_date(core, prev.is_some_and(|p| DATE_CUES.contains(&p))) {
        return (1, wrap(s, trail));
    }
    if let Some(y) = year_token(core)
        && prev.is_some_and(|p| YEAR_CUES.contains(&p) || MONTHS.iter().any(|m| m.eq_ignore_ascii_case(p)))
    {
        return (1, wrap(year(y), trail));
    }

    // Ordinals: "21st".
    {
        let d = core.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let suffix = core[d.len()..].to_ascii_lowercase();
        if !d.is_empty()
            && d.chars().all(|c| c.is_ascii_digit())
            && matches!(suffix.as_str(), "st" | "nd" | "rd" | "th")
            && let Ok(n) = d.parse::<u64>()
        {
            return (1, wrap(ordinal(n), trail));
        }
    }

    // Money.
    if let Some((s, consumed)) = money(core, next_core) {
        return if consumed {
            (2, format!("{lead}{s}{}", next.map(|n| n.2).unwrap_or_default()))
        } else {
            (1, wrap(s, trail))
        };
    }

    // Ranges "5-10" and slashes "24/7", "3/5".
    if let Some((a, b)) = core.split_once('-')
        && let (Some((a, _)), Some((b, _))) = (number(a), number(b))
    {
        return (1, wrap(format!("{a} to {b}"), trail));
    }
    if let Some((a, b)) = core.split_once('/') {
        if let (Some((x, _)), Some((y, _))) = (number(a), number(b)) {
            return (
                1,
                wrap(
                    if core == "24/7" {
                        format!("{x} {y}")
                    } else {
                        format!("{x} out of {y}")
                    },
                    trail,
                ),
            );
        }
        if let Some((s, p)) = unit(core.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.'), true)
            && let Some((n, one)) = number(&core[..core.len() - core.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.').len()])
        {
            return (1, wrap(format!("{n} {}", if one { s } else { p }), trail));
        }
        if !a.is_empty() && !b.is_empty() && a.chars().chain(b.chars()).all(char::is_alphabetic) {
            return (1, wrap(format!("{a} {b}"), trail));
        }
    }

    // Numbers, with an attached or following unit.
    if let Some((n, one)) = number(core) {
        if let Some((_, u, t)) = next
            && let Some((s, p)) = unit(u, false)
        {
            return (2, format!("{lead}{n} {}{t}", if one { s } else { p }));
        }
        return (1, wrap(n, trail));
    }
    let num_end = core.len() - core.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ',').len();
    if num_end > 0
        && let Some((n, one)) = number(&core[..num_end])
        && let Some((s, p)) = unit(&core[num_end..], true)
    {
        return (1, wrap(format!("{n} {}", if one { s } else { p }), trail));
    }

    if let Some(s) = file_name(core) {
        return (1, wrap(s, trail));
    }
    if let Some(s) = code(core) {
        return (1, wrap(s, trail));
    }
    if let Some(s) = acronym(core, shouting) {
        return (1, wrap(s, trail));
    }
    if core == "=" {
        return (1, wrap("equals".into(), trail));
    }
    (1, tok.into())
}

#[cfg(test)]
mod tests {
    use super::normalise as n;
    #[test]
    fn report_sentences() {
        assert_eq!(
            n("Your meeting with Dr. Mehta is at 4:30 pm on the 21st, in room B-12."),
            "Your meeting with Doctor Mehta is at four thirty P M on the twenty first, in room B twelve."
        );
        assert_eq!(
            n("This will permanently delete 14 files from the Reports folder."),
            "This will permanently delete fourteen files from the Reports folder."
        );
        assert_eq!(n("Done."), "Done.");
    }
    #[test]
    fn times_and_dates() {
        assert_eq!(n("at 9:00"), "at nine o'clock");
        assert_eq!(n("at 4:05pm."), "at four oh five P M.");
        assert_eq!(n("at 16:00"), "at sixteen hundred");
        assert_eq!(n("by 6 pm,"), "by six P M,");
        assert_eq!(n("on 2026-12-18."), "on eighteenth December twenty twenty six.");
        assert_eq!(n("due 18/12/2026"), "due eighteenth December twenty twenty six");
        assert_eq!(n("on 18/12"), "on eighteenth December");
        assert_eq!(n("Dec 21, 2026"), "December twenty first twenty twenty six");
        assert_eq!(n("on 3 March."), "on third March.");
        assert_eq!(n("back in 1999."), "back in nineteen ninety nine.");
        assert_eq!(n("2048 files"), "two thousand and forty eight files");
    }
    #[test]
    fn money_units_codes() {
        assert_eq!(n("costs $4.50"), "costs four dollars and fifty cents");
        assert_eq!(n("about \u{20b9}500"), "about five hundred rupees");
        assert_eq!(n("Rs. 1"), "one rupee");
        assert_eq!(n("$2M budget"), "two million dollars budget");
        assert_eq!(n("5km away"), "five kilometres away");
        assert_eq!(n("1 GB left"), "one gigabyte left");
        assert_eq!(n("3.5 GB"), "three point five gigabytes");
        assert_eq!(n("took 120ms"), "took one hundred and twenty milliseconds");
        assert_eq!(n("it is 20°C"), "it is twenty degrees Celsius");
        assert_eq!(n("vitamin B-12"), "vitamin B twelve");
        assert_eq!(n("A4 paper"), "A four paper");
        assert_eq!(n("an MP3"), "an M P three");
        assert_eq!(n("version 2.0.4"), "version two point zero point four");
        assert_eq!(n("v1.2"), "version one point two");
        assert_eq!(n("pages 5-10"), "pages five to ten");
        assert_eq!(n("it's -3 now"), "it's minus three now");
    }
    #[test]
    fn words_and_files() {
        assert_eq!(n("Open report.pdf now"), "Open report dot P D F now");
        assert_eq!(n("in main.rs,"), "in main dot R S,");
        assert_eq!(n("notes-2026.txt"), "notes two thousand and twenty six dot text");
        assert_eq!(n("the PDF and URLs"), "the P D F and U R L's");
        assert_eq!(n("OK, e.g. this"), "okay, for example this");
        assert_eq!(n("Mr Shah vs. Mrs. Rao etc."), "Mister Shah versus Missus Rao et cetera.");
        assert_eq!(n("STOP THE MUSIC NOW"), "STOP THE MUSIC NOW");
        assert_eq!(n("and/or"), "and or");
        assert_eq!(n("No. 5"), "number five");
        assert_eq!(n("I saw no. 5"), "I saw number five");
        assert_eq!(n("open 24/7"), "open twenty four seven");
        assert_eq!(n("3/5 done"), "three out of five done");
    }
}
