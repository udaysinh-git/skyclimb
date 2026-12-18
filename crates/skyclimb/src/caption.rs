//! Replies written on screen (show, do not talk). The pop-up sends what the model said, a question
//! back to the user, a failure or a short status over the control pipe; this draws it as a reply card
//! on the overlay. With marks the agent drew just now, the card sits beside the first one with a leader
//! line to it and keeps clear of the others; otherwise it is a caption above the bar. Display only:
//! nothing here reads or changes any window, and the overlay keeps it out of the agent's own pictures.
//!
//! Pipe form: `caption [answer|question|failed|status] [bar=L,T,R,B] [at=X,Y] :TEXT`, and
//! `caption clear`. A new answer replaces the one on screen; the same answer growing (the model still
//! writing) updates it in place.

use std::sync::Mutex;
use std::time::Duration;

use skyclimb_overlay::{AnnotId, AnnotOptions, Clear, Geom, Overlay, Rect, ReplyKind, Shape};

use crate::marks;

/// Annotation groups: the reply card and the status line.
pub const REPLY_GROUP: &str = "reply";
pub const STATUS_GROUP: &str = "status";
/// Marks drawn within this long count as what the reply is about.
const RECENT: Duration = Duration::from_secs(90);
/// A status line stays this long unless the next one or the reply replaces it.
const STATUS_MS: u32 = 8000;

/// One parsed `caption` command.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub kind: ReplyKind,
    pub bar: Option<Rect>,
    pub at: Option<(i32, i32)>,
    pub text: String,
}

/// Parses the words before the colon and the text after it.
pub fn parse(rest: &str) -> Result<Line, String> {
    let (opts, text) = rest.split_once(':').ok_or("caption needs :TEXT")?;
    let mut line = Line {
        kind: ReplyKind::Answer,
        bar: None,
        at: None,
        text: crate::serve::pipe_text(text),
    };
    for w in opts.split_whitespace() {
        let nums = |v: &str, n: usize| -> Result<Vec<i32>, String> {
            let v: Vec<i32> = v
                .split(',')
                .map(|x| x.trim().parse::<i32>())
                .collect::<Result<_, _>>()
                .map_err(|_| format!("bad numbers {v:?}"))?;
            if v.len() == n {
                Ok(v)
            } else {
                Err(format!("want {n} numbers, got {}", v.len()))
            }
        };
        match w {
            "answer" => line.kind = ReplyKind::Answer,
            "question" => line.kind = ReplyKind::Question,
            "failed" => line.kind = ReplyKind::Failed,
            "status" => line.kind = ReplyKind::Status,
            _ if w.starts_with("bar=") => {
                let v = nums(&w[4..], 4)?;
                if v[2] > v[0] && v[3] > v[1] {
                    line.bar = Some(Rect {
                        left: v[0],
                        top: v[1],
                        right: v[2],
                        bottom: v[3],
                    });
                }
            }
            _ if w.starts_with("at=") => {
                let v = nums(&w[3..], 2)?;
                line.at = Some((v[0], v[1]));
            }
            _ => return Err(format!("bad caption option {w:?}")),
        }
    }
    if line.text.trim().is_empty() {
        return Err("caption needs text".into());
    }
    Ok(line)
}

/// What the card is about: the first recent mark, with the other marks to keep clear of.
pub fn anchor(recent: &[[i32; 4]]) -> (Option<Rect>, Vec<Rect>) {
    let rect = |r: &[i32; 4]| Rect {
        left: r[0],
        top: r[1],
        right: r[2],
        bottom: r[3],
    };
    match recent.split_first() {
        Some((first, rest)) => (Some(rect(first)), rest.iter().map(rect).collect()),
        None => (None, Vec::new()),
    }
}

#[derive(Default)]
struct Shown {
    reply: Option<(AnnotId, String)>,
    status: Option<AnnotId>,
    /// The last answer, for "show that again".
    last: Option<Line>,
}

/// The reply and status cards on screen.
pub struct Captions {
    slot: crate::safety::OvSlot,
    marks: marks::View,
    shown: Mutex<Shown>,
}

impl Captions {
    pub fn new(slot: crate::safety::OvSlot, marks: marks::View) -> Captions {
        Captions {
            slot,
            marks,
            shown: Mutex::default(),
        }
    }

    /// The overlay, if it is running. The control pipe starts it through the engine when it is not.
    pub fn overlay(&self) -> Option<Overlay> {
        self.slot.lock().ok().and_then(|g| g.clone())
    }

