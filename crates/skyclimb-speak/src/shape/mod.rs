//! Text shaping for the neural voice: inline marks, normalisation, then a prosody pass that cuts
//! the reply into chunks with a speaking speed and a pause after each.
//!
//! Marks the reply writer may use:
//! - `[pause]` (450 ms), `[pause 700ms]`, `[pause 1.5s]` (capped at 3 s)
//! - `[slow]` ... `[/slow]` speaks the span at 0.85 times the pace
//! - `*word*` or `**a few words**` emphasis: a short beat before and a slightly slower pace
//!
//! Punctuation sets the pauses: sentence ends, question marks (longer), ellipses (longest),
//! dashes, colons and semicolons. Pace varies by a few percent between sentences so long replies
//! do not sound metronomic. The speaker adds nothing of its own (no fillers).
pub mod normalise;
pub mod numbers;

const PAUSE: u32 = 0xE100;
const SLOW_ON: char = '\u{E001}';
const SLOW_OFF: char = '\u{E002}';
const EMPH_ON: char = '\u{E003}';
const EMPH_OFF: char = '\u{E004}';
const DASH: char = '\u{E005}';
const PAUSE_STEP_MS: u32 = 50;
const MAX_PAUSE_MS: u32 = 3000;

pub const SLOW: f32 = 0.85;
pub const EMPHASIS: f32 = 0.9;

/// One synthesis call.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub text: String,
    /// Speed multiplier for this chunk (1 = the model's normal pace).
    pub speed: f32,
    /// Silence after this chunk.
    pub pause_ms: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct Prosody {
    /// Pace variation between sentences, as a fraction (0.03 = plus or minus 3 percent).
    pub variation: f32,
    /// Split the first sentence at a comma when it is longer than this many characters, so the
    /// first audio comes sooner.
    pub first_split: usize,
    /// Split any chunk at commas when it is longer than this.
    pub max_chunk: usize,
}
impl Default for Prosody {
    fn default() -> Self {
        Self {
            variation: 0.03,
            first_split: 48,
            max_chunk: 160,
        }
    }
}

fn pause_mark(ms: u32) -> char {
    let steps = ms.div_ceil(PAUSE_STEP_MS).clamp(1, MAX_PAUSE_MS / PAUSE_STEP_MS);
    char::from_u32(PAUSE + steps).unwrap_or(DASH)
}

fn parse_pause(arg: &str) -> Option<u32> {
    let a = arg.trim().to_ascii_lowercase();
    if a.is_empty() {
        return Some(450);
    }
    let (num, scale) = if let Some(n) = a.strip_suffix("ms") {
        (n, 1.)
    } else if let Some(n) = a.strip_suffix('s') {
        (n, 1000.)
    } else {
        (a.as_str(), 1.)
    };
    let v: f32 = num.trim().parse().ok()?;
    (v.is_finite() && v > 0.).then(|| ((v * scale) as u32).min(MAX_PAUSE_MS))
}

