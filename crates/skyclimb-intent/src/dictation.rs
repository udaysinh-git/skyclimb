use super::*;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Edit {
    InsertText(String),
    Backspace(usize),
    Key(EditKey),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum EditKey {
    Undo,
    Select(usize),
    DeleteLastWord,
}

pub(crate) fn type_tail(s: &str) -> Option<&str> {
    let (head, tail) = s.trim().split_once(char::is_whitespace)?;
    (head.eq_ignore_ascii_case("type") && !tail.trim().is_empty()).then(|| tail.trim())
}
pub(crate) fn one_shot(s: &str) -> Option<Intent> {
    let text = Format::default().render(s);
    (!text.is_empty()).then_some(Intent::Edit {
        chunk_id: 0,
        op: Edit::InsertText(text),
    })
}

#[derive(Clone, Copy, Default)]
struct Format {
    space: bool,
    sentence: bool,
    case: Option<Case>,
}
#[derive(Clone, Copy)]
enum Case {
    Cap,
    Upper,
    Lower,
}

const SYMBOLS: &[(&str, &str)] = &[
    ("new paragraph", "\n\n"),
    ("new line", "\n"),
    ("next line", "\n"),
    ("line break", "\n"),
    ("comma", ","),
    ("full stop", "."),
    ("fullstop", "."),
    ("period", "."),
    ("question mark", "?"),
    ("exclamation mark", "!"),
    ("exclamation point", "!"),
    ("exclamation sign", "!"),
    ("colon", ":"),
    ("semicolon", ";"),
    ("semi colon", ";"),
    ("open quote", "“"),
    ("close quote", "”"),
    ("open double quote", "“"),
    ("close double quote", "”"),
    ("open single quote", "‘"),
    ("close single quote", "’"),
    ("open bracket", "("),
    ("close bracket", ")"),
    ("open parenthesis", "("),
    ("close parenthesis", ")"),
    ("open square bracket", "["),
    ("close square bracket", "]"),
    ("dash", "-"),
    ("hyphen", "-"),
    ("minus", "-"),
    ("plus", "+"),
    ("equals", "="),
    ("underscore", "_"),
    ("at the rate of", "@"),
    ("at the rate", "@"),
    ("at rate", "@"),
    ("at sign", "@"),
    ("dot", "."),
    ("point", "."),
    ("forward slash", "/"),
    ("slash", "/"),
    ("backslash", "\\"),
    ("ampersand", "&"),
    ("apostrophe", "'"),
    ("percent", "%"),
    ("per cent", "%"),
    ("hash", "#"),
    ("rupee sign", "₹"),
    ("rupees", "₹"),
    ("dollar sign", "$"),
    ("star", "*"),
];

fn starts(words: &[&str], phrase: &str) -> bool {
    let mut it = words.iter();
    phrase
        .split_whitespace()
        .all(|part| it.next().is_some_and(|w| w.eq_ignore_ascii_case(part)))
}
impl Format {
    fn render(&mut self, s: &str) -> String {
        let mut out = String::new();
        let tokens = s.split_whitespace().collect::<Vec<_>>();
        let normalized = s.to_ascii_lowercase();
        let numbers = normalized.split_whitespace().collect::<Vec<_>>();
        let mut words = tokens.as_slice();
        while let Some((&first, rest)) = words.split_first() {
            let lower = first.to_lowercase();
            if starts(words, "no space") {
                self.space = false;
                words = &words[2..];
                continue;
            }
            if starts(words, "all caps") || starts(words, "no caps") || lower == "cap" {
                self.case = Some(match lower.as_str() {
                    "all" => Case::Upper,
                    "no" => Case::Lower,
                    _ => Case::Cap,
                });
                words = &words[if lower == "cap" { 1 } else { 2 }..];
                continue;
            }
            if let Some(&(phrase, symbol)) = SYMBOLS
                .iter()
                .find(|(p, _)| p.split_whitespace().next() == Some(lower.as_str()) && starts(words, p))
            {
                let open = phrase.starts_with("open ") || matches!(symbol, "₹" | "$" | "#");
                let end = matches!(
                    phrase,
                    "period"
                        | "full stop"
                        | "fullstop"
                        | "question mark"
                        | "exclamation point"
                        | "exclamation mark"
                        | "exclamation sign"
                        | "new paragraph"
                        | "new line"
                        | "next line"
                        | "line break"
                );
                if open && self.space {
                    out.push(' ')
                }
                out.push_str(symbol);
                self.space = (end && !symbol.starts_with('\n')) || phrase.starts_with("close ") || matches!(symbol, "," | ";" | ":" | "%");
                self.sentence |= end;
                words = &words[phrase.split_whitespace().count()..];
                continue;
            }
            let mut token;
            if lower == "literal" && !rest.is_empty() {
                token = rest[0].to_string();
                words = &rest[1..]
            } else if let Some((n, len)) = hands::spoken(&numbers[tokens.len() - words.len()..], false) {
                token = n.to_string();
                words = &words[len..];
                if n < 10 {
                    while let Some(w) = words.first()
                        && let Some(d) = hands::digit(&w.to_ascii_lowercase(), false)
                    {
                        token.push_str(&d.to_string());
                        words = &words[1..]
                    }
                }
            } else {
                token = first.to_owned();
                words = rest
            }
            if self.space && !token.starts_with([',', '.', ':', ';', '!', '?']) {
                out.push(' ')
            }
            match self.case.take().or(self.sentence.then_some(Case::Cap)) {
                Some(Case::Upper) => out.push_str(&token.to_uppercase()),
                Some(Case::Lower) => out.push_str(&token.to_lowercase()),
                Some(Case::Cap) => {
                    let mut chars = token.chars();
                    if let Some(ch) = chars.next() {
                        out.extend(ch.to_uppercase());
                        out.push_str(chars.as_str())
                    }
                }
                None => out.push_str(&token),
            }
            self.space = true;
            self.sentence = token.ends_with(['.', '?', '!']);
        }
        out
    }
}

#[derive(Default)]
pub(crate) struct Dictation {
    pub active: bool,
    next: u64,
    format: Format,
    history: Vec<(u64, usize, Format)>,
}
/// V-3: what always stops while dictating, and is never typed: "stop", "stop it", "cancel"...
/// `words` is the clause lower-cased, single-spaced, without end punctuation.
pub(crate) fn is_stop_family(words: &str) -> bool {
    matches!(
        words,
        "stop" | "stop it" | "stop stop" | "stop that" | "stop now" | "cancel" | "cancel it" | "cancel cancel" | "abort"
    )
}

impl Dictation {
    pub fn has_chunk(&self) -> bool {
        !self.history.is_empty()
    }
    pub fn forget(&mut self) {
        self.history.clear();
        self.format = Format::default()
    }
    pub fn clear(&mut self) {
        self.active = false;
        self.history.clear();
        self.format = Format::default()
    }
    pub fn accept(&mut self, i: &mut Intent) {
        match i {
            Intent::Control { action: Control::Dictate } => {
                self.clear();
                self.active = true
            }
            Intent::Control {
                action: Control::EndDictation | Control::Stop | Control::Sleep | Control::MicOff,
            } => self.clear(),
            Intent::Edit {
                chunk_id,
                op: Edit::InsertText(text),
            } => {
                self.clear();
                self.history.push((self.next + 1, text.graphemes(true).count(), Format::default()));
                self.next += 1;
                *chunk_id = self.next
            }
            _ => self.clear(),
        }
    }
    // Called only on committed clauses. The caller serializes execution and
    // invalidates the session if a chunk fails or the destination changes.
    pub fn commit(&mut self, raw: &str) -> Option<Intent> {
        let control = |action| Some(Intent::Control { action });
        let edit = |chunk_id, op| Some(Intent::Edit { chunk_id, op });
        let s = hands::words(raw);
        match s.as_str() {
            w if is_stop_family(w) => {
                self.clear();
                return control(Control::Stop);
            }
            "stop dictating" | "stop dictation" | "end dictation" | "command mode" => {
                self.clear();
                return control(Control::EndDictation);
            }
            "scratch that" | "delete that" | "strike that" | "select that" => {
                let Some(&(id, count, prior)) = self.history.last() else {
                    return control(Control::NothingToScratch);
                };
                if s == "select that" {
                    self.history.clear();
                    self.format = Format::default();
                    return edit(id, Edit::Key(EditKey::Select(count)));
                }
                self.history.pop();
                self.format = prior;
                return edit(id, Edit::Backspace(count));
            }
            "undo that" | "delete the last word" => {
                self.history.clear();
                self.format = Format::default();
                self.next += 1;
                return edit(
                    self.next,
                    Edit::Key(if s == "undo that" { EditKey::Undo } else { EditKey::DeleteLastWord }),
                );
            }
            _ => {}
        }
        let prior = self.format;
        let text = self.format.render(type_tail(raw).unwrap_or(raw));
        if text.is_empty() {
            return None;
        }
        self.next += 1;
        if self.history.len() == 64 {
            self.history.remove(0);
        }
        self.history.push((self.next, text.graphemes(true).count(), prior));
        edit(self.next, Edit::InsertText(text))
    }
}
