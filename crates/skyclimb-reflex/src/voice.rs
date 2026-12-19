//! Spoken ways to end programs: "stop watching", "stop that one", "stop watching the dino",
//! "stop r2", "stop program two". The pop-up matches these before its emergency "stop" and sends
//! the engine `reflex stop SEL` over the control pipe.

use crate::runtime::Select;

const NUMBERS: &[&str] = &[
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
];

/// What a spoken phrase asks for, if it is about reflex programs. A bare "stop" is not: that stays
/// the emergency STOP (which also ends every program).
pub fn parse(phrase: &str) -> Option<Select> {
    let p: String = phrase
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() || c == ' ' { c } else { ' ' })
        .collect();
    let words: Vec<&str> = p
        .split_whitespace()
        .filter(|w| !matches!(*w, "please" | "the" | "now" | "skyclimb"))
        .collect();
    let rest = match words.as_slice() {
        ["stop" | "cancel" | "end" | "quit", rest @ ..] => rest,
        _ => return None,
    };
    let watchy = |w: &str| {
        matches!(
            w,
            "watching"
                | "watcher"
                | "watchers"
                | "watch"
                | "program"
                | "programs"
                | "reflex"
                | "reflexes"
                | "timer"
                | "timers"
                | "rule"
                | "rules"
        )
    };
    match rest {
        // "stop watching", "stop all watchers", "stop the timers"
        [] => None,
        ["that" | "this", "one"]
        | ["that" | "this", "watcher" | "program" | "timer" | "reflex"]
        | ["the", "last", "one"]
        | ["last", "one"] => Some(Select::Last),
        [w] if watchy(w) => Some(Select::All),
        ["all", w] | ["every", w] if watchy(w) => Some(Select::All),
        ["all", "the", w] if watchy(w) => Some(Select::All),
        [w, n] | [w, "number", n] if watchy(w) => Some(id_or_name(n)),
        [w, name @ ..] if watchy(w) && !name.is_empty() => Some(Select::Name(name.join(" "))),
        [n] if n.starts_with('r') && n[1..].chars().all(|c| c.is_ascii_digit()) && n.len() > 1 => Some(id_or_name(n)),
        _ => None,
    }
}

fn id_or_name(w: &str) -> Select {
    if let Some(n) = NUMBERS.iter().position(|x| *x == w) {
        return Select::Id(n as u32);
    }
    Select::parse(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases() {
        assert_eq!(parse("Stop watching."), Some(Select::All));
        assert_eq!(parse("stop all the timers"), Some(Select::All));
        assert_eq!(parse("stop that one"), Some(Select::Last));
        assert_eq!(parse("stop watching the dino"), Some(Select::Name("dino".into())));
        assert_eq!(parse("stop program two"), Some(Select::Id(2)));
        assert_eq!(parse("stop r3"), Some(Select::Id(3)));
        assert_eq!(parse("stop watcher 4"), Some(Select::Id(4)));
        // The emergency stop and other commands are left alone.
        assert_eq!(parse("stop"), None);
        assert_eq!(parse("stop the music"), None);
        assert_eq!(parse("open notepad"), None);
    }
}
