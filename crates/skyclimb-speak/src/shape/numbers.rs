//! Numbers as English words. Spaces instead of hyphens, because lexicon front ends look words up
//! one by one and "twenty-one" is rarely an entry.

const ONES: [&str; 20] = [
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

/// Cardinal number. Values of a trillion or more are read digit by digit.
pub fn cardinal(n: u64) -> String {
    if n >= 1_000_000_000_000 {
        return digits(&n.to_string());
    }
    let mut parts = Vec::new();
    let mut rest = n;
    for (div, name) in [(1_000_000_000, "billion"), (1_000_000, "million"), (1000, "thousand")] {
        if rest >= div {
            parts.push(format!("{} {name}", below_thousand(rest / div)));
            rest %= div;
        }
    }
    if rest > 0 || parts.is_empty() {
        if !parts.is_empty() && rest < 100 {
            parts.push("and".into());
        }
        parts.push(below_thousand(rest));
    }
    parts.join(" ")
}

fn below_thousand(n: u64) -> String {
    let n = n as usize;
    if n < 20 {
        return ONES[n].into();
    }
    if n < 100 {
        return if n.is_multiple_of(10) {
            TENS[n / 10].into()
        } else {
            format!("{} {}", TENS[n / 10], ONES[n % 10])
        };
    }
    let head = format!("{} hundred", ONES[n / 100]);
    if n.is_multiple_of(100) {
        head
    } else {
        format!("{head} and {}", below_thousand((n % 100) as u64))
    }
}

/// "first", "twenty second", "one hundred and third".
pub fn ordinal(n: u64) -> String {
    let words = cardinal(n);
    let (head, last) = match words.rsplit_once(' ') {
        Some((h, l)) => (format!("{h} "), l.to_string()),
        None => (String::new(), words.clone()),
    };
    let last = match last.as_str() {
        "one" => "first".into(),
        "two" => "second".into(),
        "three" => "third".into(),
        "five" => "fifth".into(),
        "eight" => "eighth".into(),
        "nine" => "ninth".into(),
        "twelve" => "twelfth".into(),
        l if l.ends_with('y') => format!("{}ieth", &l[..l.len() - 1]),
        l => format!("{l}th"),
    };
    format!("{head}{last}")
}

/// Digit by digit, "0" read as "zero".
pub fn digits(s: &str) -> String {
    s.chars()
        .filter_map(|c| c.to_digit(10))
        .map(|d| ONES[d as usize])
        .collect::<Vec<_>>()
        .join(" ")
}

/// A year: 1999 "nineteen ninety nine", 2005 "two thousand five", 2026 "twenty twenty six".
pub fn year(n: u64) -> String {
    if !(1000..=2099).contains(&n) {
        return cardinal(n);
    }
    if n.is_multiple_of(1000) {
        return cardinal(n);
    }
    if (2001..2010).contains(&n) {
        return format!("two thousand {}", ONES[n as usize - 2000]);
    }
    let (hi, lo) = (n / 100, n % 100);
    match lo {
        0 => format!("{} hundred", cardinal(hi)),
        1..=9 => format!("{} oh {}", cardinal(hi), cardinal(lo)),
        _ => format!("{} {}", cardinal(hi), cardinal(lo)),
    }
}

/// An unsigned decimal written with optional thousands commas and a fractional part:
/// "1,234.56" reads "one thousand two hundred and thirty four point five six".
pub fn decimal(s: &str) -> Option<String> {
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s, None),
    };
    if int.is_empty() && frac.is_none() {
        return None;
    }
    let plain: String = int.chars().filter(|c| *c != ',').collect();
    if !plain.chars().all(|c| c.is_ascii_digit()) || (int.contains(',') && !grouped(int)) {
        return None;
    }
    let mut out = if plain.is_empty() {
        "zero".to_string()
    } else if plain.len() > 1 && plain.starts_with('0') {
        digits(&plain)
    } else {
        cardinal(plain.parse().ok()?)
    };
    if let Some(f) = frac {
        if f.is_empty() || !f.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        out.push_str(" point ");
        out.push_str(&digits(f));
    }
    Some(out)
}

fn grouped(s: &str) -> bool {
    let mut groups = s.split(',');
    let first = groups.next().unwrap_or("");
    (1..=3).contains(&first.len()) && groups.all(|g| g.len() == 3)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn words() {
        assert_eq!(cardinal(0), "zero");
        assert_eq!(cardinal(14), "fourteen");
        assert_eq!(cardinal(21), "twenty one");
        assert_eq!(cardinal(105), "one hundred and five");
        assert_eq!(cardinal(2048), "two thousand and forty eight");
        assert_eq!(cardinal(1_500_000), "one million five hundred thousand");
        assert_eq!(ordinal(21), "twenty first");
        assert_eq!(ordinal(12), "twelfth");
        assert_eq!(ordinal(30), "thirtieth");
        assert_eq!(year(1999), "nineteen ninety nine");
        assert_eq!(year(2026), "twenty twenty six");
        assert_eq!(year(2005), "two thousand five");
        assert_eq!(year(1905), "nineteen oh five");
        assert_eq!(decimal("3.14").unwrap(), "three point one four");
        assert_eq!(decimal("1,234").unwrap(), "one thousand two hundred and thirty four");
        assert!(decimal("1,23").is_none());
        assert_eq!(decimal("007").unwrap(), "zero zero seven");
    }
}
