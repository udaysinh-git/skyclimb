//! Turning text into key events and splitting it into paced chunks.

use crate::chord::{Layout, stroke};
use crate::event::InputEvent;
use serde::{Deserialize, Serialize};

/// How a newline in typed text is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Newline {
    /// The Enter key. "\r\n" and "\n" both become one Enter.
    #[default]
    Enter,
    /// Shift+Enter, the line break that does not send in most chat boxes.
    ShiftEnter,
    /// The characters themselves as Unicode packets.
    Unicode,
}

/// The events for one or two source characters ("\r\n" is one piece). A piece is never split
/// across chunks, so a surrogate pair always goes out in one `SendInput` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub chars: usize,
    pub events: Vec<InputEvent>,
    /// True when this piece must stay in the same chunk as the piece before it (combining marks,
    /// joiners, variation selectors, emoji skin tones).
    pub joins_previous: bool,
}

/// Characters that attach to the previous one; splitting a chunk right before them can let a
/// slow app render the base character alone for a moment, so chunks avoid it.
pub fn is_joiner(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F      // combining diacritics
        | 0x0483..=0x0489
        | 0x0591..=0x05C7
        | 0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x0900..=0x0903    // Devanagari signs
        | 0x093A..=0x094F
        | 0x0951..=0x0957
        | 0x0962..=0x0963
        | 0x0981..=0x0983
        | 0x09BC..=0x09D7
        | 0x0A01..=0x0A03
        | 0x0A3C..=0x0A51
        | 0x0A81..=0x0A83
        | 0x0ABC..=0x0ACD
        | 0x0B01..=0x0B03
        | 0x0B3C..=0x0B57
        | 0x0BBE..=0x0BCD
        | 0x0C00..=0x0C04
        | 0x0C3E..=0x0C56
        | 0x0C81..=0x0C83
        | 0x0CBC..=0x0CD6
        | 0x0D00..=0x0D03
        | 0x0D3B..=0x0D57
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x200C..=0x200D    // ZWNJ, ZWJ
        | 0x20D0..=0x20FF
        | 0xFE00..=0xFE0F    // variation selectors
        | 0xFE20..=0xFE2F
        | 0x1F3FB..=0x1F3FF  // skin tones
        | 0xE0020..=0xE007F  // tag characters (flag sequences)
        | 0xE0100..=0xE01EF)
}

/// Regional indicator letters: two of them make one flag.
pub fn is_regional_indicator(c: char) -> bool {
    matches!(c as u32, 0x1F1E6..=0x1F1FF)
}

/// The user-perceived characters of `text` as ranges of char indices: a base character with the
/// marks, joiners, variation selectors, skin tones and ZWJ-joined emoji after it, and flag pairs.
/// An approximation of Unicode grapheme clusters, close enough for caret steps in text fields
/// (Hangul syllables typed as jamo and other rare cases may differ). "\r\n" is one.
pub fn clusters(text: &str) -> Vec<std::ops::Range<usize>> {
    let pieces = plan(text, Newline::Enter, false, &crate::chord::UsLayout);
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    let mut at = 0;
    for p in &pieces {
        match out.last_mut() {
            Some(r) if p.joins_previous => r.end = at + p.chars,
            _ => out.push(at..at + p.chars),
        }
        at += p.chars;
    }
    out
}

/// The key presses that put the caret `index` caret steps from the start of a field and select
/// the next `select`: ctrl+home, `index` right arrows, `select` shift+right. Each is one chord.
pub fn caret_plan(index: usize, select: usize) -> Vec<&'static str> {
    let mut v = Vec::with_capacity(1 + index + select);
    v.push("ctrl+home");
    v.extend(std::iter::repeat_n("right", index));
    v.extend(std::iter::repeat_n("shift+right", select));
    v
}

/// Caret steps before char index `char_index` of `text` (the index `caret_plan` takes).
pub fn caret_index(text: &str, char_index: usize) -> usize {
    clusters(text).iter().take_while(|r| r.end <= char_index).count()
}

fn unicode_events(c: char) -> Vec<InputEvent> {
    let mut buf = [0u16; 2];
    let units = c.encode_utf16(&mut buf);
    let mut v = Vec::with_capacity(units.len() * 2);
    // Each code unit is a down and an up; for a surrogate pair the high unit goes first. The
    // receiving thread's TranslateMessage turns each VK_PACKET down into one WM_CHAR.
    for u in units.iter() {
        v.push(InputEvent::unicode(*u, false));
        v.push(InputEvent::unicode(*u, true));
    }
    v
}

