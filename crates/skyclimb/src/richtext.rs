//! A text field read back with its formatting, compactly, and the counts a model should not do by
//! hand: `snapshot` window wN, image "eN text".
//!
//! ```text
//! e7 text "Paul is strong 12" (17 chars, 17 seen, 17 utf16; digits 1,2 sum 3; at 14:05:09)
//! base Arial 16px
//! bold 8+6 "strong"
//! italic 15+2 "12"
//! font Wingdings 0+4 "Paul"
//! 24px 15+1 "1"
//! ```
//!
//! Positions are `index+length` in characters as seen (a ZWJ emoji is one), the same numbers a
//! press value `select N+M` takes. The runs come from UI Automation's TextPattern (worker side).

use std::fmt::Write as _;

use skyclimb_input::text::clusters;

/// One stretch of text with the same attributes. None: the app does not say.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub text: String,
    /// CSS-style weight: 400 normal, 700 bold.
    pub weight: Option<i32>,
    pub italic: Option<bool>,
    pub font: Option<String>,
    /// Points, as UI Automation gives them.
    pub size: Option<f64>,
}

/// Longest text shown for one range in a line.
const SHOW: usize = 24;
/// The whole reply stays under this many bytes.
const CAP: usize = 2400;

fn quote_short(s: &str) -> String {
    let n = s.chars().count();
    let t: String = s.chars().take(SHOW).collect();
    let more = if n > SHOW { "…" } else { "" };
    format!("{:?}", format!("{t}{more}"))
}

/// Characters as seen (grapheme clusters, approximately), Unicode scalars, UTF-16 units.
pub fn lengths(text: &str) -> (usize, usize, usize) {
    (clusters(text).len(), text.chars().count(), text.encode_utf16().count())
}

/// "digits 1,2,5 sum 8", or "no digits".
pub fn digits(text: &str) -> String {
    let d: Vec<u32> = text.chars().filter_map(|c| c.to_digit(10).filter(|_| c.is_ascii_digit())).collect();
    if d.is_empty() {
        return "no digits".into();
    }
    let list: Vec<String> = d.iter().take(40).map(u32::to_string).collect();
    let more = if d.len() > 40 { ",…" } else { "" };
    format!("digits {}{more} sum {}", list.join(","), d.iter().sum::<u32>())
}

/// The counts line for a text: lengths, digits and the local time.
pub fn counts(text: &str, now: (u16, u16, u16)) -> String {
    let (seen, chars, utf16) = lengths(text);
    format!(
        "{chars} chars, {seen} seen, {utf16} utf16; {}; at {:02}:{:02}:{:02}",
        digits(text),
        now.0,
        now.1,
        now.2
    )
}

/// Local time now: (hour, minute, second).
pub fn local_now() -> (u16, u16, u16) {
    crate::sys::win32::local_hms()
}

fn bold(r: &Run) -> bool {
    r.weight.is_some_and(|w| w >= 600)
}

/// The most common value of `f` by characters (the field's base), if any run has one.
fn base_of<T: PartialEq + Clone>(runs: &[Run], f: impl Fn(&Run) -> Option<T>) -> Option<T> {
    let mut tally: Vec<(T, usize)> = Vec::new();
    for r in runs {
        if let Some(v) = f(r) {
            let n = r.text.chars().count();
            match tally.iter_mut().find(|(t, _)| *t == v) {
                Some(e) => e.1 += n,
                None => tally.push((v, n)),
            }
        }
    }
    tally.into_iter().max_by_key(|e| e.1).map(|e| e.0)
}

fn size_text(s: f64) -> String {
    let px = s * 96.0 / 72.0;
    if (px - px.round()).abs() < 0.05 {
        format!("{}px", px.round() as i64)
    } else {
        format!("{px:.1}px")
    }
}

