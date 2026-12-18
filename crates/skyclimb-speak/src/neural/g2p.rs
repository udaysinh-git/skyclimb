//! Word lexicon front end. sherpa-onnx 2.x reads English through a lexicon, keeps it as a hash
//! map (about 55 MB private for the 168k-word English lexicon) and silently skips words it does
//! not know. This front end keeps the lexicon as one sorted buffer (about 9 MB), turns each chunk
//! into phoneme codepoints itself and passes those to the model, and gives unknown words a
//! pronunciation (known parts, then spelled letters) instead of dropping them.
use std::collections::HashSet;
use std::path::Path;

pub struct Lexicon {
    buf: String,
    /// (word start, word end, phones start, phones end) into `buf`, sorted by word.
    index: Vec<(u32, u32, u32, u32)>,
    tokens: HashSet<char>,
}

/// Common words some generated lexicons lack, with a word that sounds the same.
const SOUNDS_LIKE: &[(&str, &[&str])] = &[
    ("or", &["oar", "ore"]),
    ("her", &["hur", "herr"]),
    ("that's", &["thats"]),
    ("what's", &["whats"]),
    ("here's", &["heres"]),
];

/// Punctuation that models read as prosody tokens when their token set has it.
const PUNCT: &[char] = &[',', '.', '?', '!', ';', ':', '\u{2026}', '\u{2014}'];