fn key_events(vk: u16, shift: bool, layout: &dyn Layout) -> Vec<InputEvent> {
    let k = stroke(vk, layout);
    let s = stroke(0x10, layout);
    let mut v = Vec::new();
    if shift {
        v.push(InputEvent::key(s.vk, s.scan, s.extended, false));
    }
    v.push(InputEvent::key(k.vk, k.scan, k.extended, false));
    v.push(InputEvent::key(k.vk, k.scan, k.extended, true));
    if shift {
        v.push(InputEvent::key(s.vk, s.scan, s.extended, true));
    }
    v
}

/// Split text into pieces. `tab_as_key` sends '\t' as the Tab key instead of a Unicode packet.
pub fn plan(text: &str, newline: Newline, tab_as_key: bool, layout: &dyn Layout) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut it = text.chars().peekable();
    let mut prev_zwj = false;
    // Regional indicators pair up into flags: the second of each pair joins the first.
    let mut ri_open = false;
    while let Some(c) = it.next() {
        let ri = is_regional_indicator(c);
        let ri_joins = ri && ri_open;
        ri_open = ri && !ri_open;
        let joins_previous = !out.is_empty() && (is_joiner(c) || prev_zwj || ri_joins);
        // After a ZWJ or an Indic virama the next character is part of the same cluster.
        prev_zwj = matches!(
            c as u32,
            0x200D | 0x094D | 0x09CD | 0x0A4D | 0x0ACD | 0x0B4D | 0x0BCD | 0x0C4D | 0x0CCD | 0x0D4D
        );
        let (chars, events) = match c {
            '\r' | '\n' if newline != Newline::Unicode => {
                let mut n = 1;
                if c == '\r' && it.peek() == Some(&'\n') {
                    it.next();
                    n = 2;
                }
                (n, key_events(0x0D, newline == Newline::ShiftEnter, layout))
            }
            '\t' if tab_as_key => (1, key_events(0x09, false, layout)),
            _ => (1, unicode_events(c)),
        };
        out.push(Piece {
            chars,
            events,
            joins_previous,
        });
    }
    out
}

/// Group pieces into chunks of at most `max_chars` source characters, never ending a chunk right
/// before a piece that joins the previous one (a chunk may then run a little over).
pub fn chunk(pieces: &[Piece], max_chars: usize) -> Vec<std::ops::Range<usize>> {
    let max_chars = max_chars.max(1);
    let mut out = Vec::new();
    let mut start = 0;
    let mut count = 0;
    for (i, p) in pieces.iter().enumerate() {
        if count >= max_chars && !p.joins_previous {
            out.push(start..i);
            start = i;
            count = 0;
        }
        count += p.chars;
    }
    if start < pieces.len() {
        out.push(start..pieces.len());
    }
    out
}