/// The compact read: the counts line, the base font, then one line per attribute that differs
/// from it, with `index+length` ranges in characters as seen.
pub fn render(label: &str, runs: &[Run], now: (u16, u16, u16)) -> String {
    let text: String = runs.iter().map(|r| r.text.as_str()).collect();
    let mut out = format!("{label} text {} ({})\n", quote_short_long(&text), counts(&text, now));
    if runs.is_empty() || text.is_empty() {
        return out;
    }
    // Where each run starts and ends, in seen characters.
    let cl = clusters(&text);
    let seen_at = |char_index: usize| cl.iter().take_while(|r| r.end <= char_index).count();
    let mut spans = Vec::with_capacity(runs.len());
    let mut at = 0usize;
    for r in runs {
        let n = r.text.chars().count();
        spans.push((seen_at(at), seen_at(at + n), r));
        at += n;
    }
    let font0 = base_of(runs, |r| r.font.clone());
    let size0 = base_of(runs, |r| r.size.map(|s| (s * 100.0).round() as i64));
    let mut base = Vec::new();
    if let Some(f) = &font0 {
        base.push(f.clone());
    }
    if let Some(s) = size0 {
        base.push(size_text(s as f64 / 100.0));
    }
    if !base.is_empty() {
        let _ = writeln!(out, "base {}", base.join(" "));
    }
    let any_attr = runs
        .iter()
        .any(|r| r.weight.is_some() || r.italic.is_some() || r.font.is_some() || r.size.is_some());
    if !any_attr {
        out.push_str("(the app gives no formatting for this text)\n");
        return out;
    }
    // One line per kind: ranges merged where they touch.
    let mut line = |name: String, pick: &dyn Fn(&Run) -> bool| {
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (a, b, r) in &spans {
            if b > a && pick(r) {
                match ranges.last_mut() {
                    Some(l) if l.1 == *a => l.1 = *b,
                    _ => ranges.push((*a, *b)),
                }
            }
        }
        if ranges.is_empty() {
            return;
        }
        let parts: Vec<String> = ranges
            .iter()
            .map(|(a, b)| {
                let s: String = cl[*a..*b].iter().map(|r| text_slice(&text, r.clone())).collect();
                format!("{a}+{} {}", b - a, quote_short(&s))
            })
            .collect();
        let _ = writeln!(out, "{name} {}", parts.join(", "));
    };
    line("bold".into(), &|r| bold(r));
    line("italic".into(), &|r| r.italic == Some(true));
    let mut fonts: Vec<String> = runs.iter().filter_map(|r| r.font.clone()).collect();
    fonts.dedup();
    let mut seen_fonts: Vec<String> = Vec::new();
    for f in fonts {
        if Some(&f) == font0.as_ref() || seen_fonts.contains(&f) {
            continue;
        }
        seen_fonts.push(f.clone());
        let g = f.clone();
        line(format!("font {f}"), &move |r| r.font.as_deref() == Some(g.as_str()));
    }
    let mut sizes: Vec<i64> = runs.iter().filter_map(|r| r.size.map(|s| (s * 100.0).round() as i64)).collect();
    sizes.sort_unstable();
    sizes.dedup();
    for s in sizes {
        if Some(s) == size0 {
            continue;
        }
        line(size_text(s as f64 / 100.0), &move |r| {
            r.size.map(|x| (x * 100.0).round() as i64) == Some(s)
        });
    }
    if out.len() > CAP {
        let mut cut = CAP;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str("\n… (more formatting; select a smaller range)\n");
    }
    out
}

/// A slice of `text` by char range.
fn text_slice(text: &str, r: std::ops::Range<usize>) -> String {
    text.chars().skip(r.start).take(r.end - r.start).collect()
}

/// The whole text when short, else its start and end.
fn quote_short_long(text: &str) -> String {
    let n = text.chars().count();
    if n <= 400 {
        return format!("{text:?}");
    }
    let head: String = text.chars().take(300).collect();
    let tail: String = text.chars().skip(n - 80).collect();
    format!("{:?}", format!("{head} … {tail}"))
}

/// "eN text" (any case, extra spaces allowed): the element number.
pub fn text_request(image: &str) -> Option<u64> {
    let mut it = image.split_whitespace();
    let e = it.next()?;
    let n = e.strip_prefix(['e', 'E'])?.parse::<u64>().ok()?;
    (it.next()?.eq_ignore_ascii_case("text") && it.next().is_none()).then_some(n)
}

