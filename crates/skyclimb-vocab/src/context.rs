//! What the list gives the rest of the system: a bounded line of the most relevant entries for
//! the model prompt, and hot-word lines for a beam-search recogniser.

use super::lexicon::Lexicon;
use super::words::{Kind, Word};

/// Default bound on the context line, in characters.
pub const CONTEXT_CHARS: usize = 600;

const LEAD: &str = "The user's names and words (speech recognition may misspell them; read a word that sounds close as this one): ";

/// Order of relevance: entries the request mentions or nearly mentions, then the user's own
/// names, the user's other words, auto projects and names, auto apps.
fn rank(words: &[Word], lex: Option<&Lexicon>, recent: &str) -> Vec<usize> {
    let mut order: Vec<usize> = Vec::with_capacity(words.len());
    if let Some(lex) = lex
        && !recent.trim().is_empty()
    {
        for i in lex.mentioned(recent) {
            // The lexicon skips entries without letters; map back by written form.
            if let Some(j) = words.iter().position(|w| w.word == lex.word(i))
                && !order.contains(&j)
            {
                order.push(j);
            }
        }
    }
    let tiers: [&dyn Fn(&Word) -> bool; 4] = [
        &|w| !w.auto && w.kind == Kind::Name,
        &|w| !w.auto,
        &|w| w.auto && w.kind != Kind::App,
        &|w| w.auto,
    ];
    for t in tiers {
        for (j, w) in words.iter().enumerate() {
            if t(w) && !order.contains(&j) {
                order.push(j);
            }
        }
    }
    order
}

/// A compact line naming the most relevant entries, at most `max_chars` long, or None for an
/// empty list. `recent` is the request (or the last few clauses); `lex` is the built list, when
/// at hand, to find entries the request nearly mentions.
pub fn context_line(words: &[Word], lex: Option<&Lexicon>, recent: &str, max_chars: usize) -> Option<String> {
    if words.is_empty() || max_chars <= LEAD.len() + 4 {
        return None;
    }
    let mut line = String::from(LEAD);
    let mut n = 0;
    for j in rank(words, lex, recent) {
        let w = &words[j].word;
        let sep = if n == 0 { "" } else { ", " };
        if line.len() + sep.len() + w.len() + 1 > max_chars {
            continue;
        }
        line.push_str(sep);
        line.push_str(w);
        n += 1;
    }
    (n > 0).then(|| {
        line.push('.');
        line
    })
}

/// First-version shape: the user's words first, then auto ones, bounded.
pub fn prompt_line(words: &[Word]) -> Option<String> {
    context_line(words, None, "", CONTEXT_CHARS)
}

/// Phrases for a beam-search recogniser's hot-word list (`--hotwords FILE`, one per line), the
/// user's entries first: each written form, split where it changes case or meets a digit
/// ("UdaySinh" -> "Uday Sinh") when that differs, as the model writes words with spaces. At
/// most `max` lines.
pub fn hotword_lines(words: &[Word], max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: String| {
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if !s.is_empty() && out.len() < max && !out.iter().any(|o| o.eq_ignore_ascii_case(&s)) {
            out.push(s);
        }
    };
    for w in words.iter().filter(|w| !w.auto).chain(words.iter().filter(|w| w.auto)) {
        let plain: String = w
            .word
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '\'' { c } else { ' ' })
            .collect();
        push(plain.clone());
        push(split_camel(&plain));
    }
    out
}

/// "UdaySinh" -> "Uday Sinh", "portfolio26" -> "portfolio 26", "VS Code" unchanged.
pub fn split_camel(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut prev: Option<char> = None;
    for c in s.chars() {
        if let Some(p) = prev {
            let boundary = (p.is_ascii_lowercase() && c.is_ascii_uppercase())
                || (p.is_ascii_alphabetic() && c.is_ascii_digit())
                || (p.is_ascii_digit() && c.is_ascii_alphabetic());
            if boundary {
                out.push(' ');
            }
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Vec<Word> {
        vec![
            Word::new("skyclimb").with_auto(true).with_kind(Kind::Project),
            Word::new("Figma").with_auto(true).with_kind(Kind::App),
            Word::new("Rahul").with_kind(Kind::Name),
            Word::new("UdaySinh").with_kind(Kind::Name),
            Word::new("WeForms"),
        ]
    }

    #[test]
    fn the_line_puts_mentioned_and_own_words_first() {
        let ws = list();
        let line = prompt_line(&ws).unwrap();
        assert!(line.ends_with("Rahul, UdaySinh, WeForms, skyclimb, Figma."), "{line}");
        let lex = Lexicon::new(&ws);
        let line = context_line(&ws, Some(&lex), "open the sky climb repo", CONTEXT_CHARS).unwrap();
        assert!(line.contains(": skyclimb, Rahul"), "{line}");
        let short = context_line(&ws, None, "", LEAD.len() + 12).unwrap();
        assert!(short.len() <= LEAD.len() + 12, "{short}");
        assert!(short.ends_with("Rahul."), "{short}");
        assert!(prompt_line(&[]).is_none());
    }

    #[test]
    fn hot_word_lines() {
        let ws = list();
        let h = hotword_lines(&ws, 10);
        assert_eq!(
            h,
            vec!["Rahul", "UdaySinh", "Uday Sinh", "WeForms", "We Forms", "skyclimb", "Figma"]
        );
        assert_eq!(hotword_lines(&ws, 2).len(), 2);
        assert_eq!(split_camel("portfolio26"), "portfolio 26");
        assert_eq!(split_camel("VS Code"), "VS Code");
    }
}
