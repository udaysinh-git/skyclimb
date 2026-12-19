//! Key plans: a `press` value that is more than one chord, so the model does not send one step per
//! key or count characters by hand. Words, separated by spaces or commas:
//!
//! ```text
//! caret N | caret end | caret before "t" | caret after "t"    caret before seen character N (0 = start)
//! select N+M | select "t" | select all                       select M seen characters from N
//! type "text"                                                 typed where the caret is (no newlines)
//! hold CHORD MS                                               keys down for MS ms, then up
//! down CHORD / up CHORD                                       keys down, later up (all up at the end)
//! wait MS                                                     pause
//! CHORD [xN]                                                  a chord, N times ("right x3", "ctrl+b")
//! ```
//!
//! A seen character is a grapheme cluster (an emoji with ZWJ, a flag, a keycap, a letter with a
//! combining mark): one caret step in text fields. "before"/"after"/select "t" find the text in the
//! field's value. Only keys that move, select, erase, format or type are allowed: no Enter, no
//! window, tab or app chords. Whatever is still down at the end, a stop or a failure is let go.

use skyclimb_input::text::{caret_index, clusters};
use skyclimb_input::{Consequence, parse_chord};

use crate::approve::{self, KeyClass};

/// One thing to send.
#[derive(Debug, Clone, PartialEq)]
pub enum KStep {
    Press(String),
    Down(String),
    Up(String),
    Wait(u64),
    Type(String),
}

/// Most keys in one plan, longest single wait or hold, longest plan.
const MAX_KEYS: usize = 400;
const MAX_WAIT_MS: u64 = 10_000;
const MAX_TOTAL_MS: u64 = 20_000;

/// The words that start a plan (a plain chord never starts with one).
const STARTS: &[&str] = &["caret", "select", "hold", "down", "up", "wait", "type"];

/// Whether `value` is a key plan rather than one chord.
pub fn is_plan(value: &str) -> bool {
    let w = value
        .split([' ', ','])
        .find(|w| !w.is_empty())
        .unwrap_or_default()
        .to_ascii_lowercase();
    STARTS.contains(&w.as_str())
}

/// Words with "quoted text" kept whole (quotes dropped, \" and \\ unescaped).
fn words(value: &str) -> Result<Vec<(String, bool)>, String> {
    let mut out = Vec::new();
    let mut it = value.chars().peekable();
    while let Some(&c) = it.peek() {
        if c == ' ' || c == ',' || c == '\t' {
            it.next();
            continue;
        }
        if c == '"' {
            it.next();
            let mut s = String::new();
            let mut closed = false;
            while let Some(c) = it.next() {
                match c {
                    '\\' => {
                        if let Some(n) = it.next() {
                            s.push(n);
                        }
                    }
                    '"' => {
                        closed = true;
                        break;
                    }
                    c => s.push(c),
                }
            }
            if !closed {
                return Err("a quoted text has no closing quote".into());
            }
            out.push((s, true));
            continue;
        }
        let mut s = String::new();
        while let Some(&c) = it.peek() {
            if c == ' ' || c == ',' || c == '\t' {
                break;
            }
            s.push(c);
            it.next();
        }
        out.push((s, false));
    }
    Ok(out)
}

