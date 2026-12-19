//! The correction pass: recognised runs of one to four words are compared with the list by sound
//! (the phonetic key and its weighted edit distance) and by spelling (letter edit distance), and
//! a close match is rewritten to the written form.
//!
//! It prefers leaving text alone. Command and function words (the intent grammar's vocabulary)
//! never take part in a match. A single everyday English word is never rewritten unless the user
//! listed that exact form as how the entry sounds. A run made only of everyday words needs a near
//! exact match to a long entry the user typed. Short entries need an exact sound match, and
//! entries added from this computer need a closer match than the user's own.

use std::collections::HashSet;
use std::sync::OnceLock;

use super::phonetic::{self, distance, letter_distance};
use super::words::{Kind, Word, letters};

const COMMON_TXT: &str = include_str!("data/common.txt");
const COMMANDS_TXT: &str = include_str!("data/commands.txt");
/// About 40 000 dictionary words (SCOWL via the en_US Hunspell dictionary; see the licence file
/// next to it).
const ENGLISH_TXT: &str = include_str!("data/english.txt");

/// Longest run of recognised words compared with an entry.
pub const MAX_RUN: usize = 4;

fn word_set(text: &'static str) -> HashSet<String> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .flat_map(str::split_whitespace)
        .map(letters)
        .filter(|w| !w.is_empty())
        .collect()
}

/// Everyday words: the short hand-made list and the command words.
fn everyday_set() -> &'static HashSet<String> {
    static S: OnceLock<HashSet<String>> = OnceLock::new();
    S.get_or_init(|| {
        let mut s = word_set(COMMON_TXT);
        s.extend(word_set(COMMANDS_TXT));
        s
    })
}

fn dictionary_set() -> &'static HashSet<String> {
    static S: OnceLock<HashSet<String>> = OnceLock::new();
    S.get_or_init(|| word_set(ENGLISH_TXT))
}

fn command_set() -> &'static HashSet<String> {
    static S: OnceLock<HashSet<String>> = OnceLock::new();
    S.get_or_init(|| word_set(COMMANDS_TXT))
}

/// A command or function word (lower-case letters): never part of a correction.
pub fn is_command_word(w: &str) -> bool {
    command_set().contains(w)
}

/// An English word or a command word (lower-case letters), including plural, past and -ing
/// forms: on its own it is taken as meant.
pub fn is_common(w: &str) -> bool {
    in_set(w, everyday_set()) || in_set(w, dictionary_set())
}

/// A dictionary word (lower-case letters), including plural, past and -ing forms.
pub fn is_english(w: &str) -> bool {
    is_common(w)
}

/// An everyday word or command word (the short list, not the whole dictionary): "Python" and
/// "Blender" are dictionary words but still worth a list entry as app names; "Settings" is not.
/// Command words that are not dictionary words are app names ("figma", "skyclimb").
pub fn is_everyday(w: &str) -> bool {
    in_set(w, common_txt_set()) || (in_set(w, command_set()) && in_set(w, dictionary_set())) || (w.len() <= 3 && is_command_word(w))
}

fn common_txt_set() -> &'static HashSet<String> {
    static S: OnceLock<HashSet<String>> = OnceLock::new();
    S.get_or_init(|| word_set(COMMON_TXT))
}