    /// Shows `line` on `ov`. Returns a short reply for the pipe.
    pub fn show(&self, ov: &Overlay, line: Line) -> String {
        let Ok(mut shown) = self.shown.lock() else {
            return "captions unavailable".into();
        };
        let at = line.at.or_else(skyclimb_overlay::diag::cursor_pos).unwrap_or((0, 0));
        if line.kind == ReplyKind::Status {
            let shape = Shape::Reply {
                text: line.text.clone(),
                kind: ReplyKind::Status,
                about: None,
                near: line.bar,
                at,
                avoid: Vec::new(),
            };
            if let Some(id) = shown.status
                && ov.update(id, Geom::Text(line.text.clone())).is_ok()
            {
                return "status updated".into();
            }
            let _ = ov.clear(Clear::Group(STATUS_GROUP.into()));
            shown.status = ov.annotate(shape, AnnotOptions::group(STATUS_GROUP).ttl(STATUS_MS)).ok();
            return if shown.status.is_some() {
                "status shown".into()
            } else {
                "status not shown".into()
            };
        }
        // The answer replaces the status line.
        if shown.status.take().is_some() {
            let _ = ov.clear(Clear::Group(STATUS_GROUP.into()));
        }
        // The same answer, longer now: grow it in place.
        if let Some((id, was)) = &shown.reply
            && line.text.starts_with(was.as_str())
            && line.kind == shown.last.as_ref().map_or(ReplyKind::Answer, |l| l.kind)
            && ov.update(*id, Geom::Text(line.text.clone())).is_ok()
        {
            let id = *id;
            shown.reply = Some((id, line.text.clone()));
            shown.last = Some(line);
            return "caption updated".into();
        }
        let (about, avoid) = anchor(&self.marks.recent(RECENT));
        let ttl = skyclimb_overlay::reply::read_ms(&line.text);
        let shape = Shape::Reply {
            text: line.text.clone(),
            kind: line.kind,
            about,
            near: line.bar,
            at,
            avoid,
        };
        let _ = ov.clear(Clear::Group(REPLY_GROUP.into()));
        match ov.annotate(shape, AnnotOptions::group(REPLY_GROUP).ttl(ttl)) {
            Ok(id) => {
                shown.reply = Some((id, line.text.clone()));
                shown.last = Some(line);
                format!("caption shown{}", if about.is_some() { " beside a mark" } else { "" })
            }
            Err(e) => format!("caption not shown: {e}"),
        }
    }

    /// Takes the reply and status cards away.
    pub fn clear(&self, ov: Option<&Overlay>) {
        if let Ok(mut s) = self.shown.lock() {
            s.reply = None;
            s.status = None;
        }
        if let Some(ov) = ov {
            let _ = ov.clear(Clear::Group(REPLY_GROUP.into()));
            let _ = ov.clear(Clear::Group(STATUS_GROUP.into()));
        }
    }

    /// "Clear the screen": the cards and every mark go. Returns how many marks went.
    pub fn clear_screen(&self) -> usize {
        let ov = self.overlay();
        self.clear(ov.as_ref());
        self.marks.clear_all()
    }

    /// The last answer, for "show that again".
    pub fn last(&self) -> Option<Line> {
        self.shown.lock().ok().and_then(|s| s.last.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_lines_parse() {
        let l = parse("question bar=100,900,500,944 at=10,20 :Which folder?").unwrap();
        assert_eq!(l.kind, ReplyKind::Question);
        assert_eq!(
            l.bar,
            Some(Rect {
                left: 100,
                top: 900,
                right: 500,
                bottom: 944
            })
        );
        assert_eq!(l.at, Some((10, 20)));
        assert_eq!(l.text, "Which folder?");
        let l = parse(":Done: saved to Reports").unwrap();
        assert_eq!(l.kind, ReplyKind::Answer);
        assert_eq!(l.text, "Done: saved to Reports");
        // An empty bar (hidden) is no bar.
        assert_eq!(parse("bar=0,0,0,0 :x").unwrap().bar, None);
        assert!(parse("status").is_err());
        assert!(parse("loud :x").is_err());
        assert!(parse("bar=1,2 :x").is_err());
        assert!(parse(":   ").is_err());
    }

    #[test]
    fn the_first_recent_mark_is_what_the_reply_is_about() {
        let (about, avoid) = anchor(&[[10, 10, 50, 30], [100, 10, 140, 30], [200, 10, 240, 30]]);
        assert_eq!(about.map(|r| r.left), Some(10));
        assert_eq!(avoid.iter().map(|r| r.left).collect::<Vec<_>>(), vec![100, 200]);
        let (about, avoid) = anchor(&[]);
        assert!(about.is_none() && avoid.is_empty());
    }
}