/// A chord a plan may send: moves, selects, erases, formats or types; never one that submits,
/// closes, switches, pastes or opens menus.
fn allowed(chord: &str) -> Result<String, String> {
    let c = parse_chord(chord).map_err(|e| format!("{chord:?}: {e}"))?;
    let canon = c.canonical();
    match c.consequence() {
        None | Some(Consequence::Deletes | Consequence::Activates) => {}
        Some(k) => return Err(format!("{canon}: not in a key plan ({k:?}); press it as its own step").to_lowercase()),
    }
    match approve::key_class(&c) {
        KeyClass::Free | KeyClass::Erase | KeyClass::Printable => Ok(canon),
        // ctrl+b, ctrl+i, ctrl+u, ctrl with arrows, home, end, backspace or delete (formatting and
        // word moves), and shift or ctrl alone (held for a selection). Anything else, ctrl+s and
        // Enter included, is its own step.
        KeyClass::Unknown if kind(&canon) != Kind::Other => Ok(canon),
        _ => Err(format!("{canon}: not in a key plan; press it as its own step")),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Move,
    Erase,
    Text,
    Format,
    Other,
}

/// What a plan's chord does, by its canonical name.
fn kind(canon: &str) -> Kind {
    let base = canon.trim_start_matches("ctrl+").trim_start_matches("shift+");
    let ctrl = canon.starts_with("ctrl+");
    match base {
        "shift" | "ctrl" if !canon.contains('+') => Kind::Move,
        "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown" => Kind::Move,
        "backspace" | "delete" => Kind::Erase,
        "b" | "i" | "u" if ctrl => Kind::Format,
        b if !ctrl && !canon.contains("alt+") && !canon.contains("win+") && (b == "space" || b.chars().count() == 1) => Kind::Text,
        _ => Kind::Other,
    }
}

fn number(w: &str, what: &str) -> Result<u64, String> {
    w.trim_end_matches("ms")
        .parse::<u64>()
        .map_err(|_| format!("{what}: {w:?} is not a number"))
}

/// Seen-character index of the start of `needle` in `field` (first match), and its length in seen
/// characters.
fn find_seen(field: &str, needle: &str) -> Result<(usize, usize), String> {
    if needle.is_empty() {
        return Err("an empty text to find".into());
    }
    let b = field.find(needle).ok_or_else(|| format!("{needle:?} is not in the field"))?;
    let start_chars = field[..b].chars().count();
    let end_chars = start_chars + needle.chars().count();
    // A match that starts or ends inside a cluster widens to whole clusters.
    let a = caret_index(field, start_chars);
    let z = clusters(field).iter().filter(|r| r.start < end_chars).count();
    Ok((a, z.saturating_sub(a)))
}

/// Caret to before seen character `n`: from whichever end is nearer when the length is known.
fn caret_to(n: usize, total: Option<usize>, out: &mut Vec<KStep>) {
    match total {
        Some(t) if n >= t => out.push(KStep::Press("ctrl+end".into())),
        Some(t) if t - n < n => {
            out.push(KStep::Press("ctrl+end".into()));
            out.extend(std::iter::repeat_n(KStep::Press("left".into()), t - n));
        }
        _ => {
            out.push(KStep::Press("ctrl+home".into()));
            out.extend(std::iter::repeat_n(KStep::Press("right".into()), n));
        }
    }
}

/// Parses a plan. `field`: the focused field's value when it can be read (for text searches and
/// the shorter way to the caret).
pub fn parse(value: &str, field: Option<&str>) -> Result<Vec<KStep>, String> {
    let w = words(value)?;
    let total = field.map(|f| clusters(f).len());
    let need_field = || field.ok_or_else(|| "the field's text cannot be read here, so give a number".to_string());
    let mut out = Vec::new();
    let mut i = 0;
    let word = |i: usize| w.get(i).map(|(s, q)| (s.as_str(), *q));
    while let Some((s, quoted)) = word(i) {
        i += 1;
        if quoted {
            return Err(format!("{s:?}: quoted text only after caret before/after, select or type"));
        }
        match s.to_ascii_lowercase().as_str() {
            "caret" => match word(i) {
                Some(("end", false)) => {
                    i += 1;
                    out.push(KStep::Press("ctrl+end".into()));
                }
                Some((b @ ("before" | "after"), false)) => {
                    let Some((t, true)) = word(i + 1) else {
                        return Err(format!("caret {b} \"text\""));
                    };
                    i += 2;
                    let (a, n) = find_seen(need_field()?, t)?;
                    caret_to(if b == "before" { a } else { a + n }, total, &mut out);
                }
                Some((n, false)) => {
                    i += 1;
                    caret_to(number(n, "caret")? as usize, total, &mut out);
                }
                _ => return Err("caret N, caret end, caret before \"text\" or caret after \"text\"".into()),
            },
            "select" => match word(i) {
                Some(("all", false)) => {
                    i += 1;
                    out.push(KStep::Press("ctrl+a".into()));
                }
                Some((t, true)) => {
                    i += 1;
                    let (a, n) = find_seen(need_field()?, t)?;
                    caret_to(a, total, &mut out);
                    out.extend(std::iter::repeat_n(KStep::Press("shift+right".into()), n));
                }
                Some((r, false)) => {
                    i += 1;
                    let (a, n) = r.split_once('+').ok_or("select N+M (from N, M characters)")?;
                    let (a, n) = (number(a, "select")? as usize, number(n, "select")? as usize);
                    caret_to(a, total, &mut out);
                    out.extend(std::iter::repeat_n(KStep::Press("shift+right".into()), n));
                }
                None => return Err("select N+M, select \"text\" or select all".into()),
            },
            "type" => {
                let Some((t, true)) = word(i) else {
                    return Err("type \"text\"".into());
                };
                i += 1;
                if t.contains(['\n', '\r']) {
                    return Err("type in a key plan has no newlines; press enter as its own step".into());
                }
                out.push(KStep::Type(t.to_string()));
            }
            "hold" => {
                let (Some((c, false)), Some((ms, false))) = (word(i), word(i + 1)) else {
                    return Err("hold CHORD MS".into());
                };
                i += 2;
                let c = allowed(c)?;
                let ms = number(ms, "hold")?;
                out.push(KStep::Down(c.clone()));
                out.push(KStep::Wait(ms));
                out.push(KStep::Up(c));
            }
            "down" | "up" => {
                let Some((c, false)) = word(i) else {
                    return Err(format!("{s} CHORD"));
                };
                i += 1;
                let c = allowed(c)?;
                out.push(if s.eq_ignore_ascii_case("down") {
                    KStep::Down(c)
                } else {
                    KStep::Up(c)
                });
            }
            "wait" => {
                let Some((ms, false)) = word(i) else {
                    return Err("wait MS".into());
                };
                i += 1;
                out.push(KStep::Wait(number(ms, "wait")?));
            }
            chord => {
                let c = allowed(chord)?;
                let mut n = 1;
                if let Some((x, false)) = word(i)
                    && let Some(k) = x.strip_prefix(['x', 'X']).and_then(|k| k.parse::<usize>().ok())
                {
                    i += 1;
                    n = k;
                }
                out.extend(std::iter::repeat_n(KStep::Press(c), n));
            }
        }
    }
    check(&out)?;
    Ok(out)
}

/// The limits, and every `up` matching a `down`.
fn check(steps: &[KStep]) -> Result<(), String> {
    if steps.is_empty() {
        return Err("an empty key plan".into());
    }
    let keys = steps.iter().filter(|s| matches!(s, KStep::Press(_) | KStep::Down(_))).count();
    if keys > MAX_KEYS {
        return Err(format!("{keys} keys in one plan; at most {MAX_KEYS}"));
    }
    let mut total = 0u64;
    let mut down: Vec<&str> = Vec::new();
    for s in steps {
        match s {
            KStep::Wait(ms) if *ms > MAX_WAIT_MS => return Err(format!("a wait or hold of {ms} ms; at most {MAX_WAIT_MS}")),
            KStep::Wait(ms) => total += ms,
            KStep::Down(c) => down.push(c),
            KStep::Up(c) => match down.iter().position(|d| d == c) {
                Some(p) => {
                    down.remove(p);
                }
                None => return Err(format!("up {c} without down {c}")),
            },
            _ => {}
        }
    }
    if total > MAX_TOTAL_MS {
        return Err(format!("{total} ms of waiting in one plan; at most {MAX_TOTAL_MS}"));
    }
    Ok(())
}

/// The chord that classifies the plan at the gate: the most consequential one in it (erase over
/// free, typing as a printable key, formatting chords over everything else).
pub fn representative(steps: &[KStep]) -> String {
    let rank = |c: &str| -> u8 {
        match kind(c) {
            Kind::Move => 0,
            Kind::Erase => 1,
            Kind::Text => 2,
            Kind::Format | Kind::Other => 3,
        }
    };
    let mut best = ("right".to_string(), 0u8);
    for s in steps {
        let (c, r) = match s {
            KStep::Press(c) | KStep::Down(c) => (c.clone(), rank(c)),
            KStep::Type(_) => ("a".to_string(), 2),
            _ => continue,
        };
        if r > best.1 {
            best = (c, r);
        }
    }
    best.0
}

/// A short account of the plan for the reply: "caret 12, select 3, ctrl+b" style counts.
pub fn summary(steps: &[KStep]) -> String {
    let mut parts: Vec<(String, usize)> = Vec::new();
    for s in steps {
        let t = match s {
            KStep::Press(c) => c.clone(),
            KStep::Down(c) => format!("down {c}"),
            KStep::Up(c) => format!("up {c}"),
            KStep::Wait(ms) => format!("wait {ms}ms"),
            KStep::Type(t) => format!("type {} chars", t.chars().count()),
        };
        match parts.last_mut() {
            Some(l) if l.0 == t => l.1 += 1,
            _ => parts.push((t, 1)),
        }
    }
    parts
        .iter()
        .map(|(t, n)| if *n > 1 { format!("{t} x{n}") } else { t.clone() })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &str, f: Option<&str>) -> Vec<KStep> {
        parse(v, f).unwrap_or_else(|e| panic!("{v}: {e}"))
    }

    #[test]
    fn plans_are_told_apart_from_chords() {
        for v in [
            "caret 3",
            "select 1+2 ctrl+b",
            "hold right 800",
            "down shift",
            "type \"x\"",
            "wait 50",
        ] {
            assert!(is_plan(v), "{v}");
        }
        for v in ["ctrl+s", "right", "enter", "shift+tab", ""] {
            assert!(!is_plan(v), "{v}");
        }
    }

    #[test]
    fn caret_and_selection_count_seen_characters() {
        let field = "ab👨\u{200d}👩\u{200d}👧cd🔥e";
        // 7 seen: a b family c d fire e.
        assert_eq!(summary(&p("caret 2", Some(field))), "ctrl+home, right x2");
        // Nearer from the end.
        assert_eq!(summary(&p("caret 6", Some(field))), "ctrl+end, left");
        assert_eq!(summary(&p("select 1+2 ctrl+b", None)), "ctrl+home, right, shift+right x2, ctrl+b");
        assert_eq!(
            summary(&p("select \"🔥\" delete", Some(field))),
            "ctrl+end, left x2, shift+right, delete"
        );
        assert_eq!(
            summary(&p("caret after \"cd\" type \"🐛\"", Some(field))),
            "ctrl+end, left x2, type 1 chars"
        );
        assert_eq!(
            summary(&p("select \"👨\u{200d}👩\u{200d}👧\"", Some(field))),
            "ctrl+home, right x2, shift+right"
        );
        assert!(parse("select \"zz\"", Some(field)).unwrap_err().contains("not in the field"));
        assert!(parse("caret before \"a\"", None).unwrap_err().contains("give a number"));
    }

    #[test]
    fn held_keys_and_pairs() {
        assert_eq!(
            p("hold right 800", None),
            vec![KStep::Down("right".into()), KStep::Wait(800), KStep::Up("right".into())]
        );
        assert_eq!(
            summary(&p("down shift, right x3, up shift", None)),
            "down shift, right x3, up shift"
        );
        assert!(parse("up shift", None).is_err());
        assert!(parse("hold right 20000", None).is_err());
        assert!(parse("wait 9000 wait 9000 wait 9000", None).is_err());
        assert!(parse("right x500", None).is_err());
    }

    #[test]
    fn only_editing_keys_go_in_a_plan() {
        for bad in [
            "caret 1 f5",
            "caret 1 enter",
            "caret 1 alt+f4",
            "caret 1 ctrl+w",
            "caret 1 ctrl+v",
            "caret 1 win+r",
            "caret 1 alt",
            "caret 1 ctrl+s",
            "caret 1 ctrl+enter",
            "caret 1 shift+delete",
        ] {
            assert!(parse(bad, None).is_err(), "{bad}");
        }
        for good in [
            "caret 1 ctrl+b",
            "caret 1 ctrl+i",
            "caret 1 backspace x2",
            "caret 1 delete",
            "caret 1 ctrl+shift+left",
            "hold space 300",
            "hold a 100",
        ] {
            assert!(parse(good, None).is_ok(), "{good}");
        }
        assert!(parse("type \"a\nb\"", None).is_err());
    }

    #[test]
    fn the_gate_sees_the_most_consequential_key() {
        assert_eq!(representative(&p("caret 3", None)), "right");
        assert_eq!(representative(&p("select 1+2 delete", None)), "delete");
        assert_eq!(representative(&p("select 1+2 ctrl+b", None)), "ctrl+b");
        assert_eq!(representative(&p("caret 1 type \"x\"", None)), "a");
    }
}