fn in_set(w: &str, c: &HashSet<String>) -> bool {
    let has = |s: &str| c.contains(s);
    if has(w) {
        return true;
    }
    for suf in ["s", "es", "ed", "d", "ing", "ly", "er", "ers", "est", "ies"] {
        let Some(base) = w.strip_suffix(suf) else { continue };
        if base.len() < 3 {
            continue;
        }
        if has(base) {
            return true;
        }
        if matches!(suf, "ing" | "ed" | "er" | "est") {
            // "making" -> "make", "running" -> "run"
            let b = base.as_bytes();
            if has(&format!("{base}e")) || (b.len() >= 2 && b[b.len() - 1] == b[b.len() - 2] && has(&base[..base.len() - 1])) {
                return true;
            }
        }
        if suf == "ies" && has(&format!("{base}y")) {
            return true;
        }
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// Command or function word, punctuation only: ends a run.
    Hard,
    /// Everyday word.
    Common,
    /// Anything else (a likely name).
    Free,
    /// Holds digits: only an exact letter match takes it.
    Digit,
}

struct Tok {
    class: Class,
    letters: (usize, usize),
    phones: (usize, usize),
}

/// One spelling of an entry, ready to compare.
#[derive(Clone, Debug)]
struct Form {
    letters: Vec<u8>,
    phones: Vec<u8>,
    /// A sounds-like form the user gave (stronger evidence than the written form).
    given: bool,
    /// The user typed a sounds-like form with exactly these letters ("agent deck" for
    /// "agentdeck"): a run that spells it may hold command or everyday words.
    typed: bool,
}

#[derive(Clone, Debug)]
struct Entry {
    word: String,
    kind: Kind,
    auto: bool,
    forms: Vec<Form>,
    /// Phones of the written form.
    len: usize,
    /// The written form is itself a dictionary word ("earshot").
    dictionary: bool,
}

/// The list, ready for matching. Build once per change of the list.
#[derive(Clone, Debug, Default)]
pub struct Lexicon {
    entries: Vec<Entry>,
    /// Shortest and longest phone count over all forms, for a quick length filter.
    span: (usize, usize),
}

/// One rewrite.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    /// The words as recognised ("uday singh").
    pub heard: String,
    /// The written form they became ("UdaySinh").
    pub word: String,
    /// Index of the first recognised word (whitespace-separated) and how many were replaced.
    pub start: usize,
    pub len: usize,
    /// 0..1; 1 is an exact spelling match.
    pub confidence: f32,
    pub kind: Kind,
    pub auto: bool,
}

/// The output of `correct`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Corrected {
    pub text: String,
    pub edits: Vec<Edit>,
}

/// A rewrite in the shape of the first version (`mywords::Fix`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fix {
    pub heard: String,
    pub word: String,
}

#[derive(Clone, Copy, Debug)]
struct Cand {
    start: usize,
    len: usize,
    entry: usize,
    conf: f32,
    /// Phone distance per phone of the entry, in thousandths.
    nd: u32,
    /// Exact letters: blocks other matches but changes nothing when the text already reads so.
    exact: bool,
}

/// Splits a recognised word into leading punctuation, the word, and what trails it (punctuation
/// and a possessive "'s").
fn split_tok(t: &str) -> (&str, &str, &str) {
    let start = t.find(|c: char| c.is_alphanumeric()).unwrap_or(t.len());
    let end = t
        .rfind(|c: char| c.is_alphanumeric())
        .map_or(start, |i| i + t[i..].chars().next().map_or(1, char::len_utf8));
    let mut core = &t[start..end.max(start)];
    let mut tail_from = end.max(start);
    for poss in ["'s", "\u{2019}s"] {
        if core.len() > poss.len() + 2 && core.ends_with(poss) {
            core = &core[..core.len() - poss.len()];
            tail_from = start + core.len();
            break;
        }
    }
    (&t[..start], core, &t[tail_from..])
}

fn form(text: &str, given: bool) -> Option<Form> {
    let l = letters(text).into_bytes();
    let p = phonetic::key(text);
    (!l.is_empty() && !p.is_empty()).then_some(Form {
        letters: l,
        phones: p,
        given,
        typed: given,
    })
}

/// Largest weighted phone distance accepted for an entry whose written form has `len` phones.
fn max_dist(len: usize, auto: bool, given: bool) -> f32 {
    let base = if auto {
        match len {
            0..=4 => 0.0,
            5..=7 => 0.5,
            _ => 0.9,
        }
    } else {
        match len {
            0..=3 => 0.0,
            4..=5 => 0.7,
            6..=8 => 1.2,
            _ => (0.15 * len as f32).min(2.2),
        }
    };
    if given && len > 3 { base + 0.3 } else { base }
}

impl Lexicon {
    pub fn new(words: &[Word]) -> Lexicon {
        let mut entries = Vec::with_capacity(words.len());
        let mut span = (usize::MAX, 0);
        for w in words {
            let Some(written) = form(&w.word, false) else { continue };
            let len = written.phones.len();
            let mut forms = vec![written];
            for s in &w.sounds_like {
                let Some(f) = form(s, !w.auto) else { continue };
                match forms.iter_mut().find(|x| x.letters == f.letters) {
                    Some(x) => x.typed |= f.typed,
                    None => forms.push(f),
                }
            }
            let dictionary = is_common(&letters(&w.word));
            for f in &forms {
                span.0 = span.0.min(f.phones.len());
                span.1 = span.1.max(f.phones.len());
            }
            entries.push(Entry {
                word: w.word.clone(),
                kind: w.kind,
                auto: w.auto,
                forms,
                len,
                dictionary,
            });
        }
        Lexicon { entries, span }
    }