impl Lexicon {
    /// Reads `word phones...` or `word || phones...` lines; `#` lines and multi-word entries are
    /// skipped; the first entry of a word wins.
    pub fn load(lexicon: &Path, tokens: &Path) -> Result<Self, String> {
        let buf = std::fs::read_to_string(lexicon).map_err(|e| format!("{}: {e}", lexicon.display()))?;
        let toks = std::fs::read_to_string(tokens).map_err(|e| format!("{}: {e}", tokens.display()))?;
        Ok(Self::parse(buf, &toks))
    }
    pub fn parse(buf: String, tokens: &str) -> Self {
        let mut tokens_set = HashSet::new();
        for line in tokens.lines() {
            if let Some(i) = line.rfind([' ', '\t']) {
                let sym = &line[..i];
                let mut cs = sym.chars();
                if let (Some(c), None) = (cs.next(), cs.next()) {
                    tokens_set.insert(c);
                }
            }
        }
        let mut index = Vec::with_capacity(buf.len() / 36);
        let base = buf.as_ptr() as usize;
        for line in buf.lines() {
            let off = line.as_ptr() as usize - base;
            if line.starts_with('#') {
                continue;
            }
            let (word, phones) = match line.split_once(" || ") {
                Some((w, p)) => (w.trim(), p),
                None => match line.split_once([' ', '\t']) {
                    Some((w, p)) => (w, p),
                    None => continue,
                },
            };
            if word.is_empty() || word.contains(' ') || phones.trim().is_empty() {
                continue;
            }
            let ws = off + (word.as_ptr() as usize - line.as_ptr() as usize);
            let ps = off + (phones.as_ptr() as usize - line.as_ptr() as usize);
            index.push((ws as u32, (ws + word.len()) as u32, ps as u32, (ps + phones.len()) as u32));
        }
        // Stable sort keeps file order among duplicates; dedup keeps the first.
        index.sort_by(|a, b| buf[a.0 as usize..a.1 as usize].cmp(&buf[b.0 as usize..b.1 as usize]));
        index.dedup_by(|b, a| buf[a.0 as usize..a.1 as usize] == buf[b.0 as usize..b.1 as usize]);
        index.shrink_to_fit();
        Self {
            buf,
            index,
            tokens: tokens_set,
        }
    }
    pub fn len(&self) -> usize {
        self.index.len()
    }
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }
    fn get(&self, word: &str) -> Option<&str> {
        let i = self
            .index
            .binary_search_by(|e| self.buf[e.0 as usize..e.1 as usize].cmp(word))
            .ok()?;
        let e = self.index[i];
        Some(&self.buf[e.2 as usize..e.3 as usize])
    }
    fn space(&self, out: &mut Vec<i32>) {
        if self.tokens.contains(&' ') {
            out.push(' ' as i32);
        }
    }
    fn push_phones(&self, phones: &str, out: &mut Vec<i32>) {
        out.extend(
            phones
                .chars()
                .filter(|c| !c.is_whitespace() && self.tokens.contains(c))
                .map(|c| c as i32),
        );
    }
    /// Pronunciation of one lowercase word; None only for words with no letters or digits.
    fn word(&self, w: &str, out: &mut Vec<i32>) -> bool {
        if let Some(p) = self.get(w) {
            self.push_phones(p, out);
            return true;
        }
        if w.is_empty() {
            return false;
        }
        if let Some(p) = SOUNDS_LIKE
            .iter()
            .find(|(k, _)| *k == w)
            .and_then(|(_, alts)| alts.iter().find_map(|a| self.get(a)))
        {
            self.push_phones(p, out);
            return true;
        }
        // Possessives and contractions ("skyclimb's") and plurals of known words, with "s" after
        // a voiceless sound and "z" otherwise.
        let voiced_s = |out: &mut Vec<i32>| {
            let voiceless = out
                .last()
                .and_then(|c| char::from_u32(*c as u32))
                .is_some_and(|c| "ptkf\u{3b8}".contains(c));
            self.push_phones(if voiceless { "s" } else { "z" }, out);
        };
        if let Some(base) = w.strip_suffix("'s").filter(|b| b.len() >= 2) {
            let start = out.len();
            if self.word(base, out) {
                voiced_s(out);
                return true;
            }
            out.truncate(start);
        }
        if let Some(p) = w.strip_suffix('s').filter(|b| b.len() >= 2).and_then(|b| self.get(b)) {
            self.push_phones(p, out);
            voiced_s(out);
            return true;
        }
        let parts: Vec<&str> = w.split(['-', '\'', '_', '/']).filter(|p| !p.is_empty()).collect();
        if parts.len() > 1 {
            let mut any = false;
            for (i, p) in parts.iter().enumerate() {
                if i > 0 && any {
                    self.space(out);
                }
                any |= self.word(p, out);
            }
            return any;
        }
        if let Some(pieces) = self.segment(w) {
            for p in pieces {
                if let Some(ph) = self.get(p) {
                    self.push_phones(ph, out);
                }
            }
            return true;
        }
        self.spell(w, out)
    }
    /// Splits an unknown word into as few known words (of 3 or more letters) as possible, at most
    /// one piece per three letters. "skyclimb" becomes "sky" + "climb".
    fn segment<'a>(&self, w: &'a str) -> Option<Vec<&'a str>> {
        let chars: Vec<usize> = w.char_indices().map(|(i, _)| i).chain([w.len()]).collect();
        let n = chars.len() - 1;
        if n < 4 {
            return None;
        }
        let mut best: Vec<Option<(usize, usize)>> = vec![None; n + 1];
        best[0] = Some((0, 0));
        for end in 1..=n {
            for start in 0..end {
                let Some((count, _)) = best[start] else { continue };
                if end - start < 3 {
                    continue;
                }
                if self.get(&w[chars[start]..chars[end]]).is_some() && best[end].is_none_or(|(c, _)| count + 1 < c) {
                    best[end] = Some((count + 1, start));
                }
            }
        }
        let (count, _) = best[n]?;
        if count > n.div_ceil(3).max(2) {
            return None;
        }
        let mut pieces = Vec::new();
        let mut end = n;
        while end > 0 {
            let (_, start) = best[end]?;
            pieces.push(&w[chars[start]..chars[end]]);
            end = start;
        }
        pieces.reverse();
        Some(pieces)
    }
    fn spell(&self, w: &str, out: &mut Vec<i32>) -> bool {
        let mut any = false;
        for c in w.chars().filter(|c| c.is_alphanumeric()) {
            let s = c.to_string();
            let said = match c.to_digit(10) {
                Some(d) => crate::shape::numbers::cardinal(d as u64),
                None => s,
            };
            if let Some(p) = self.get(&said) {
                if any {
                    self.space(out);
                }
                self.push_phones(p, out);
                any = true;
            }
        }
        any
    }
    /// Phoneme codepoints for one chunk of normalised text, laid out as sherpa-onnx's own
    /// lexicon front end does: words separated by the space token, punctuation as its own token
    /// taking the place of the following space.
    pub fn phonemes(&self, text: &str) -> Vec<i32> {
        let mut out = Vec::with_capacity(text.len() * 2);
        for raw in text.split_whitespace() {
            let raw = raw.replace('\u{2019}', "'");
            let core = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
            let core = core.trim_matches('\'');
            let trail: String = raw
                .chars()
                .rev()
                .take_while(|c| !c.is_alphanumeric())
                .filter(|c| PUNCT.contains(c) && self.tokens.contains(c))
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let before = out.len();
            let after_punct = out
                .last()
                .is_some_and(|c| char::from_u32(*c as u32).is_some_and(|c| PUNCT.contains(&c)));
            if !out.is_empty() && !core.is_empty() && !after_punct {
                self.space(&mut out);
            }
            if !core.is_empty() && !self.word(&core.to_lowercase(), &mut out) {
                out.truncate(before);
            }
            for c in trail.chars() {
                out.push(c as i32);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn lex() -> Lexicon {
        let l = "# header\nsky || s k ˈa ɪ\nclimb || k l ˈa ɪ m\nhello || h ə l ˈo ʊ\nworld w ˈɜː l d\nworld w ɜ l d\na || ˈe ɪ\nb || b ˈiː\nc || s ˈiː\na cappella || x\nfile || f ˈa ɪ l\none || w ˈʌ n\noar || ˈ oː ɹ\n";
        let t = "_ 0\n  3\n, 8\n. 10\n? 13\na 14\nb 15\nd 17\ne 18\nf 19\nh 20\ni 21\nk 23\nl 24\nm 25\nn 26\no 27\ns 31\nw 35\nz 38\nɹ 88\nə 59\nɜ 62\nʊ 100\nʌ 102\nˈ 120\nː 122\nɪ 74\n";
        Lexicon::parse(l.into(), t)
    }
    fn s(v: &[i32]) -> String {
        v.iter().map(|c| char::from_u32(*c as u32).unwrap()).collect()
    }
    #[test]
    fn known_words_and_punctuation() {
        let l = lex();
        assert_eq!(l.len(), 10);
        assert_eq!(s(&l.phonemes("Hello, world.")), "həlˈoʊ,wˈɜːld.");
        // First entry of a duplicate wins; tokens missing from the model are dropped.
        assert_eq!(s(&l.phonemes("WORLD?")), "wˈɜːld?");
    }
    #[test]
    fn unknown_words_get_a_pronunciation() {
        let l = lex();
        assert_eq!(s(&l.phonemes("skyclimb")), "skˈaɪklˈaɪm");
        assert_eq!(s(&l.phonemes("files")), "fˈaɪlz");
        assert_eq!(s(&l.phonemes("skyclimb's")), "skˈaɪklˈaɪmz");
        assert_eq!(s(&l.phonemes("or")), "ˈoːɹ");
        assert_eq!(s(&l.phonemes("sky-climb")), "skˈaɪ klˈaɪm");
        // Nothing known inside: spell the letters.
        assert_eq!(s(&l.phonemes("abc")), "ˈeɪ bˈiː sˈiː");
        assert_eq!(s(&l.phonemes("b1")), "bˈiː wˈʌn");
        // No letters at all.
        assert_eq!(s(&l.phonemes("hello ### world")), "həlˈoʊ wˈɜːld");
    }
}
