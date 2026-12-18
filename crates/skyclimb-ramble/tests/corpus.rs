//! Precision guards over the whole corpus: ramble may add instant commands,
//! but it must never take an action the clean words do not mean, and no
//! streaming replay may leave an action the plain grammar would not have left.

use skyclimb_intent::{Context, Intent, Parsed, parse};
use skyclimb_ramble::replay::{self, Mode};
use skyclimb_ramble::{Rambler, understand};

struct Row {
    utterance: String,
    clean: String,
    expected: Option<Intent>,
}

fn rows(name: &str, ctx: &Context) -> Vec<Row> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("corpus")
        .join(format!("{name}.tsv"));
    let text = std::fs::read_to_string(path).expect("corpus");
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let expected = match f[3] {
                "-" => None,
                "=" => match parse(f[2], ctx) {
                    Parsed::Intent { intent, .. } => Some(intent),
                    _ => None,
                },
                c => match parse(c, ctx) {
                    Parsed::Intent { intent, .. } => Some(intent),
                    other => panic!("{c}: {other:?}"),
                },
            };
            Row {
                utterance: f[1].into(),
                clean: f[2].into(),
                expected,
            }
        })
        .collect()
}

fn words(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() || c == '\'' { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn no_new_wrong_actions() {
    let ctx = Context::default();
    for set in ["tuned", "heldout"] {
        for r in rows(set, &ctx) {
            let f = understand(&r.utterance, &ctx);
            let got = f.update.command.filter(|_| f.update.settled).map(|c| c.intent);
            let plain = match parse(&r.utterance, &ctx) {
                Parsed::Intent { intent, .. } => Some(intent),
                _ => None,
            };
            if got.is_some() && got != r.expected {
                assert_eq!(got, plain, "{set}: ramble added a wrong action for {:?}", r.utterance);
            }
        }
    }
}

#[test]
fn tuned_cleaning_is_exact() {
    let ctx = Context::default();
    for r in rows("tuned", &ctx) {
        assert_eq!(
            words(&skyclimb_ramble::clean(&r.utterance, &[]).text),
            words(&r.clean),
            "{:?}",
            r.utterance
        );
    }
}

#[test]
fn replays_leave_no_new_wrong_action() {
    let ctx = Context::default();
    for set in ["tuned", "heldout"] {
        for (k, r) in rows(set, &ctx).iter().enumerate() {
            let w = replay::timeline(&r.utterance, k as u64);
            let o = replay::replay(&w, &ctx, Mode::Ramble, r.expected.as_ref(), None, None);
            if o.wrong_left && o.applied.is_some() {
                let p = replay::replay(&w, &ctx, Mode::Plain, r.expected.as_ref(), None, None);
                assert_eq!(o.applied, p.applied, "{set}: {:?}", r.utterance);
            }
        }
    }
}

#[test]
fn open_correction_holds_the_grammar() {
    let ctx = Context::default();
    let mut r = Rambler::default();
    let u = r.feed("put this on the left no wait", 0, &ctx);
    assert!(!u.settled && u.command.is_none());
    let u = r.feed("put this on the left no wait the right", 400, &ctx);
    assert!(u.settled);
    assert_eq!(u.grammar_text, "put this on the right");
    assert!(matches!(
        u.command.map(|c| c.intent),
        Some(Intent::Snap {
            zone: skyclimb_intent::Zone::Right,
            ..
        })
    ));
}

#[test]
fn trailing_partial_word_keeps_the_reading() {
    let ctx = Context::default();
    let mut r = Rambler::default();
    let u = r.feed("shove this over to the left pl", 0, &ctx);
    assert!(u.command.is_some());
    let f = r.finish("shove this over to the left please", 300, &ctx);
    assert!(f.update.hints.end_of_intent);
}
