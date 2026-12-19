//! The screen store's block for the model: asked for at the start of each spoken clause (`scene
//! <since>` on the engine's control pipe, on a thread of its own so listening never waits), and
//! added after the user's words when the text goes to the model. The main session gets what changed
//! since its last block; a side session starts with a full first look.
//!
//! The block is never logged: only its size, whether it was empty and how long it took.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Largest scene reply read from the pipe.
const MAX_REPLY: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub seq: u64,
    pub text: String,
    /// Nothing changed since the last block.
    pub empty: bool,
    pub took: Duration,
}

type Slot = Arc<(Mutex<Option<Option<Block>>>, Condvar)>;

#[derive(Default)]
pub struct ScreenCtx {
    pending: Option<Slot>,
    /// The seq of the last block the main session got; 0: none yet (its next block is a first look).
    pub main_seq: u64,
}

/// `%25`, `%0A`, `%0D` back to `%`, line break and return.
fn unescape(s: &str) -> String {
    s.replace("%0A", "\n").replace("%0D", "\r").replace("%25", "%")
}

/// The engine's reply: `seq N` on the first line, then the block. None when the store is off or
/// the reply is not a scene.
pub fn parse(reply: &str) -> Option<(u64, String)> {
    let text = unescape(reply);
    let (first, rest) = text.split_once('\n')?;
    let seq = first.strip_prefix("seq ")?.trim().parse().ok()?;
    let rest = rest.trim();
    if rest.is_empty() || rest.starts_with("<screen off>") {
        return None;
    }
    Some((seq, rest.to_string()))
}

/// Whether a block says nothing changed.
fn says_no_change(block: &str) -> bool {
    block.contains("(no change)")
}

/// One exchange: `scene <since>` and its parsed block.
pub fn fetch(pipe: &str, since: u64) -> Option<Block> {
    let t = Instant::now();
    let r = crate::control::exchange_up_to(pipe, &format!("scene {since}"), MAX_REPLY)
        .into_result()
        .ok()?;
    let (seq, text) = parse(&r)?;
    Some(Block {
        seq,
        empty: says_no_change(&text),
        text,
        took: t.elapsed(),
    })
}

impl ScreenCtx {
    /// Asks for the main session's block now (the clause has just begun).
    pub fn request(&mut self, pipe: &str) {
        let slot: Slot = Arc::new((Mutex::new(None), Condvar::new()));
        let (s, pipe, since) = (slot.clone(), pipe.to_string(), self.main_seq);
        let ok = std::thread::Builder::new()
            .name("screen-ctx".into())
            .spawn(move || {
                let b = fetch(&pipe, since);
                let (m, cv) = &*s;
                if let Ok(mut g) = m.lock() {
                    *g = Some(b);
                }
                cv.notify_all();
            })
            .is_ok();
        self.pending = ok.then_some(slot);
    }

    /// The block asked for at clause start, waiting at most `wait` for it. None: none asked for,
    /// not ready in time, or the store is off.
    pub fn take(&mut self, wait: Duration) -> Option<Block> {
        let slot = self.pending.take()?;
        let (m, cv) = &*slot;
        let g = m.lock().ok()?;
        let (mut g, _) = cv.wait_timeout_while(g, wait, |v| v.is_none()).ok()?;
        g.take().flatten()
    }

    /// The text for the main session: the user's words, then the block unless it says nothing
    /// changed after a block already went in. Moves the main session's seq on.
    pub fn for_main(&mut self, words: &str, b: Option<Block>) -> String {
        let Some(b) = b else { return words.to_string() };
        let first = self.main_seq == 0;
        self.main_seq = b.seq;
        if b.empty && !first {
            return words.to_string();
        }
        format!("{words}\n{}", b.text)
    }

    /// A new main session: its next block is a first look.
    pub fn reset(&mut self) {
        self.main_seq = 0;
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_becomes_a_block_after_the_words() {
        let reply = "seq 7%0A<screen w3 \"Mail\" seq 7>%0Ae4 button \"Send\"%0A100%25 done%0A</screen>";
        let (seq, text) = parse(reply).unwrap();
        assert_eq!(seq, 7);
        assert!(text.starts_with("<screen w3") && text.contains("100% done") && text.ends_with("</screen>"));
        assert!(parse("seq 3%0A<screen off>%0A</screen>").is_none());
        assert!(parse("refused: not paired").is_none());

        let mut c = ScreenCtx::default();
        let b = |seq, text: &str| Block {
            seq,
            text: text.into(),
            empty: says_no_change(text),
            took: Duration::ZERO,
        };
        // First look goes in, even when the store calls it unchanged.
        assert_eq!(
            c.for_main("open mail", Some(b(7, "<screen>(no change)</screen>"))),
            "open mail\n<screen>(no change)</screen>"
        );
        assert_eq!(c.main_seq, 7);
        // Later, no change adds nothing; a change goes in.
        assert_eq!(c.for_main("scroll", Some(b(8, "<delta>(no change)</delta>"))), "scroll");
        assert_eq!(
            c.for_main("send it", Some(b(9, "<delta>e4 pressed</delta>"))),
            "send it\n<delta>e4 pressed</delta>"
        );
        assert_eq!(c.for_main("hi", None), "hi");
        c.reset();
        assert_eq!(c.main_seq, 0);
    }

    #[test]
    fn nothing_waits_when_nothing_was_asked() {
        let mut c = ScreenCtx::default();
        let t = Instant::now();
        assert!(c.take(Duration::from_millis(200)).is_none());
        assert!(t.elapsed() < Duration::from_millis(50));
    }
}
