//! Tokens and the word lists the passes share.

/// One spoken word. `pause` marks punctuation, a dropped filler or a dropped
/// repeat right before the word: a place where the speaker broke off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tok {
    pub w: String,
    pub pause: bool,
}

impl Tok {
    pub fn new(w: &str, pause: bool) -> Self {
        Self { w: w.to_string(), pause }
    }
}

/// Lowercases and splits a transcript. Keeps apostrophes inside words and
/// records punctuation as a pause before the next word.
pub fn tokenize(text: &str) -> (Vec<Tok>, bool) {
    let mut out: Vec<Tok> = Vec::new();
    let mut cur = String::new();
    let mut pause = false;
    let mut question = false;
    let flush = |cur: &mut String, out: &mut Vec<Tok>, pause: &mut bool| {
        let w = cur.trim_matches('\'');
        if !w.is_empty() {
            out.push(Tok::new(w, *pause));
            *pause = false;
        }
        cur.clear();
    };
    for c in text.chars() {
        if c.is_alphanumeric() {
            cur.extend(c.to_lowercase());
            question = false;
        } else if c == '\'' || c == '\u{2019}' {
            cur.push('\'');
        } else {
            flush(&mut cur, &mut out, &mut pause);
            match c {
                ',' | '.' | ';' | ':' | '-' | '\u{2013}' | '\u{2014}' | '\u{2026}' | '!' => pause = !out.is_empty(),
                '?' => {
                    pause = !out.is_empty();
                    question = true;
                }
                _ => {}
            }
        }
    }
    flush(&mut cur, &mut out, &mut pause);
    (out, question)
}

pub fn join(words: &[Tok]) -> String {
    let mut s = String::new();
    for t in words {
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(&t.w);
    }
    s
}

/// Does `phrase` (space separated) occur in `toks` at `i`?
pub fn at(toks: &[Tok], i: usize, phrase: &str) -> bool {
    let mut n = 0;
    for p in phrase.split(' ') {
        match toks.get(i + n) {
            Some(t) if t.w == p => n += 1,
            _ => return false,
        }
    }
    true
}

pub fn words_at(words: &[&str], i: usize, phrase: &str) -> Option<usize> {
    let mut n = 0;
    for p in phrase.split(' ') {
        if words.get(i + n) != Some(&p) {
            return None;
        }
        n += 1;
    }
    Some(n)
}

/// Longest phrase from `list` at `i`, returning its index and length in words.
pub fn longest(toks: &[Tok], i: usize, list: &[&str]) -> Option<(usize, usize)> {
    list.iter()
        .enumerate()
        .filter(|(_, p)| at(toks, i, p))
        .map(|(k, p)| (k, p.split(' ').count()))
        .max_by_key(|&(_, n)| n)
}

pub fn longest_words(words: &[&str], i: usize, list: &[&str]) -> Option<(usize, usize)> {
    list.iter()
        .enumerate()
        .filter_map(|(k, p)| words_at(words, i, p).map(|n| (k, n)))
        .max_by_key(|&(_, n)| n)
}

/// Words that only connect: skipped when lining a repair up with what it repairs.
pub fn function(w: &str) -> bool {
    matches!(
        w,
        "the" | "a" | "an" | "to" | "on" | "in" | "into" | "onto" | "at" | "of" | "over" | "this" | "that" | "it" | "my" | "for"
    )
}

/// Names a request may use for an app that the grammar does not list itself.
const EXTRA_APPS: &[&str] = &[
    "microsoft edge",
    "vs code",
    "visual studio code",
    "gmail",
    "youtube",
    "notion",
    "telegram",
    "vlc",
    "steam",
];

/// Applications the grammar knows (`skyclimb_intent::known_apps`, one list kept there), plus
/// common ones a request may name. Multi-word names are matched as phrases; the first word also
/// counts as an app word.
pub fn apps() -> &'static [&'static str] {
    static ALL: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let mut v: Vec<&'static str> = skyclimb_intent::known_apps().to_vec();
        for a in EXTRA_APPS {
            if !v.contains(a) {
                v.push(a);
            }
        }
        v
    })
}