    /// From the settings crate's word fields without converting first.
    pub fn from_parts<'a>(words: impl IntoIterator<Item = (&'a str, &'a [String], bool)>) -> Lexicon {
        let ws: Vec<Word> = words.into_iter().map(|(w, s, a)| Word::from_parts(w, s, a)).collect();
        Lexicon::new(&ws)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The written form of entry `i`.
    pub fn word(&self, i: usize) -> &str {
        &self.entries[i].word
    }

    /// The text with close matches rewritten, and the rewrites (first-version shape).
    pub fn correct(&self, text: &str) -> (String, Vec<Fix>) {
        let c = correct(text, self);
        let fixes = c
            .edits
            .iter()
            .map(|e| Fix {
                heard: e.heard.clone(),
                word: e.word.clone(),
            })
            .collect();
        (c.text, fixes)
    }

    /// Entries that the text mentions or nearly mentions (a looser test than `correct`), best
    /// first, for picking model context.
    pub fn mentioned(&self, text: &str) -> Vec<usize> {
        let mut c = Vec::new();
        self.scan(text, true, &mut c);
        c.sort_by(|a, b| b.conf.total_cmp(&a.conf));
        let mut out: Vec<usize> = Vec::new();
        for x in c {
            if !out.contains(&x.entry) {
                out.push(x.entry);
            }
        }
        out
    }

    fn tokens(text: &str, lbuf: &mut Vec<u8>, pbuf: &mut Vec<u8>) -> Vec<Tok> {
        let mut toks = Vec::new();
        let mut spoken = Vec::new();
        let mut own = Vec::new();
        for orig in text.split_whitespace() {
            let (_, core, _) = split_tok(orig);
            let l0 = lbuf.len();
            lbuf.extend(core.bytes().filter(u8::is_ascii_alphanumeric).map(|b| b.to_ascii_lowercase()));
            let plain = &lbuf[l0..];
            let class = if plain.is_empty() {
                Class::Hard
            } else if plain.iter().any(u8::is_ascii_digit) {
                Class::Digit
            } else {
                let s = std::str::from_utf8(plain).unwrap_or("");
                if is_command_word(s) {
                    Class::Hard
                } else if is_common(s) {
                    Class::Common
                } else {
                    Class::Free
                }
            };
            let p0 = pbuf.len();
            spoken.clear();
            phonetic::spoken_letters(core, &mut spoken);
            own.clear();
            for part in spoken.split(|b| *b == b' ') {
                phonetic::encode(part, &mut own);
            }
            pbuf.extend_from_slice(&own);
            toks.push(Tok {
                class,
                letters: (l0, lbuf.len()),
                phones: (p0, pbuf.len()),
            });
        }
        toks
    }

    /// Candidate matches in `text`. `loose` relaxes the gates (model context only).
    fn scan(&self, text: &str, loose: bool, out: &mut Vec<Cand>) {
        if self.entries.is_empty() {
            return;
        }
        let mut lbuf = Vec::with_capacity(text.len());
        let mut pbuf = Vec::with_capacity(text.len());
        let toks = Self::tokens(text, &mut lbuf, &mut pbuf);
        let mut sl: Vec<u8> = Vec::with_capacity(64);
        let mut sp: Vec<u8> = Vec::with_capacity(64);
        // Runs stop at punctuation. Command words may sit in a run, but such a run only matches
        // a sounds-like form the user typed, letter for letter ("agent deck").
        let empty = |t: &Tok| t.letters.0 == t.letters.1;
        for start in 0..toks.len() {
            if empty(&toks[start]) {
                continue;
            }
            sl.clear();
            sp.clear();
            let mut run = Run {
                start,
                len: 0,
                all_common: true,
                digit: false,
                hard: false,
                first: toks[start].class,
            };
            for len in 1..=MAX_RUN {
                let end = start + len;
                if end > toks.len() || empty(&toks[end - 1]) {
                    break;
                }
                let t = &toks[end - 1];
                sl.extend_from_slice(&lbuf[t.letters.0..t.letters.1]);
                for &p in &pbuf[t.phones.0..t.phones.1] {
                    if sp.last() != Some(&p) {
                        sp.push(p);
                    }
                }
                run.len = len;
                run.all_common &= t.class == Class::Common;
                run.digit |= t.class == Class::Digit;
                run.hard |= t.class == Class::Hard && !loose;
                // A run already longer than any entry cannot match.
                if sp.len() > self.span.1 + 3 && !loose {
                    break;
                }
                self.match_run(&run, &sl, &sp, loose, out);
            }
        }
    }

