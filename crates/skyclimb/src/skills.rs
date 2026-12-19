//! Short how-to notes for kinds of task the tools handle in a particular way (drawing shapes,
//! captcha-style picture tasks, text edited under rules). They are not in every prompt: a window's
//! outline carries the one that fits its title, once per window, and the model can read any of them
//! with `note` op read, app "skills" (the list) or "skills NAME". General methods, no answers.

use std::collections::HashSet;
use std::sync::Mutex;

pub struct Skill {
    pub name: &'static str,
    /// Lowercase words in a window title that call for it.
    keys: &'static [&'static str],
    pub text: &'static str,
}

pub const SKILLS: &[Skill] = &[
    Skill {
        name: "drawing",
        keys: &["circle", "draw", "paint", "sketch", "whiteboard", "canvas"],
        text: "Drawing with the mouse: take a picture (snapshot image window) for cN. Find exact centres with find window cN name \"dot\" (or \"shape\", \"shapes\", \"blob red\", \"colour X,Y\"), never by eye: a few pixels off costs accuracy. Draw in one call: act window cN, op drag, ref \"x,y\" (the centre found), value \"circle rR tMS\" (also ellipse, arc, line X,Y, path, curve, bezier, hold MS; cw|ccw, ease). Keep every point inside the picture and the shape clear of other controls. For a circle keep r about a third of the play area's shorter side and t500 to t900; on \"too slow\" use a shorter t, on \"too close\" a larger r. Pick tools and colours by clicking them first.",
    },
    Skill {
        name: "captcha",
        keys: &["captcha", "robot", "verify you are human", "verification"],
        text: "Picture puzzles: one picture of the window, then decide and act in one batch (picture clicks: act window cN, ref \"x,y\" per tile, then the Verify or Next button by name). For small images take a picture of that element only (snapshot image eN): it is cheaper and sharper. Read text in images carefully before typing it. Drag puzzles: act cN op drag, ref \"x1,y1\", value \"x2,y2\" (or path X,Y X,Y for a route). Held keys: press value \"hold right 800\" or \"down shift, right x3, up shift\". Find colours and centres with find window cN name \"blob COLOUR\", \"dot\" or \"colour X,Y\". Levels that need reactions faster than a turn (moving targets, timing) say so to the user.",
    },
    Skill {
        name: "rules",
        keys: &["rule", "wordle", "puzzle"],
        text: "Text edited under rules: snapshot image \"eN text\" reads the field (text, bold, italic, font and size ranges, length in characters as seen, digit sum, the time). Work out the whole new text first so every earlier rule stays true. Edit in place, never retype formatted text: press on the field with a key plan, positions in characters as seen: \"caret 12 type \\\"ab\\\"\", \"select 3+2 delete\", \"select \\\"word\\\" ctrl+b\", \"caret after \\\"x\\\" type \\\"y\\\"\". Read the field back after each edit; take lengths, sums and the time from a fresh read. When the page changes the text on its own (something spreading, something to feed), arm a watch at once, not turn by turn: batch step {op:\"watch\", value:\"when has(value(eN), 'X') do delete all 'X' in eN\"} or \"every 40s do press ctrl+end in eN, type 'Y' in eN\"; several rules go in one program, separated by ;.",
    },
];

/// The skill whose words appear in `title`, if any.
pub fn for_title(title: &str) -> Option<&'static Skill> {
    let t = title.to_lowercase();
    SKILLS.iter().find(|s| s.keys.iter().any(|k| t.contains(k)))
}

/// Windows that were already given their skill this run.
static SHOWN: Mutex<Vec<(isize, &'static str)>> = Mutex::new(Vec::new());

/// The skill line for an outline of window `h` with `title`: once per window and skill.
pub fn tail(h: isize, title: &str) -> String {
    let Some(s) = for_title(title) else { return String::new() };
    let Ok(mut shown) = SHOWN.lock() else { return String::new() };
    if shown.contains(&(h, s.name)) {
        return String::new();
    }
    shown.push((h, s.name));
    if shown.len() > 64 {
        shown.remove(0);
    }
    format!("skill {}: {}\n", s.name, s.text)
}

/// `note` op read, app "skills" or "skills NAME".
pub fn read(app: &str) -> Option<String> {
    let rest = app.trim().strip_prefix("skills")?.trim();
    if rest.is_empty() {
        let names: HashSet<&str> = SKILLS.iter().map(|s| s.name).collect();
        let mut v: Vec<&str> = names.into_iter().collect();
        v.sort_unstable();
        return Some(format!("skills: {} (note op read, app \"skills NAME\")\n", v.join(", ")));
    }
    Some(match SKILLS.iter().find(|s| s.name.eq_ignore_ascii_case(rest)) {
        Some(s) => format!("skill {}: {}\n", s.name, s.text),
        None => format!(
            "no skill {rest:?}; skills: {}\n",
            SKILLS.iter().map(|s| s.name).collect::<Vec<_>>().join(", ")
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skill_comes_with_a_matching_window_once() {
        assert_eq!(for_title("Draw a circle - Google Chrome").map(|s| s.name), Some("drawing"));
        assert_eq!(for_title("House rules — Mozilla Firefox").map(|s| s.name), Some("rules"));
        assert_eq!(for_title("Captcha test - Microsoft Edge").map(|s| s.name), Some("captcha"));
        assert!(for_title("Inbox - Mail").is_none());
        assert!(tail(91, "Draw a circle").starts_with("skill drawing:"));
        assert_eq!(tail(91, "Draw a circle"), "");
        assert!(tail(92, "Draw a circle").starts_with("skill drawing:"));
    }

    #[test]
    fn the_watch_examples_in_the_rules_note_parse() {
        for p in [
            "when has(value(e5), 'X') do delete all 'X' in e5",
            "every 40s do press ctrl+end in e5, type 'Y' in e5",
            "when has(value(e5), 'X') do delete all 'X' in e5; every 40s do press ctrl+end in e5, type 'Y' in e5",
        ] {
            assert!(skyclimb_reflex::lang::parse(p).is_ok(), "{p}");
        }
    }

    #[test]
    fn skills_can_be_asked_for_and_stay_short() {
        assert!(read("skills").unwrap().contains("captcha, drawing, rules"));
        assert!(read("skills rules").unwrap().contains("eN text"));
        assert!(read("skills nope").unwrap().starts_with("no skill"));
        assert!(read("Notepad").is_none());
        for s in SKILLS {
            assert!(s.text.len() < 900, "{} is {} bytes", s.name, s.text.len());
            for bad in ['\u{2014}', '\u{2013}'] {
                assert!(!s.text.contains(bad), "{}", s.name);
            }
        }
    }
}