/// Words that name an app on their own. Excludes generic words such as
/// "settings" or "word" that are too common to anchor a repair.
pub fn app_word(w: &str) -> bool {
    matches!(
        w,
        "chrome"
            | "edge"
            | "firefox"
            | "brave"
            | "opera"
            | "notepad"
            | "vscode"
            | "terminal"
            | "powershell"
            | "calculator"
            | "excel"
            | "outlook"
            | "powerpoint"
            | "teams"
            | "slack"
            | "discord"
            | "spotify"
            | "zoom"
            | "explorer"
            | "whatsapp"
            | "obsidian"
            | "figma"
            | "onedrive"
            | "onenote"
            | "chatgpt"
            | "postman"
            | "gmail"
            | "youtube"
            | "notion"
            | "telegram"
            | "vlc"
            | "steam"
    )
}

pub fn ordinal(w: &str) -> Option<usize> {
    Some(match w {
        "first" | "1st" => 1,
        "second" | "2nd" => 2,
        "third" | "3rd" => 3,
        "fourth" | "4th" => 4,
        "fifth" | "5th" => 5,
        "sixth" | "6th" => 6,
        "seventh" | "7th" => 7,
        "eighth" | "8th" => 8,
        "ninth" | "9th" => 9,
        "tenth" | "10th" => 10,
        _ => return None,
    })
}

pub fn number(w: &str) -> bool {
    (!w.is_empty() && w.chars().all(|c| c.is_ascii_digit()))
        || matches!(
            w,
            "zero"
                | "two"
                | "three"
                | "four"
                | "five"
                | "six"
                | "seven"
                | "eight"
                | "nine"
                | "ten"
                | "eleven"
                | "twelve"
                | "thirteen"
                | "fourteen"
                | "fifteen"
                | "sixteen"
                | "seventeen"
                | "eighteen"
                | "nineteen"
                | "twenty"
                | "thirty"
                | "forty"
                | "fifty"
                | "sixty"
                | "seventy"
                | "eighty"
                | "ninety"
                | "hundred"
        )
}

pub fn direction(w: &str) -> bool {
    matches!(
        w,
        "left" | "right" | "top" | "bottom" | "center" | "centre" | "middle" | "upper" | "lower" | "up" | "down"
    )
}

/// Verbs that start a desktop command or a task.
pub fn verb(w: &str) -> bool {
    matches!(
        w,
        "open"
            | "close"
            | "minimize"
            | "minimise"
            | "maximize"
            | "maximise"
            | "restore"
            | "move"
            | "put"
            | "snap"
            | "shift"
            | "send"
            | "push"
            | "switch"
            | "launch"
            | "start"
            | "scroll"
            | "type"
            | "write"
            | "copy"
            | "paste"
            | "save"
            | "delete"
            | "search"
            | "find"
            | "show"
            | "hide"
            | "click"
            | "select"
            | "mute"
            | "unmute"
            | "play"
            | "pause"
            | "turn"
            | "set"
            | "zoom"
            | "shove"
            | "drag"
            | "kill"
            | "quit"
            | "exit"
            | "focus"
            | "tile"
            | "split"
            | "swap"
            | "undo"
            | "redo"
            | "go"
            | "bring"
            | "take"
            | "make"
            | "read"
            | "reply"
            | "summarize"
            | "explain"
            | "rename"
            | "create"
            | "add"
            | "remove"
            | "increase"
            | "decrease"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Direction,
    Ordinal,
    Number,
    App,
    Verb,
    Other,
}

/// The slot kind a word fills. A correction replaces the last word of the same kind.
pub fn class(w: &str, extra_apps: &[String]) -> Class {
    if direction(w) {
        Class::Direction
    } else if ordinal(w).is_some() {
        Class::Ordinal
    } else if number(w) {
        Class::Number
    } else if app_word(w) || extra_apps.iter().any(|a| a == w) {
        Class::App
    } else if verb(w) {
        Class::Verb
    } else {
        Class::Other
    }
}
