//! Turns a phrase such as "hey sky" into the model's BPE pieces ("▁HE Y ▁S K Y").
//!
//! The keyword spotter takes keywords already split into the model's tokens. The English model
//! was trained with a SentencePiece unigram model (`bpe.model`), so this reads the piece list and
//! scores from that file and picks the highest-scoring split with the usual Viterbi search, the
//! same thing `sentencepiece.encode` does for plain upper-case ASCII text.

use std::collections::{HashMap, HashSet};
use std::path::Path;

/// The SentencePiece word-start marker.
pub const WORD_START: char = '\u{2581}';

/// SentencePiece's penalty for an unknown character, below the lowest piece score.
const UNK_PENALTY: f32 = 10.0;

pub struct Tokenizer {
    /// Piece text to score, normal pieces only.
    pieces: HashMap<String, f32>,
    max_chars: usize,
    min_score: f32,
    /// Pieces the model can emit (from `tokens.txt`).
    vocab: HashSet<String>,
}

fn varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *buf.get(*pos).ok_or("bpe.model: truncated varint")?;
        *pos += 1;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err("bpe.model: varint too long".into())
}

/// One protobuf field: (number, varint value or wire type, payload).
type Field<'a> = (u64, u64, &'a [u8]);

/// Top-level protobuf fields. Fixed-size payloads are returned as their raw bytes, varints as an
/// empty slice with the value in the second slot (the wire type is there for the others).
fn fields(buf: &[u8]) -> Result<Vec<Field<'_>>, String> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let tag = varint(buf, &mut pos)?;
        let (num, wire) = (tag >> 3, tag & 7);
        let (val, payload): (u64, &[u8]) = match wire {
            0 => (varint(buf, &mut pos)?, &[]),
            1 | 5 => {
                let n = if wire == 1 { 8 } else { 4 };
                let end = pos + n;
                let p = buf.get(pos..end).ok_or("bpe.model: field runs past the end")?;
                pos = end;
                (0, p)
            }
            2 => {
                let len = varint(buf, &mut pos)? as usize;
                let end = pos
                    .checked_add(len)
                    .filter(|&e| e <= buf.len())
                    .ok_or("bpe.model: field runs past the end")?;
                let p = &buf[pos..end];
                pos = end;
                (0, p)
            }
            w => return Err(format!("bpe.model: unsupported wire type {w}")),
        };
        out.push((num, if wire == 0 { val } else { wire }, payload));
    }
    Ok(out)
}

impl Tokenizer {
    /// Loads `bpe.model` and `tokens.txt` from the model directory.
    pub fn load(model_dir: &Path) -> Result<Self, String> {
        let bpe = model_dir.join("bpe.model");
        let tok = model_dir.join("tokens.txt");
        let model = std::fs::read(&bpe).map_err(|e| format!("{}: {e}", bpe.display()))?;
        let tokens = std::fs::read_to_string(&tok).map_err(|e| format!("{}: {e}", tok.display()))?;
        Self::from_parts(&model, &tokens)
    }

