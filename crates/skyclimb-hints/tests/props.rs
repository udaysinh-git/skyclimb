//! Property tests over random windows: every case is generated from a seed, and a failure prints it.

mod common;

use std::collections::HashSet;

use common::{Rng, random, tidy};
use skyclimb_hints::label::{self, Scheme, number_ok, parse_number};
use skyclimb_hints::order::reading_order;
use skyclimb_hints::{Filter, Grid, Hints, Options, Rect, Resolution, Update};

const CASES: u64 = 300;

fn opts() -> Options {
    Options {
        max_tags: 500,
        ..Options::default()
    }
}

/// Invariants of one shown set of tags.
fn check(h: &Hints, w: &common::Win, seed: u64) {
    let tags = h.tags();
    let view = h.view();
    let mut labels = HashSet::new();
    let mut keys = HashSet::new();
    for t in tags {
        assert!(labels.insert(t.label.clone()), "seed {seed}: duplicate label {}", t.label);
        assert!(keys.insert(t.key.clone()), "seed {seed}: element tagged twice");
        if h.filter().kinds.is_empty() {
            assert!(t.label.parse::<u32>().is_ok_and(number_ok), "seed {seed}: label {}", t.label);
        }
        let n = &w.nodes[t.node];
        assert!(
            n.taggable() && n.enabled && !n.offscreen && !n.password,
            "seed {seed}: bad node {n:?}"
        );
        assert!(
            !t.target.is_empty() && n.rect.contains_rect(&t.target),
            "seed {seed}: target outside its control"
        );
        assert!(view.contains_rect(&t.target), "seed {seed}: target outside the view");
        // Tags stay on screen when the view can hold them, and near their control.
        if view.width() >= t.tag.width() && view.height() >= t.tag.height() {
            assert!(view.contains_rect(&t.tag), "seed {seed}: tag {:?} outside view {view:?}", t.tag);
        }
        let reach = 3 * t.tag.height() + t.tag.width();
        assert!(t.tag.gap(&t.target) <= reach, "seed {seed}: tag far from its control");
        for o in &w.frame.occluders {
            assert!(!o.contains_rect(&t.target), "seed {seed}: target under an occluder");
        }
    }
    // No two tags overlap unless one is marked crowded.
    for (i, a) in tags.iter().enumerate() {
        for b in &tags[i + 1..] {
            if a.tag.intersects(&b.tag) {
                assert!(a.crowded || b.crowded, "seed {seed}: {} and {} overlap", a.label, b.label);
            }
        }
    }
    // Every label resolves to its own element.
    for t in tags {
        match h.resolve(&t.label, h.shown_at()) {
            Resolution::Hit { key, .. } => assert_eq!(key, t.key, "seed {seed}"),
            other => panic!("seed {seed}: {} resolved to {other:?}", t.label),
        }
    }
}

#[test]
fn random_windows_hold_the_invariants() {
    let mut crowded = 0usize;
    let mut total = 0usize;
    for seed in 0..CASES {
        let mut rng = Rng::new(seed);
        let dpi = [96, 120, 144, 192][rng.below(4) as usize];
        let w = random(&mut rng, dpi);
        let h = Hints::show(&w.nodes, &w.frame, Filter::all(), opts(), 0);
        check(&h, &w, seed);
        total += h.tags().len();
        crowded += h.tags().iter().filter(|t| t.crowded).count();
    }
    // These windows pile controls on top of each other, far denser than real ones; most tags still
    // find a free spot.
    assert!(total > 2000, "{total}");
    assert!((crowded as f64) < 0.15 * total as f64, "{crowded} of {total} crowded");
}

#[test]
fn tidy_windows_never_crowd() {
    for seed in 0..CASES {
        let mut rng = Rng::new(5000 + seed);
        let dpi = [96, 120, 144, 192][rng.below(4) as usize];
        let w = tidy(&mut rng, dpi);
        let h = Hints::show(&w.nodes, &w.frame, Filter::all(), opts(), 0);
        check(&h, &w, seed);
        let crowded: Vec<&str> = h.tags().iter().filter(|t| t.crowded).map(|t| t.label.as_str()).collect();
        assert!(crowded.is_empty(), "seed {seed} dpi {dpi}: crowded {crowded:?}");
    }
}

#[test]
fn numbers_never_move_to_another_control() {
    for seed in 0..CASES {
        let mut rng = Rng::new(1000 + seed);
        let mut w = random(&mut rng, 144);
        let mut h = Hints::show(&w.nodes, &w.frame, Filter::all(), opts(), 0);
        if !h.is_active() {
            continue;
        }
        // Remember every label ever shown in this generation and its element.
        let mut seen: Vec<(String, skyclimb_hints::NodeKey)> = h.tags().iter().map(|t| (t.label.clone(), t.key.clone())).collect();
        let generation = h.generation();
        for step in 0..4 {
            // Scroll everything by a random amount and drop or add a few nodes.
            let dy = rng.range(-120, 120);
            for n in w.nodes.iter_mut().skip(1) {
                n.rect = n.rect.offset(0, dy);
            }
            if rng.chance(0.5) && w.nodes.len() > 3 {
                let i = rng.range(2, w.nodes.len() as i32) as usize;
                w.nodes[i].offscreen = true;
            }
            let up = h.refresh(&w.nodes, &w.frame, 10 + step);
            if h.generation() != generation || matches!(up, Update::Cleared(_)) {
                break;
            }
            check(&h, &w, seed);
            for t in h.tags() {
                if let Some((_, k)) = seen.iter().find(|(l, _)| *l == t.label) {
                    assert_eq!(*k, t.key, "seed {seed}: label {} now points elsewhere", t.label);
                }
            }
            for (l, k) in &seen {
                match h.resolve(l, h.shown_at()) {
                    Resolution::Hit { key, .. } => assert_eq!(&key, k, "seed {seed}"),
                    Resolution::Gone { .. } => {}
                    other => panic!("seed {seed}: old label {l} gave {other:?}"),
                }
            }
            seen.extend(h.tags().iter().map(|t| (t.label.clone(), t.key.clone())));
        }
    }
}

