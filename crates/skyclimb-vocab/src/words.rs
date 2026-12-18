//! The word list: entries, their kinds, and reading and writing them as JSON.
//!
//! The list lives in the pop-up's settings file under `words` (entries) and `words_removed`
//! (auto entries the user took out, never added again). The same shape also works as a
//! stand-alone file (`{"words": [...]}` or a bare array), which the CLI and the bench accept.
//!
//! An entry in JSON: `{"word": "UdaySinh", "sounds_like": ["uday singh"], "auto": false,
//! "kind": "name"}`. `sounds_like`, `auto` and `kind` are optional (`kind` defaults to
//! `other`); unknown keys are ignored.

use serde_json::{Value, json};

/// Most entries kept in a list.
pub const MAX_WORDS: usize = 300;
/// Most sounds-like forms kept per entry.
pub const MAX_SOUNDS: usize = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Kind {
    Name,
    App,
    Project,
    #[default]
    Other,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Name => "name",
            Kind::App => "app",
            Kind::Project => "project",
            Kind::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Kind {
        match s.trim().to_ascii_lowercase().as_str() {
            "name" | "person" | "contact" => Kind::Name,
            "app" | "application" | "program" => Kind::App,
            "project" | "folder" | "repo" => Kind::Project,
            _ => Kind::Other,
        }
    }
}

/// One entry of "My words".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    /// The written form ("UdaySinh", "VS Code").
    pub word: String,
    /// How it was heard or how it sounds ("uday singh", "you day sinh"), lower case.
    pub sounds_like: Vec<String>,
    /// Added from this computer rather than by the user; the user may remove it.
    pub auto: bool,
    pub kind: Kind,
}

impl Word {
    pub fn new(word: &str) -> Word {
        Word {
            word: word.trim().to_string(),
            sounds_like: Vec::new(),
            auto: false,
            kind: Kind::Other,
        }
    }

    /// From the fields of another word type (the settings crate's `Word` has `word`,
    /// `sounds_like` and `auto`).
    pub fn from_parts(word: &str, sounds_like: &[String], auto: bool) -> Word {
        Word {
            word: word.trim().to_string(),
            sounds_like: sounds_like.to_vec(),
            auto,
            kind: Kind::Other,
        }
    }

    pub fn with_kind(mut self, kind: Kind) -> Word {
        self.kind = kind;
        self
    }

    pub fn with_auto(mut self, auto: bool) -> Word {
        self.auto = auto;
        self
    }

    pub fn with_sounds(mut self, sounds: &[&str]) -> Word {
        self.sounds_like = sounds.iter().map(|s| tidy_sound(s)).filter(|s| !s.is_empty()).collect();
        self
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({ "word": self.word });
        if !self.sounds_like.is_empty() {
            v["sounds_like"] = json!(self.sounds_like);
        }
        if self.auto {
            v["auto"] = json!(true);
        }
        if self.kind != Kind::Other {
            v["kind"] = json!(self.kind.as_str());
        }
        v
    }

    pub fn from_json(v: &Value) -> Option<Word> {
        let word = v.get("word")?.as_str()?.split_whitespace().collect::<Vec<_>>().join(" ");
        if word.is_empty() || word.chars().count() > 40 {
            return None;
        }
        let sounds_like = v
            .get("sounds_like")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(tidy_sound)
                    .filter(|s| !s.is_empty())
                    .take(MAX_SOUNDS)
                    .collect()
            })
            .unwrap_or_default();
        Some(Word {
            word,
            sounds_like,
            auto: v.get("auto").and_then(Value::as_bool).unwrap_or(false),
            kind: v.get("kind").and_then(Value::as_str).map(Kind::parse).unwrap_or_default(),
        })
    }
}

/// A sounds-like form as stored: lower case, single spaces, at most 40 characters.
pub fn tidy_sound(s: &str) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    if t.chars().count() > 40 { String::new() } else { t }
}

/// A typed entry: "UdaySinh", "UdaySinh = uday singh, today sing". A leading "auto:" marks an
/// auto entry and "name:", "app:", "project:" set the kind (for files written by hand).
pub fn parse_entry(line: &str) -> Option<Word> {
    let mut line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let mut auto = false;
    let mut kind = Kind::Other;
    while let Some((head, rest)) = line.split_once(':') {
        match head.trim().to_ascii_lowercase().as_str() {
            "auto" => auto = true,
            "name" => kind = Kind::Name,
            "app" => kind = Kind::App,
            "project" => kind = Kind::Project,
            "other" => kind = Kind::Other,
            _ => break,
        }
        line = rest.trim();
    }
    let (word, rest) = line.split_once('=').unwrap_or((line, ""));
    let word = word.split_whitespace().collect::<Vec<_>>().join(" ");
    if word.is_empty() || !word.chars().any(char::is_alphanumeric) || word.chars().count() > 40 {
        return None;
    }
    let sounds_like = rest
        .split([',', ';'])
        .map(tidy_sound)
        .filter(|s| !s.is_empty())
        .take(MAX_SOUNDS)
        .collect();
    Some(Word {
        word,
        sounds_like,
        auto,
        kind,
    })
}