    pub fn from_parts(model: &[u8], tokens_txt: &str) -> Result<Self, String> {
        let mut pieces = HashMap::new();
        let mut max_chars = 1;
        let mut min_score = 0f32;
        for (num, _, payload) in fields(model)? {
            match num {
                // ModelProto.pieces
                1 => {
                    let mut text = None;
                    let mut score = 0f32;
                    let mut kind = 1u64; // NORMAL
                    for (n, v, p) in fields(payload)? {
                        match n {
                            1 => text = Some(String::from_utf8(p.to_vec()).map_err(|_| "bpe.model: piece is not UTF-8")?),
                            2 if p.len() == 4 => score = f32::from_le_bytes([p[0], p[1], p[2], p[3]]),
                            3 => kind = v,
                            _ => {}
                        }
                    }
                    if let Some(t) = text
                        && (kind == 1 || kind == 4)
                    {
                        max_chars = max_chars.max(t.chars().count());
                        min_score = min_score.min(score);
                        pieces.insert(t, score);
                    }
                }
                // ModelProto.trainer_spec: model_type (3) must be UNIGRAM (1).
                2 => {
                    for (n, v, _) in fields(payload)? {
                        if n == 3 && v != 1 {
                            return Err(format!(
                                "bpe.model: model type {v} is not unigram; only unigram models are supported"
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
        if pieces.is_empty() {
            return Err("bpe.model holds no pieces".into());
        }
        let vocab: HashSet<String> = tokens_txt
            .lines()
            .filter_map(|l| l.split_whitespace().next().map(str::to_string))
            .collect();
        Ok(Self {
            pieces,
            max_chars,
            min_score,
            vocab,
        })
    }

    /// Upper-cases and checks a phrase. Letters, apostrophes and spaces only.
    pub fn normalise(phrase: &str) -> Result<String, String> {
        let mut words = Vec::new();
        for w in phrase.split(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ';' | ':' | '-')) {
            if w.is_empty() {
                continue;
            }
            if let Some(c) = w.chars().find(|c| !(c.is_ascii_alphabetic() || *c == '\'')) {
                return Err(format!(
                    "\"{phrase}\": '{c}' cannot be spelled by the model; use English letters only (write numbers as words)"
                ));
            }
            words.push(w.to_ascii_uppercase());
        }
        if words.is_empty() {
            return Err("empty phrase".into());
        }
        Ok(words.join(" "))
    }

    /// The model pieces for `phrase`, for example `["▁HE", "Y", "▁S", "KY"]`.
    pub fn encode(&self, phrase: &str) -> Result<Vec<String>, String> {
        let norm = Self::normalise(phrase)?;
        let mut out = Vec::new();
        for word in norm.split(' ') {
            let chars: Vec<char> = std::iter::once(WORD_START).chain(word.chars()).collect();
            out.extend(self.viterbi(&chars));
        }
        if let Some(bad) = out.iter().find(|p| !self.vocab.contains(p.as_str())) {
            return Err(format!("\"{phrase}\": piece {bad} is not in tokens.txt"));
        }
        Ok(out)
    }

    fn viterbi(&self, chars: &[char]) -> Vec<String> {
        let n = chars.len();
        // best[i] = (score, start of the last piece) for the prefix of length i.
        let mut best: Vec<(f32, usize)> = vec![(f32::NEG_INFINITY, 0); n + 1];
        best[0] = (0.0, 0);
        for end in 1..=n {
            for start in end.saturating_sub(self.max_chars)..end {
                if best[start].0 == f32::NEG_INFINITY {
                    continue;
                }
                let piece: String = chars[start..end].iter().collect();
                let s = match self.pieces.get(&piece) {
                    Some(s) => *s,
                    // A single character with no piece: SentencePiece's unknown penalty.
                    None if end - start == 1 => self.min_score - UNK_PENALTY,
                    None => continue,
                };
                let total = best[start].0 + s;
                if total > best[end].0 {
                    best[end] = (total, start);
                }
            }
        }
        let mut out = Vec::new();
        let mut end = n;
        while end > 0 {
            let start = best[end].1;
            out.push(chars[start..end].iter().collect());
            end = start;
        }
        out.reverse();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises() {
        assert_eq!(Tokenizer::normalise(" hey,  Sky! ").unwrap(), "HEY SKY");
        assert_eq!(Tokenizer::normalise("o'clock").unwrap(), "O'CLOCK");
        assert!(Tokenizer::normalise("sky 2").is_err());
        assert!(Tokenizer::normalise("  ").is_err());
    }

    fn put_varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn piece(text: &str, score: f32) -> Vec<u8> {
        let mut p = Vec::new();
        put_varint(&mut p, 1 << 3 | 2);
        put_varint(&mut p, text.len() as u64);
        p.extend_from_slice(text.as_bytes());
        put_varint(&mut p, 2 << 3 | 5);
        p.extend_from_slice(&score.to_le_bytes());
        let mut out = Vec::new();
        put_varint(&mut out, 1 << 3 | 2);
        put_varint(&mut out, p.len() as u64);
        out.extend(p);
        out
    }

    #[test]
    fn picks_the_best_split() {
        let mut model = Vec::new();
        for (t, s) in [("\u{2581}S", -3.0), ("KY", -4.0), ("K", -6.0), ("Y", -5.0), ("\u{2581}SKY", -12.0)] {
            model.extend(piece(t, s));
        }
        let tokens = "\u{2581}S 1\nKY 2\nK 3\nY 4\n\u{2581}SKY 5\n";
        let t = Tokenizer::from_parts(&model, tokens).unwrap();
        // -3 + -4 = -7 beats the whole word at -12 and -3 -6 -5.
        assert_eq!(t.encode("sky").unwrap(), vec!["\u{2581}S", "KY"]);
        assert!(t.encode("skz").is_err());
    }

    /// Against the pairs shipped in the official model archive (keywords_raw.txt and
    /// keywords.txt). Runs only when the model is installed.
    #[test]
    fn matches_the_model_archive() {
        let Some(dir) = crate::model::find_installed() else {
            eprintln!("model not installed; skipped");
            return;
        };
        let t = Tokenizer::load(&dir).unwrap();
        for (raw, want) in [
            ("HELLO WORLD", "▁HE LL O ▁WORLD"),
            ("HI GOOGLE", "▁HI ▁GO O G LE"),
            ("HEY SIRI", "▁HE Y ▁S I RI"),
            ("ALEXA", "▁A LE X A"),
            ("LOVE AND PEACE", "▁LOVE ▁AND ▁P E A CE"),
            ("PLAY MUSIC", "▁PLAY ▁MU S IC"),
            ("GO HOME", "▁GO ▁HOME"),
            ("HAPPY NEW YEAR", "▁HA PP Y ▁NEW ▁YEAR"),
            ("MERRY CHRISTMAS", "▁ME R RY ▁ CH R IST MA S"),
            ("LIGHT UP", "▁ L IGHT ▁UP"),
            ("LOVELY CHILD", "▁LOVE LY ▁CHI L D"),
            ("FOREVER", "▁FOR E VER"),
        ] {
            assert_eq!(t.encode(raw).unwrap().join(" "), want, "{raw}");
        }
    }
}
