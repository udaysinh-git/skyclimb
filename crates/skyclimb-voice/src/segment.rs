//! Turns a growing transcript into clauses that can be acted on while the user keeps talking.
//!
//! A clause is cut when
//! - the user pauses (the caller measures silence and calls `cut_on_pause`),
//! - the recogniser ends its segment on its own (`on_segment_end`), or
//! - a joining word ("then", "and then", "after that") is followed by more speech, which means
//!   the words before it are complete (`on_partial`). "next" is not one: it is too often part of
//!   the command ("play the next song", "go to the next tab").
//!
//! The open recogniser segment can hold several clauses; `committed` counts the words of it that
//! have already been sent.

const JOINERS: &[&[&str]] = &[&["and", "then"], &["after", "that"], &["and", "after", "that"], &["then"]];

#[derive(Debug, Default)]
pub struct Segmenter {
    committed: usize,
}

impl Segmenter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Words of the open segment already sent as clauses.
    pub fn committed(&self) -> usize {
        self.committed
    }

    /// Words of `text` not yet sent.
    pub fn pending(&self, text: &str) -> String {
        text.split_whitespace().skip(self.committed).collect::<Vec<_>>().join(" ")
    }

    /// Called on every changed partial. Returns clauses that a joining word has closed.
    pub fn on_partial(&mut self, text: &str) -> Vec<String> {
        let words: Vec<&str> = text.split_whitespace().collect();
        let mut out = Vec::new();
        'scan: loop {
            let start = self.committed;
            // Need at least one word before the joiner and one word after it.
            for i in (start + 1)..words.len() {
                // Longest joiner first so "and then" wins over "then".
                let mut best: Option<usize> = None;
                for j in JOINERS {
                    if i + j.len() < words.len() && words[i..i + j.len()] == **j {
                        best = Some(best.map_or(j.len(), |b: usize| b.max(j.len())));
                    }
                }
                if let Some(len) = best {
                    let clause = strip_leading_joiner(&words[start..i].join(" "));
                    self.committed = i + len;
                    if !clause.is_empty() {
                        out.push(clause);
                    }
                    continue 'scan;
                }
            }
            break;
        }
        out
    }

    /// The recogniser segment ended (pause or model endpoint) with `final_text`. Returns the
    /// unsent remainder as a clause and starts counting from zero for the next segment.
    pub fn on_segment_end(&mut self, final_text: &str) -> Option<String> {
        let rest = self.pending(final_text);
        self.committed = 0;
        let rest = strip_leading_joiner(&rest);
        if rest.is_empty() { None } else { Some(rest) }
    }
}

fn strip_leading_joiner(s: &str) -> String {
    let words: Vec<&str> = s.split_whitespace().collect();
    // Longest joiner first, so "and then click" loses both words.
    let mut joiners: Vec<&[&str]> = JOINERS.to_vec();
    joiners.sort_by_key(|j| std::cmp::Reverse(j.len()));
    for j in joiners {
        if words.len() >= j.len() && words[..j.len()] == *j {
            return words[j.len()..].join(" ");
        }
    }
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_then_once_more_words_arrive() {
        let mut s = Segmenter::new();
        assert!(s.on_partial("open settings").is_empty());
        assert!(s.on_partial("open settings then").is_empty());
        assert_eq!(s.on_partial("open settings then go"), vec!["open settings"]);
        assert!(s.on_partial("open settings then go to personalization").is_empty());
        assert_eq!(s.pending("open settings then go to personalization"), "go to personalization");
        assert_eq!(
            s.on_segment_end("open settings then go to personalization").as_deref(),
            Some("go to personalization")
        );
        assert_eq!(s.pending("turn on dark mode"), "turn on dark mode");
    }

    #[test]
    fn and_then_is_one_joiner() {
        let mut s = Segmenter::new();
        assert_eq!(s.on_partial("open notepad and then type hello"), vec!["open notepad"]);
        assert_eq!(s.on_segment_end("open notepad and then type hello").as_deref(), Some("type hello"));
    }

    #[test]
    fn several_clauses_in_one_partial() {
        let mut s = Segmenter::new();
        assert_eq!(
            s.on_partial("open settings then go to colors then pick blue"),
            vec!["open settings", "go to colors"]
        );
    }

    #[test]
    fn next_is_part_of_the_command() {
        let mut s = Segmenter::new();
        assert!(s.on_partial("play the next song").is_empty());
        assert_eq!(s.on_segment_end("play the next song").as_deref(), Some("play the next song"));
        assert!(s.on_partial("go to the next tab and next one").is_empty());
        assert_eq!(s.on_segment_end("next slide").as_deref(), Some("next slide"));
    }

    #[test]
    fn leading_joiner_is_dropped_at_segment_end() {
        let mut s = Segmenter::new();
        assert_eq!(s.on_segment_end("then click save").as_deref(), Some("click save"));
        assert_eq!(s.on_segment_end("").as_deref(), None);
    }
}