    fn match_run(&self, run: &Run, sl: &[u8], sp: &[u8], loose: bool, out: &mut Vec<Cand>) {
        let (start, len, first) = (run.start, run.len, run.first);
        let hl = sp.len();
        for (ei, e) in self.entries.iter().enumerate() {
            let mut best: Option<Cand> = None;
            for f in &e.forms {
                // Same letters. A run with a command word needs a form the user typed that way;
                // everyday words joined into a dictionary word ("ear shot") stay apart unless
                // the user typed them.
                let joins_everyday = run.all_common && len >= 2 && e.dictionary;
                if sl == f.letters.as_slice() && (f.typed || !(run.hard || joins_everyday)) {
                    best = Some(Cand {
                        start,
                        len,
                        entry: ei,
                        conf: 1.0,
                        nd: 0,
                        exact: true,
                    });
                    break;
                }
                if run.hard || run.digit || hl == 0 {
                    continue;
                }
                // A single everyday word is taken as meant.
                if len == 1 && first == Class::Common && !loose {
                    continue;
                }
                let fl = f.phones.len();
                let elen = e.len.max(1);
                let mut maxd = max_dist(elen, e.auto && !loose, f.given);
                let mut ratio: f32 = if e.auto && !loose {
                    0.12
                } else if f.given {
                    0.27
                } else {
                    0.22
                };
                let mut exact_sound_only = false;
                if run.all_common && !loose {
                    if elen < 6 {
                        continue;
                    }
                    if e.auto {
                        // Everyday words that sound exactly like a long app name ("pie charm").
                        if len < 2 {
                            continue;
                        }
                        exact_sound_only = true;
                    }
                    // At most one vowel off: "day sing" is not "UdaySinh".
                    maxd = maxd.min(0.25);
                    ratio = ratio.min(0.15);
                }
                if loose {
                    maxd = maxd.max(0.5) + 0.6;
                    ratio += 0.12;
                }
                if (hl as f32 - fl as f32).abs() * 0.35 > maxd {
                    continue;
                }
                let d = distance(&f.phones, sp, maxd);
                if d > maxd || d / fl.max(1) as f32 > ratio || (exact_sound_only && d > 0.0) {
                    continue;
                }
                let longest = sl.len().max(f.letters.len());
                let ld = letter_distance(&f.letters, sl, longest);
                let sim = 1.0 - ld as f32 / longest.max(1) as f32;
                let floor = if e.auto && !loose { 0.6 } else { 0.34 };
                if sim < floor && !loose {
                    continue;
                }
                // Short entries: same sound, a likely name, most letters right.
                if elen <= 3 && !loose && (d > 0.0 || len != 1 || first != Class::Free || sim < 0.5) {
                    continue;
                }
                let conf = 0.8 * (1.0 - d / fl.max(hl).max(1) as f32) + 0.2 * sim;
                let min_conf = if e.auto { 0.85 } else { 0.7 };
                if conf < min_conf && !loose {
                    continue;
                }
                let nd = ((d / elen as f32) * 1000.0).round() as u32;
                if best.is_none_or(|b| nd < b.nd || (nd == b.nd && conf > b.conf)) {
                    best = Some(Cand {
                        start,
                        len,
                        entry: ei,
                        conf,
                        nd,
                        exact: false,
                    });
                }
            }
            if let Some(b) = best {
                out.push(b);
            }
        }
    }
}