/// Entries from JSON: the settings file (`words` key), `{"words": [...]}` or a bare array.
pub fn words_from_json(v: &Value) -> Vec<Word> {
    let arr = v.get("words").and_then(Value::as_array).or_else(|| v.as_array());
    let mut out: Vec<Word> = Vec::new();
    for w in arr.into_iter().flatten().filter_map(Word::from_json) {
        if !out.iter().any(|o| o.word.eq_ignore_ascii_case(&w.word)) {
            out.push(w);
        }
    }
    out.truncate(MAX_WORDS);
    out
}

/// The removed list (`words_removed`) from the same JSON.
pub fn removed_from_json(v: &Value) -> Vec<String> {
    v.get("words_removed")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
        .unwrap_or_default()
}

/// Reads a word list file: JSON (settings file or vocab file) or lines as in `parse_entry`.
pub fn load_file(path: &std::path::Path) -> Result<Vec<Word>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let t = text.trim_start_matches('\u{feff}').trim_start();
    if t.starts_with('{') || t.starts_with('[') {
        let v: Value = serde_json::from_str(t).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(words_from_json(&v))
    } else {
        Ok(t.lines().filter_map(parse_entry).take(MAX_WORDS).collect())
    }
}

/// The default stand-alone list: %LOCALAPPDATA%\skyclimb\voice\vocab.json.
pub fn default_vocab_path() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("skyclimb").join("voice").join("vocab.json")
}

/// Writes `{"words": [...], "words_removed": [...]}`.
pub fn save_file(path: &std::path::Path, words: &[Word], removed: &[String]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let v = json!({
        "version": 1,
        "words": words.iter().map(Word::to_json).collect::<Vec<_>>(),
        "words_removed": removed,
    });
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap_or_default()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Adds `word` as a user entry, or merges into the entry with the same letters: the user's
/// casing wins, `heard` joins its sounds-like forms, and an auto entry becomes the user's.
/// Returns the index of the entry. The caller should also drop `word` from `words_removed`.
pub fn add_word(list: &mut Vec<Word>, word: &str, heard: Option<&str>, kind: Kind) -> Option<usize> {
    let word = word.split_whitespace().collect::<Vec<_>>().join(" ");
    if word.is_empty() || word.chars().count() > 40 || !word.chars().any(char::is_alphanumeric) {
        return None;
    }
    let heard = heard.map(tidy_sound).filter(|h| !h.is_empty() && letters(h) != letters(&word));
    let same = list.iter().position(|w| letters(&w.word) == letters(&word));
    let mut entry = match same {
        Some(i) => list.remove(i),
        None => Word::new(&word),
    };
    entry.word = word;
    entry.auto = false;
    if kind != Kind::Other {
        entry.kind = kind;
    }
    if let Some(h) = heard
        && !entry.sounds_like.contains(&h)
    {
        entry.sounds_like.insert(0, h);
        entry.sounds_like.truncate(MAX_SOUNDS);
    }
    // The user's words go first; the list stays bounded by dropping auto entries from the end.
    list.insert(0, entry);
    while list.len() > MAX_WORDS {
        match list.iter().rposition(|w| w.auto) {
            Some(i) => {
                list.remove(i);
            }
            None => {
                list.pop();
            }
        }
    }
    Some(0)
}

/// Lower-case ASCII letters and digits of `s`.
pub fn letters(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_parse_from_lines_and_json() {
        let w = parse_entry("UdaySinh = Uday Singh, today  sing").unwrap();
        assert_eq!(w.word, "UdaySinh");
        assert_eq!(w.sounds_like, vec!["uday singh", "today sing"]);
        assert!(!w.auto);
        let w = parse_entry("auto: app: Visual Studio Code").unwrap();
        assert!(w.auto);
        assert_eq!(w.kind, Kind::App);
        assert!(parse_entry("# comment").is_none());
        assert!(parse_entry(" = x").is_none());
        let v: Value = serde_json::from_str(
            r#"{"words":[{"word":" VS  Code "},{"word":"vs code"},{"word":""},{"word":"Rahul","sounds_like":["","Rahool"],"kind":"name"}],"words_removed":["skyclimb"]}"#,
        )
        .unwrap();
        let ws = words_from_json(&v);
        assert_eq!(ws.len(), 2);
        assert_eq!(ws[0].word, "VS Code");
        assert_eq!(ws[1].sounds_like, vec!["rahool"]);
        assert_eq!(ws[1].kind, Kind::Name);
        assert_eq!(removed_from_json(&v), vec!["skyclimb"]);
        assert_eq!(Word::from_json(&ws[1].to_json()).unwrap(), ws[1]);
    }

    #[test]
    fn adding_merges_by_letters() {
        let mut list = vec![Word::new("udaysinh").with_auto(true), Word::new("Rahul")];
        add_word(&mut list, "UdaySinh", Some("Uday Singh"), Kind::Name);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].word, "UdaySinh");
        assert!(!list[0].auto);
        assert_eq!(list[0].kind, Kind::Name);
        assert_eq!(list[0].sounds_like, vec!["uday singh"]);
        // Hearing it right adds no sounds-like form.
        add_word(&mut list, "UdaySinh", Some("udaysinh"), Kind::Other);
        assert_eq!(list[0].sounds_like.len(), 1);
        assert!(add_word(&mut list, "  ", None, Kind::Other).is_none());
    }
}