#[test]
fn reading_order_is_a_permutation() {
    for seed in 0..CASES {
        let mut rng = Rng::new(2000 + seed);
        let n = rng.range(0, 200) as usize;
        let mut parents = vec![None];
        let mut items = Vec::new();
        for i in 1..=n {
            parents.push(Some(rng.below(i as u64) as usize));
            items.push((
                i,
                Rect::from_xywh(rng.range(0, 1500), rng.range(0, 900), rng.range(1, 300), rng.range(1, 60)),
            ));
        }
        let o = reading_order(&items, &parents);
        let mut sorted = o.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..n).collect::<Vec<_>>(), "seed {seed}");
    }
}

#[test]
fn grid_points_stay_in_their_cells() {
    for seed in 0..CASES {
        let mut rng = Rng::new(3000 + seed);
        let root = Rect::from_xywh(
            rng.range(-3000, 3000),
            rng.range(-1000, 1000),
            rng.range(30, 4000),
            rng.range(30, 2500),
        );
        let mut g = Grid::new(root, [1.0, 1.25, 1.5, 2.0][rng.below(4) as usize]);
        let mut prev = root;
        for _ in 0..8 {
            let d = rng.range(1, 10) as u8;
            match g.choose(&[d]) {
                Ok(_) => {
                    let r = g.region();
                    assert!(prev.contains_rect(&r) && !r.is_empty(), "seed {seed}");
                    let p = g.point();
                    assert!(r.contains(p.x, p.y) && p.coordinate, "seed {seed}");
                    let area: i64 = g.cells().iter().map(|c| c.1.area()).sum();
                    assert_eq!(area, r.area(), "seed {seed}");
                    prev = r;
                }
                Err(_) => assert!(!g.can_refine(), "seed {seed}"),
            }
        }
    }
}

fn say(n: u32) -> String {
    const ONES: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 10] = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
    let mut parts = Vec::new();
    if n >= 100 {
        parts.push(format!("{} hundred", ONES[(n / 100) as usize]));
    }
    let r = n % 100;
    if r >= 20 {
        parts.push(TENS[(r / 10) as usize].to_string());
        if !r.is_multiple_of(10) {
            parts.push(ONES[(r % 10) as usize].to_string());
        }
    } else if r > 0 || n == 0 {
        parts.push(ONES[r as usize].to_string());
    }
    parts.join(" ")
}

#[test]
fn spoken_numbers_round_trip() {
    for n in 1..1000 {
        assert_eq!(parse_number(&say(n)), Some(n), "{}", say(n));
        assert_eq!(parse_number(&n.to_string()), Some(n));
        if n >= 100 && n % 100 != 0 {
            let with_and = say(n).replacen("hundred", "hundred and", 1);
            assert_eq!(parse_number(&with_and), Some(n), "{with_and}");
        }
    }
    // Every shown number heard as its -ty twin still finds its tag.
    for n in (1..1000).filter(|&n| number_ok(n) && (13..=19).contains(&(n % 100))) {
        let twin = n - n % 100 + (n % 10) * 10;
        let h = label::hear(&twin.to_string(), Scheme::Numbers).unwrap();
        assert_eq!(h.alt, Some(n.to_string()), "{twin}");
    }
}

#[test]
fn letter_sessions_hold_the_invariants() {
    for seed in 0..60 {
        let mut rng = Rng::new(4000 + seed);
        let w = random(&mut rng, 96);
        let o = Options {
            scheme: Scheme::Letters,
            ..opts()
        };
        let h = Hints::show(&w.nodes, &w.frame, Filter::all(), o, 0);
        let lens: HashSet<usize> = h.tags().iter().map(|t| t.label.len()).collect();
        assert!(lens.len() <= 1, "seed {seed}: mixed label lengths");
        for t in h.tags() {
            let spoken: Vec<&str> = t
                .label
                .chars()
                .map(|c| match c {
                    'A' => "alpha",
                    'B' => "bravo",
                    'C' => "charlie",
                    'D' => "delta",
                    'E' => "echo",
                    'F' => "foxtrot",
                    'G' => "golf",
                    'H' => "hotel",
                    'J' => "juliett",
                    'K' => "kilo",
                    'M' => "mike",
                    'N' => "november",
                    'P' => "papa",
                    'R' => "romeo",
                    'S' => "sierra",
                    'T' => "tango",
                    'U' => "uniform",
                    'V' => "victor",
                    'W' => "whiskey",
                    'X' => "xray",
                    'Y' => "yankee",
                    other => panic!("letter {other}"),
                })
                .collect();
            match h.resolve(&spoken.join(" "), h.shown_at()) {
                Resolution::Hit { key, unsure, .. } => {
                    assert_eq!(key, t.key);
                    assert!(!unsure);
                }
                other => panic!("seed {seed}: {other:?}"),
            }
        }
    }
}