/// Replaces inline marks and spoken dashes with private use characters that survive
/// `hygiene::clean`, which strips brackets, asterisks and lone hyphens.
pub fn protect(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    let mut emph_open = false;
    while let Some(c) = rest.chars().next() {
        if c == '['
            && let Some(end) = rest.find(']')
        {
            let inner = rest[1..end].trim().to_ascii_lowercase();
            let mark = if inner == "slow" {
                Some(SLOW_ON)
            } else if inner == "/slow" {
                Some(SLOW_OFF)
            } else if let Some(arg) = inner.strip_prefix("pause") {
                parse_pause(arg).map(pause_mark)
            } else {
                None
            };
            if let Some(m) = mark {
                out.push(' ');
                out.push(m);
                out.push(' ');
                rest = &rest[end + 1..];
                continue;
            }
        }
        if c == '*' {
            let run = rest.len() - rest.trim_start_matches('*').len();
            let after = rest[run..].chars().next();
            let before = out.chars().last();
            let opens = !emph_open && after.is_some_and(|a| !a.is_whitespace()) && before.is_none_or(char::is_whitespace);
            let closes = emph_open && before.is_some_and(|b| !b.is_whitespace());
            if run <= 2 && (opens || closes) {
                emph_open = opens;
                out.push(' ');
                out.push(if opens { EMPH_ON } else { EMPH_OFF });
                out.push(' ');
                rest = &rest[run..];
                continue;
            }
        }
        if matches!(c, '\u{2014}' | '\u{2013}') || (c == '-' && rest.starts_with("--") && !rest.starts_with("---")) {
            let len = if c == '-' { 2 } else { c.len_utf8() };
            out.push(' ');
            out.push(DASH);
            out.push(' ');
            rest = &rest[len..];
            continue;
        }
        if c == '-' && out.ends_with(' ') && rest[1..].starts_with(' ') {
            out.push(DASH);
            rest = &rest[1..];
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    if emph_open {
        out.push(' ');
        out.push(EMPH_OFF);
    }
    out
}

/// A reply with its inline marks removed, for the Windows backend, which would otherwise read
/// "[pause]" aloud as "pause".
pub fn plain(text: &str) -> String {
    strip_marks(&protect(text))
}

/// Removes every mark (after `protect`), for text that goes to a backend without prosody support.
pub fn strip_marks(text: &str) -> String {
    text.split_whitespace()
        .filter(|w| !w.chars().all(is_mark))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_mark(c: char) -> bool {
    ('\u{E000}'..='\u{E1FF}').contains(&c)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum End {
    Stop,
    Exclaim,
    Question,
    Ellipsis,
    Clause,
    Comma,
    Dash,
    Mark(u32),
    Style,
    Last,
}
impl End {
    fn pause(self) -> u32 {
        match self {
            End::Stop | End::Exclaim => 300,
            End::Question => 380,
            End::Ellipsis => 520,
            End::Clause => 230,
            End::Comma => 150,
            End::Dash => 240,
            End::Mark(ms) => ms,
            End::Style => 0,
            End::Last => 0,
        }
    }
    fn hard(self) -> bool {
        !matches!(self, End::Comma)
    }
}

#[derive(Debug)]
struct Piece {
    text: String,
    end: End,
    sentence: usize,
    slow: bool,
    emph: bool,
}

/// Splits normalised text into pieces at every punctuation boundary and mark.
fn pieces(text: &str) -> Vec<Piece> {
    let mut out = Vec::new();
    let (mut slow, mut emph, mut sentence) = (false, false, 0);
    let mut cur = String::new();
    let words: Vec<&str> = text.split_whitespace().collect();
    let flush = |cur: &mut String, end: End, sentence: usize, slow: bool, emph: bool, out: &mut Vec<Piece>| {
        let t = cur.trim().to_string();
        cur.clear();
        if t.chars().any(char::is_alphanumeric) {
            out.push(Piece {
                text: t,
                end,
                sentence,
                slow,
                emph,
            });
        } else if let Some(last) = out.last_mut() {
            // Punctuation or a mark with nothing to say: keep the longer pause.
            if end.pause() > last.end.pause() || matches!(end, End::Mark(_)) {
                last.end = end;
            }
        }
    };
    for (i, w) in words.iter().enumerate() {
        let mut chars = w.chars();
        if let (Some(m), None) = (chars.next(), chars.next())
            && is_mark(m)
        {
            let end = match m {
                SLOW_ON | SLOW_OFF | EMPH_ON | EMPH_OFF => End::Style,
                DASH => End::Dash,
                _ => End::Mark((m as u32 - PAUSE) * PAUSE_STEP_MS),
            };
            flush(&mut cur, end, sentence, slow, emph, &mut out);
            match m {
                SLOW_ON => slow = true,
                SLOW_OFF => slow = false,
                EMPH_ON => {
                    emph = true;
                    if let Some(last) = out.last_mut() {
                        last.end = End::Mark(last.end.pause().max(90));
                    }
                }
                EMPH_OFF => emph = false,
                _ => {}
            }
            continue;
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(w);
        let last_word = i + 1 == words.len();
        let initial = w.len() == 2 && w.starts_with(|c: char| c.is_ascii_uppercase()) && w.ends_with('.');
        let end = if w.ends_with("...") || w.ends_with('\u{2026}') {
            Some(End::Ellipsis)
        } else if w.ends_with('?') {
            Some(End::Question)
        } else if w.ends_with('!') {
            Some(End::Exclaim)
        } else if w.ends_with('.') && !initial {
            Some(End::Stop)
        } else if w.ends_with([';', ':']) {
            Some(End::Clause)
        } else if w.ends_with(',') {
            Some(End::Comma)
        } else {
            None
        };
        if let Some(e) = end {
            flush(&mut cur, e, sentence, slow, emph, &mut out);
            if matches!(e, End::Stop | End::Exclaim | End::Question | End::Ellipsis) && !last_word {
                sentence += 1;
            }
        }
    }
    flush(&mut cur, End::Last, sentence, slow, emph, &mut out);
    out
}

/// Deterministic value in -1..=1 for a sentence, so a cached rendering stays the same.
fn jitter(sentence: usize, text: &str) -> f32 {
    let mut h: u32 = 2166136261 ^ sentence as u32;
    for b in text.bytes().take(24) {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    (h % 2001) as f32 / 1000. - 1.
}

/// Turns normalised, marked text into synthesis chunks.
pub fn chunks(text: &str, p: &Prosody) -> Vec<Chunk> {
    let ps = pieces(text);
    let mut out: Vec<Chunk> = Vec::new();
    let mut cur: Option<String> = None;
    let mut sentence_len = std::collections::HashMap::new();
    for piece in &ps {
        *sentence_len.entry(piece.sentence).or_insert(0) += piece.text.chars().count() + 1;
    }
    let mut first_sentence_text = std::collections::HashMap::new();
    for (i, piece) in ps.iter().enumerate() {
        let vary = 1. + p.variation * jitter(piece.sentence, first_sentence_text.entry(piece.sentence).or_insert(&piece.text));
        let style = if piece.emph {
            EMPHASIS
        } else if piece.slow {
            SLOW
        } else {
            1.
        };
        let speed = vary * style;
        let mut text = cur.take().unwrap_or_default();
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&piece.text);
        let next = ps.get(i + 1);
        let same_style = next.is_some_and(|n| n.slow == piece.slow && n.emph == piece.emph && n.sentence == piece.sentence);
        let len = text.chars().count() + 1 + next.map_or(0, |n| n.text.chars().count());
        let first = out.is_empty();
        let keep_going = !piece.end.hard()
            && same_style
            && !(first && sentence_len[&piece.sentence] > p.first_split && text.split_whitespace().count() >= 3)
            && len <= p.max_chunk;
        if keep_going {
            cur = Some(text);
            continue;
        }
        let spoken = match piece.end {
            End::Ellipsis => {
                let t = text.trim_end_matches(['.', '\u{2026}']);
                format!("{t},")
            }
            End::Dash => format!("{text},"),
            _ => text,
        };
        out.push(Chunk {
            text: spoken,
            speed,
            pause_ms: piece.end.pause(),
        });
    }
    if let Some(last) = out.last_mut() {
        last.pause_ms = 0;
    }
    out
}

/// The full pipeline for one reply: marks, hygiene, normalisation, prosody.
pub fn shape(text: &str, max_chars: usize, p: &Prosody) -> Vec<Chunk> {
    let protected = protect(text);
    let clean = crate::hygiene::clean(&protected, max_chars);
    chunks(&normalise::normalise(&clean), p)
}

/// The key a fixed phrase is cached under: case and final punctuation do not matter.
pub fn phrase_key(text: &str) -> String {
    strip_marks(text).trim().trim_end_matches(['.', '!', ' ']).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn texts(c: &[Chunk]) -> Vec<&str> {
        c.iter().map(|c| c.text.as_str()).collect()
    }
    const FLAT: Prosody = Prosody {
        variation: 0.,
        first_split: 48,
        max_chunk: 160,
    };
    #[test]
    fn sentences_and_clauses() {
        let c = shape(
            "I couldn't find a Save button in this window, so I stopped. Do you want me to try the File menu instead?",
            240,
            &FLAT,
        );
        assert_eq!(
            texts(&c),
            [
                "I couldn't find a Save button in this window,",
                "so I stopped.",
                "Do you want me to try the File menu instead?"
            ]
        );
        assert_eq!(c[0].pause_ms, 150);
        assert_eq!(c[1].pause_ms, 300);
        assert_eq!(c[2].pause_ms, 0);
        // Later sentences keep their commas inside one chunk.
        let c = shape("Done. Step two, click Export, then choose PDF.", 240, &FLAT);
        assert_eq!(texts(&c), ["Done.", "Step two, click Export, then choose P D F."]);
        // A short first sentence is not split.
        let c = shape("Okay, done.", 240, &FLAT);
        assert_eq!(texts(&c), ["Okay, done."]);
    }
    #[test]
    fn punctuation_pauses() {
        let c = shape("Well... I checked the folder - it's empty; nothing to do. Really?", 240, &FLAT);
        assert_eq!(
            texts(&c),
            ["Well,", "I checked the folder,", "it's empty;", "nothing to do.", "Really?"]
        );
        let pauses: Vec<u32> = c.iter().map(|c| c.pause_ms).collect();
        assert_eq!(pauses, [520, 240, 230, 300, 0]);
        let c = shape("One \u{2014} two", 240, &FLAT);
        assert_eq!(texts(&c), ["One,", "two"]);
        // Initials do not end a sentence.
        assert_eq!(texts(&shape("Ask J. Shah now.", 240, &FLAT)), ["Ask J. Shah now."]);
    }
    #[test]
    fn marks() {
        let c = shape("Here it is. [pause] The total is [slow]four hundred[/slow] rupees.", 240, &FLAT);
        assert_eq!(texts(&c), ["Here it is.", "The total is", "four hundred", "rupees."]);
        assert_eq!(c[0].pause_ms, 450);
        assert_eq!(c[2].speed, SLOW);
        assert_eq!(c[1].speed, 1.);
        let c = shape("That is *really* important. [pause 1.2s] Next.", 240, &FLAT);
        assert_eq!(texts(&c), ["That is", "really", "important.", "Next."]);
        assert_eq!(c[0].pause_ms, 90);
        assert_eq!(c[1].speed, EMPHASIS);
        assert_eq!(c[2].pause_ms, 1200);
        // Unknown brackets and bullet stars are left to hygiene.
        assert_eq!(texts(&shape("* item [note] here", 240, &FLAT)), ["item note here"]);
        assert_eq!(strip_marks(&protect("a [pause] b *c*")), "a b c");
        assert_eq!(plain("Wait [pause 2s] *this* one - [slow]ok[/slow]"), "Wait this one ok");
        assert_eq!(parse_pause(" 99999"), Some(3000));
    }
    #[test]
    fn variation_is_small_and_stable() {
        let p = Prosody::default();
        let text = "One thing. Another thing. A third thing here. And more.";
        let a = shape(text, 240, &p);
        assert_eq!(a, shape(text, 240, &p));
        assert!(a.iter().all(|c| (c.speed - 1.).abs() <= 0.031));
        assert!(a.windows(2).any(|w| w[0].speed != w[1].speed));
    }
    #[test]
    fn long_sentences_split() {
        let long = "This sentence is rather long, with several clauses, each adding detail, so that it runs well past the limit, and then keeps going for a while longer, until it finally stops.";
        let c = shape(&format!("Okay. {long}"), 400, &FLAT);
        assert!(c.iter().all(|c| c.text.chars().count() <= 175), "{c:?}");
        assert!(c.len() >= 3);
    }
    #[test]
    fn hygiene_still_applies() {
        assert!(shape("your password is hunter2", 240, &FLAT).is_empty());
        assert!(shape("[pause] [pause]", 240, &FLAT).is_empty());
        assert_eq!(phrase_key("Done."), "done");
        assert_eq!(phrase_key("Which one?"), "which one?");
    }
}
