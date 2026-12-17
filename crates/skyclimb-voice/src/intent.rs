//! The only local grammar: stop, cancel and spoken corrections. Everything else goes to the model.

#[derive(Debug, PartialEq, Eq)]
pub enum Intent {
    /// Cancel the running agent task. Handled locally, no model call.
    Stop,
    /// "no, go to Display instead": cancel the running task, then send the rest.
    Correction(String),
    Command(String),
}

const STOP: &[&str] = &[
    "stop",
    "cancel",
    "wait",
    "abort",
    "hold on",
    "never mind",
    "nevermind",
    "cancel that",
    "stop that",
    "stop it",
    "forget it",
    "forget that",
    "no",
];
const FILLERS: &[&str] = &["no", "oh", "ok", "okay", "please", "um", "uh", "hey", "just"];
const CORRECTION_LEADS: &[&[&str]] = &[
    &["no"],
    &["actually"],
    &["sorry"],
    &["i", "mean"],
    &["no", "i", "mean"],
    &["no", "actually"],
];

fn words(s: &str) -> Vec<String> {
    s.split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// True when the whole utterance is a stop phrase, allowing fillers and repetition
/// ("stop", "no no stop", "okay cancel that", "wait wait").
pub fn is_stop(s: &str) -> bool {
    let w = words(s);
    if w.is_empty() {
        return false;
    }
    // Longest phrase first, so "cancel that" is not read as "cancel" + an unknown word.
    let mut phrases: Vec<&str> = STOP.to_vec();
    phrases.sort_by_key(|p| std::cmp::Reverse(p.split(' ').count()));
    let mut i = 0;
    let mut saw_stop = false;
    'outer: while i < w.len() {
        for p in &phrases {
            let pw: Vec<&str> = p.split(' ').collect();
            if w.len() - i >= pw.len() && w[i..i + pw.len()].iter().zip(&pw).all(|(a, b)| a == b) {
                i += pw.len();
                saw_stop = true;
                continue 'outer;
            }
        }
        if FILLERS.contains(&w[i].as_str()) {
            i += 1;
            continue;
        }
        return false;
    }
    saw_stop
}

pub fn classify(clause: &str) -> Intent {
    if is_stop(clause) {
        return Intent::Stop;
    }
    let w = words(clause);
    let mut leads: Vec<&[&str]> = CORRECTION_LEADS.to_vec();
    leads.sort_by_key(|l| std::cmp::Reverse(l.len()));
    for lead in leads {
        if w.len() > lead.len() && w[..lead.len()].iter().zip(lead.iter()).all(|(a, b)| a == b) {
            // Keep the user's original words after the lead.
            let rest: Vec<&str> = clause.split_whitespace().skip(lead.len()).collect();
            let rest = rest.join(" ");
            if is_stop(&rest) {
                return Intent::Stop;
            }
            return Intent::Correction(rest);
        }
    }
    Intent::Command(clause.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops() {
        for s in [
            "stop",
            "Stop.",
            "cancel",
            "no cancel",
            "wait wait",
            "okay never mind",
            "no no stop",
            "cancel that",
            "no",
        ] {
            assert_eq!(classify(s), Intent::Stop, "{s}");
        }
    }

    #[test]
    fn not_stops() {
        assert_eq!(classify("stop the music"), Intent::Command("stop the music".into()));
        assert_eq!(classify("open notepad"), Intent::Command("open notepad".into()));
        assert_eq!(classify("wait for the download"), Intent::Command("wait for the download".into()));
    }

    #[test]
    fn corrections() {
        assert_eq!(
            classify("no go to display instead"),
            Intent::Correction("go to display instead".into())
        );
        assert_eq!(classify("actually pick blue"), Intent::Correction("pick blue".into()));
        assert_eq!(classify("no i mean colors"), Intent::Correction("colors".into()));
    }
}