/// What a text field shows after typing `text` with this newline mode (an EDIT control stores
/// Enter as "\r\n"). Used by the selftest and by callers that verify by reading back.
pub fn expected_edit_text(text: &str, newline: Newline) -> String {
    if newline == Newline::Unicode {
        return text.to_string();
    }
    text.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chord::UsLayout;
    use crate::event::kf;

    fn units(p: &Piece) -> Vec<(u16, bool)> {
        p.events
            .iter()
            .map(|e| match e {
                InputEvent::Keyboard { scan, flags, vk, .. } => {
                    assert!(flags & kf::UNICODE != 0 || *vk != 0);
                    (if flags & kf::UNICODE != 0 { *scan } else { *vk }, flags & kf::KEYUP != 0)
                }
                _ => unreachable!(),
            })
            .collect()
    }

    #[test]
    fn ascii_is_one_packet_pair_per_char() {
        let p = plan("hi", Newline::Enter, true, &UsLayout);
        assert_eq!(p.len(), 2);
        assert_eq!(units(&p[0]), vec![(b'h' as u16, false), (b'h' as u16, true)]);
    }

    #[test]
    fn surrogate_pairs_stay_together_high_first() {
        let p = plan("😀", Newline::Enter, true, &UsLayout);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].chars, 1);
        assert_eq!(units(&p[0]), vec![(0xD83D, false), (0xD83D, true), (0xDE00, false), (0xDE00, true)]);
        // Every surrogate in a long emoji string is paired within its piece.
        for piece in plan("👨‍👩‍👧 🇮🇳 👍🏽", Newline::Enter, true, &UsLayout) {
            let u = units(&piece);
            let hi = u.iter().filter(|(c, d)| (0xD800..0xDC00).contains(c) && !d).count();
            let lo = u.iter().filter(|(c, d)| (0xDC00..0xE000).contains(c) && !d).count();
            assert_eq!(hi, lo);
        }
    }

    #[test]
    fn newlines_and_tabs_become_keys() {
        let p = plan("a\r\nb\nc\td", Newline::Enter, true, &UsLayout);
        assert_eq!(p.iter().map(|x| x.chars).sum::<usize>(), "a\r\nb\nc\td".chars().count());
        assert_eq!(units(&p[1]), vec![(0x0D, false), (0x0D, true)]);
        assert_eq!(p[1].chars, 2);
        assert_eq!(units(&p[3]), vec![(0x0D, false), (0x0D, true)]);
        assert_eq!(units(&p[5]), vec![(0x09, false), (0x09, true)]);
        let p = plan("\n", Newline::ShiftEnter, false, &UsLayout);
        assert_eq!(units(&p[0]), vec![(0x10, false), (0x0D, false), (0x0D, true), (0x10, true)]);
        let p = plan("\n\t", Newline::Unicode, false, &UsLayout);
        assert_eq!(units(&p[0]), vec![(0x0A, false), (0x0A, true)]);
        assert_eq!(units(&p[1]), vec![(0x09, false), (0x09, true)]);
    }

    #[test]
    fn chunks_respect_size_and_joiners() {
        let p = plan("abcdefghij", Newline::Enter, true, &UsLayout);
        assert_eq!(chunk(&p, 4), vec![0..4, 4..8, 8..10]);
        assert_eq!(chunk(&p, 100), vec![0..10]);
        assert_eq!(chunk(&p, 0).len(), 10);
        // "e" + combining acute: the mark must not start a chunk.
        let p = plan("abce\u{301}fg", Newline::Enter, true, &UsLayout);
        let c = chunk(&p, 4);
        assert_eq!(c, vec![0..5, 5..7]);
        // Hindi conjunct: क ् ष stays together across the virama and the joined consonant.
        let p = plan("क्ष", Newline::Enter, true, &UsLayout);
        assert!(p[1].joins_previous && p[2].joins_previous);
        assert_eq!(chunk(&p, 1), vec![0..3]);
        // ZWJ sequences: the piece after a ZWJ joins too.
        let p = plan("👨\u{200D}👩", Newline::Enter, true, &UsLayout);
        assert!(p[1].joins_previous && p[2].joins_previous);
        assert_eq!(chunk(&p, 1), vec![0..3]);
    }

    #[test]
    fn flags_keycaps_and_emoji_sequences_stay_whole() {
        // Two flags back to back: each pair joins, the second flag starts a new cluster.
        let p = plan("🇮🇳🇯🇵", Newline::Enter, true, &UsLayout);
        assert_eq!(
            p.iter().map(|x| x.joins_previous).collect::<Vec<_>>(),
            vec![false, true, false, true]
        );
        assert_eq!(chunk(&p, 1), vec![0..2, 2..4]);
        let s = "a🇮🇳1\u{FE0F}\u{20E3}👨\u{200D}👩\u{200D}👧🏋\u{FE0F}\u{200D}\u{2642}\u{FE0F}e\u{301}🐛🥚\r\nz";
        let c = clusters(s);
        let shown: Vec<String> = c.iter().map(|r| s.chars().skip(r.start).take(r.len()).collect()).collect();
        assert_eq!(
            shown,
            vec![
                "a",
                "🇮🇳",
                "1\u{FE0F}\u{20E3}",
                "👨\u{200D}👩\u{200D}👧",
                "🏋\u{FE0F}\u{200D}\u{2642}\u{FE0F}",
                "e\u{301}",
                "🐛",
                "🥚",
                "\r\n",
                "z"
            ]
        );
        // Every surrogate pair stays in one piece and the text round-trips through the packets.
        let p = plan(s, Newline::Unicode, false, &UsLayout);
        let units: Vec<u16> = p
            .iter()
            .flat_map(|x| x.events.iter())
            .filter_map(|e| match e {
                InputEvent::Keyboard { scan, flags, .. } if flags & kf::KEYUP == 0 => Some(*scan),
                _ => None,
            })
            .collect();
        assert_eq!(String::from_utf16(&units).unwrap(), s);
        assert_eq!(caret_index(s, 0), 0);
        assert_eq!(caret_index(s, 3), 2);
        assert_eq!(caret_index(s, s.chars().count()), c.len());
        assert_eq!(caret_plan(2, 1), vec!["ctrl+home", "right", "right", "shift+right"]);
    }

    #[test]
    fn expected_text_normalises_newlines() {
        assert_eq!(expected_edit_text("a\nb\r\nc\rd", Newline::Enter), "a\r\nb\r\nc\r\nd");
        assert_eq!(expected_edit_text("a\nb", Newline::Unicode), "a\nb");
    }
}