/// A run of recognised words being compared.
struct Run {
    start: usize,
    len: usize,
    /// Every word is an everyday word.
    all_common: bool,
    digit: bool,
    /// Holds a command word.
    hard: bool,
    first: Class,
}

/// Rewrites close matches of the list in `text` (one recognised clause). Changes nothing when
/// unsure; the edits say what changed and how sure the match was.
pub fn correct(text: &str, lex: &Lexicon) -> Corrected {
    let unchanged = || Corrected {
        text: text.to_string(),
        edits: Vec::new(),
    };
    if lex.entries.is_empty() || text.trim().is_empty() {
        return unchanged();
    }
    let mut cands: Vec<Cand> = Vec::new();
    lex.scan(text, false, &mut cands);
    if cands.is_empty() {
        return unchanged();
    }
    // Closest sound first (exact spellings lead). When a longer run sounds as close, it wins:
    // its extra word cost nothing, so it is part of the name ("you day sinh"). Then confidence,
    // then the longer entry.
    cands.sort_by(|a, b| {
        b.exact
            .cmp(&a.exact)
            .then(a.nd.cmp(&b.nd))
            .then(b.len.cmp(&a.len))
            .then(b.conf.total_cmp(&a.conf))
            .then(lex.entries[b.entry].len.cmp(&lex.entries[a.entry].len))
    });
    let toks: Vec<&str> = text.split_whitespace().collect();
    let mut taken = vec![false; toks.len()];
    let mut chosen: Vec<Cand> = Vec::new();
    for c in cands {
        let r = c.start..c.start + c.len;
        if taken[r.clone()].iter().any(|t| *t) {
            continue;
        }
        taken[r].iter_mut().for_each(|t| *t = true);
        chosen.push(c);
    }
    chosen.sort_by_key(|c| c.start);
    let mut out: Vec<String> = Vec::with_capacity(toks.len());
    let mut edits = Vec::new();
    let mut i = 0;
    for c in chosen {
        out.extend(toks[i..c.start].iter().map(|s| s.to_string()));
        i = c.start + c.len;
        let run = &toks[c.start..i];
        let e = &lex.entries[c.entry];
        let (lead, _, _) = split_tok(run[0]);
        let (_, _, tail) = split_tok(run[run.len() - 1]);
        let heard: Vec<&str> = run.iter().map(|t| split_tok(t).1).collect();
        let heard = heard.join(" ");
        // Already reads as the entry, word for word in any case: leave it as said.
        let same_words = heard.split_whitespace().map(letters).eq(e.word.split_whitespace().map(letters));
        if same_words || heard == e.word {
            out.extend(run.iter().map(|s| s.to_string()));
            continue;
        }
        out.push(format!("{lead}{}{tail}", e.word));
        edits.push(Edit {
            heard,
            word: e.word.clone(),
            start: c.start,
            len: c.len,
            confidence: (c.conf * 100.0).round() / 100.0,
            kind: e.kind,
            auto: e.auto,
        });
    }
    if edits.is_empty() {
        return unchanged();
    }
    out.extend(toks[i..].iter().map(|s| s.to_string()));
    Corrected {
        text: out.join(" "),
        edits,
    }
}

/// The run of words in `text` that sounds most like `written` (for "that's spelled ..."):
/// (first word index, word count, phone distance). Looser than `correct`: the user said which
/// word was wrong. None when nothing is close.
pub fn closest_run(text: &str, written: &str) -> Option<(usize, usize, f32)> {
    let target = phonetic::key(written);
    let tl = letters(written).into_bytes();
    if target.is_empty() {
        return None;
    }
    let mut lbuf = Vec::new();
    let mut pbuf = Vec::new();
    let toks = Lexicon::tokens(text, &mut lbuf, &mut pbuf);
    let limit = (0.3 * target.len() as f32).max(1.0);
    let mut best: Option<(usize, usize, f32)> = None;
    let mut sp = Vec::new();
    let mut sl = Vec::new();
    for start in 0..toks.len() {
        if toks[start].letters.0 == toks[start].letters.1 {
            continue;
        }
        sp.clear();
        sl.clear();
        for len in 1..=MAX_RUN {
            let end = start + len;
            if end > toks.len() || toks[end - 1].letters.0 == toks[end - 1].letters.1 {
                break;
            }
            let t = &toks[end - 1];
            sl.extend_from_slice(&lbuf[t.letters.0..t.letters.1]);
            for &p in &pbuf[t.phones.0..t.phones.1] {
                if sp.last() != Some(&p) {
                    sp.push(p);
                }
            }
            let d = if sl == tl { 0.0 } else { distance(&target, &sp, limit) };
            // Prefer the closer run; on a tie the shorter one.
            if d <= limit && best.is_none_or(|(_, bl, bd)| d < bd - 1e-4 || ((d - bd).abs() < 1e-4 && len < bl)) {
                best = Some((start, len, d));
            }
        }
    }
    best
}