impl crate::act::Engine {
    /// `snapshot` window wN, image "eN text": the field's text with its formatting and counts. A
    /// read like the outline: never a password field, never skyclimb's own windows.
    pub fn rich_text(&mut self, window: &str, r: u64) -> Result<String, String> {
        use crate::session::Lookup;
        use crate::sys::uia::Fresh;
        let t0 = std::time::Instant::now();
        let shared = self.worker.clone();
        let mut guard = crate::link::lock(&shared)?;
        let worker = &mut *guard;
        let win = self.session.win(window)?;
        if !win.id.alive() {
            return Err(format!("w{} is gone", win.n));
        }
        let h = win.id.hwnd;
        if crate::sys::win32::is_own_ui_window(h) {
            return Err("refused: that is one of skyclimb's own windows".into());
        }
        let key = match win.refs.lookup(r) {
            Lookup::Live(k) => k.clone(),
            Lookup::Retired => return Err(format!("stale e{r}")),
            Lookup::Unknown => return Err(format!("unknown e{r} in w{}: snapshot first", win.n)),
        };
        match crate::act::refresh(worker, h, &key) {
            Fresh::Node(n) if n.password => return Err("refused: that is a password field".into()),
            Fresh::Node(_) => {}
            Fresh::Gone => return Err(format!("e{r} is gone")),
            _ => {}
        }
        let label = format!("e{r}");
        let out = match worker.rich_text(h, &key, &label, crate::act::JOB_TIMEOUT) {
            Ok(Ok(Some(s))) => s,
            Ok(Ok(None)) => format!("e{r} has no text pattern: its value in the outline is all there is\n"),
            Ok(Err(e)) => return Err(format!("e{r} text: {e}")),
            Err(e) => {
                let why = crate::act::why_unanswered(&e, "text read");
                return Err(format!("{why}{}", crate::act::respawn(worker)));
            }
        };
        drop(guard);
        self.record(&[
            ("op", crate::log::V::S("rich_text")),
            ("us", crate::log::V::U(t0.elapsed().as_micros() as u64)),
        ]);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(t: &str, w: i32, i: bool, f: &str, s: f64) -> Run {
        Run {
            text: t.into(),
            weight: Some(w),
            italic: Some(i),
            font: Some(f.into()),
            size: Some(s),
        }
    }

    #[test]
    fn a_formatted_field_reads_back_compactly_with_seen_positions() {
        let runs = vec![
            run("Paul", 400, false, "Wingdings", 12.0),
            run("👨\u{200d}👩\u{200d}👧 is ", 400, false, "Arial", 12.0),
            run("strong", 700, false, "Arial", 12.0),
            run(" ", 400, false, "Arial", 12.0),
            run("1", 400, true, "Arial", 18.0),
            run("2", 400, true, "Arial", 12.0),
        ];
        let r = render("e7", &runs, (14, 5, 9));
        // Invisible joiners show as escapes, so the model sees them.
        assert!(r.starts_with("e7 text \"Paul👨\\u{200d}👩\\u{200d}👧 is strong 12\""), "{r}");
        // 21 scalars, 16 seen (the family is one), 2 digits.
        assert!(
            r.contains("seen") && r.contains("digits 1,2 sum 3") && r.contains("at 14:05:09"),
            "{r}"
        );
        assert!(r.contains("base Arial 16px"), "{r}");
        assert!(r.contains("bold 9+6 \"strong\""), "{r}");
        assert!(r.contains("italic 16+2 \"12\""), "{r}");
        assert!(r.contains("font Wingdings 0+4 \"Paul\""), "{r}");
        assert!(r.contains("24px 16+1 \"1\""), "{r}");
        assert!(r.len() < 400, "{r}");
    }

    #[test]
    fn counts_are_exact() {
        let (seen, chars, utf16) = lengths("a🏋\u{fe0f}\u{200d}♂\u{fe0f}é");
        assert_eq!((seen, chars, utf16), (3, 7, 8));
        assert_eq!(digits("x9y10"), "digits 9,1,0 sum 10");
        assert_eq!(digits("none"), "no digits");
        assert_eq!(digits("٣"), "no digits");
        assert!(counts("ab", (9, 0, 1)).ends_with("at 09:00:01"));
    }

    #[test]
    fn plain_text_says_so() {
        let r = render(
            "e2",
            &[Run {
                text: "hi".into(),
                weight: None,
                italic: None,
                font: None,
                size: None,
            }],
            (0, 0, 0),
        );
        assert!(r.contains("no formatting"), "{r}");
    }
}