/// Words of `text` by whitespace with their punctuation split off: (lead, word, tail).
pub fn split_word(t: &str) -> (&str, &str, &str) {
    split_tok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lex() -> Lexicon {
        Lexicon::new(&[
            Word::new("UdaySinh").with_kind(Kind::Name),
            Word::new("skyclimb").with_auto(true).with_kind(Kind::Project),
            Word::new("Discord").with_auto(true).with_kind(Kind::App),
            Word::new("Rahul").with_sounds(&["rahool"]).with_kind(Kind::Name),
            Word::new("portfolio26").with_auto(true).with_kind(Kind::Project),
            Word::new("Shreyas").with_kind(Kind::Name),
            Word::new("Vikram").with_kind(Kind::Name),
            Word::new("Zeev").with_kind(Kind::Project),
        ])
    }

    #[test]
    fn names_heard_wrong_are_written_right() {
        let l = lex();
        for (heard, want) in [
            ("search up uday singh on github", "search up UdaySinh on github"),
            ("search up udaysin", "search up UdaySinh"),
            ("search for uday sinh.", "search for UdaySinh."),
            ("search for you day sinh", "search for UdaySinh"),
            ("message rahool saying hi", "message Rahul saying hi"),
            ("call wikram now", "call Vikram now"),
            ("send it to sreyas", "send it to Shreyas"),
            ("open the portfolio 26 folder", "open the portfolio26 folder"),
            ("open uday singh's profile", "open UdaySinh's profile"),
            ("open zeave", "open Zeev"),
            ("open zeev", "open zeev"),
            ("open discord", "open discord"),
        ] {
            assert_eq!(correct(heard, &l).text, want, "{heard}");
        }
        let c = correct("search up uday singh on github", &l);
        assert_eq!(c.edits.len(), 1);
        assert_eq!(c.edits[0].heard, "uday singh");
        assert_eq!((c.edits[0].start, c.edits[0].len), (2, 2));
        assert!(c.edits[0].confidence > 0.8);
    }

    #[test]
    fn ordinary_speech_is_left_alone() {
        let l = lex();
        for s in [
            "what day is it today",
            "today is sunny",
            "sing me a song",
            "today sing",
            "open the settings page",
            "the discussion is over",
            "open the portfolio project in vs code",
            "type hello how are you doing today",
            "discard the changes",
            "never",
            "rule",
            "new",
            "",
        ] {
            let c = correct(s, &l);
            assert_eq!(c.text, s, "{s}");
            assert!(c.edits.is_empty(), "{s}");
        }
    }

    #[test]
    fn common_words_and_stems() {
        assert!(is_common("today") && is_common("songs") && is_common("making") && is_common("running"));
        assert!(!is_common("udaysinh") && !is_common("rahool"));
        assert!(is_command_word("open") && is_command_word("dont") && is_command_word("the"));
        assert!(!is_command_word("you"));
    }

    #[test]
    fn closest_run_finds_the_misheard_words() {
        assert_eq!(
            closest_run("search up uday singh on github", "UdaySinh").map(|r| (r.0, r.1)),
            Some((2, 2))
        );
        assert_eq!(closest_run("message rahool", "Rahul").map(|r| (r.0, r.1)), Some((1, 1)));
        assert!(closest_run("open the settings", "UdaySinh").is_none());
    }

    #[test]
    fn punctuation_is_kept() {
        let l = lex();
        assert_eq!(correct("\"uday singh\", please", &l).text, "\"UdaySinh\", please");
        assert_eq!(split_tok("(hello)."), ("(", "hello", ")."));
        assert_eq!(split_tok("..."), ("...", "", ""));
    }
}
