//! Fixed scenes: dense toolbars, a 500 item list, a dialog over content, tiny controls, mixed DPI,
//! filters, scrolling, expiry and stale speech.

mod common;

use std::time::Instant;

use common::{dialog_over_content, list, monitor, toolbar};
use skyclimb_hints::{Filter, Frame, HintNode, Hints, Options, Reason, Rect, Resolution, Update, role};

fn no_overlaps(h: &Hints) {
    let t = h.tags();
    for i in 0..t.len() {
        for j in i + 1..t.len() {
            assert!(
                !t[i].tag.intersects(&t[j].tag),
                "{} {} {:?} {:?}",
                t[i].label,
                t[j].label,
                t[i].tag,
                t[j].tag
            );
        }
    }
}

#[test]
fn dense_toolbar_at_100_and_150_percent() {
    for (dpi, size, spacing) in [(96, 24, 0), (96, 16, 2), (144, 36, 0), (192, 32, 0)] {
        let w = toolbar(60, size, spacing, dpi);
        let h = Hints::show(&w.nodes, &w.frame, Filter::all(), Options::default(), 0);
        assert_eq!(h.tags().len(), 60);
        // Left to right.
        let labels: Vec<u32> = h.tags().iter().map(|t| t.label.parse().unwrap()).collect();
        let lefts: Vec<i32> = h.tags().iter().map(|t| t.target.left).collect();
        assert!(lefts.windows(2).all(|p| p[0] < p[1]));
        assert_eq!(labels[..3], [1, 2, 3]);
        let crowded = h.tags().iter().filter(|t| t.crowded).count();
        assert_eq!(crowded, 0, "dpi {dpi} size {size}");
        no_overlaps(&h);
        // Tags scale with DPI.
        assert_eq!(h.tags()[0].tag.height(), (16.0 * dpi as f32 / 96.0).round() as i32);
    }
}

#[test]
fn five_hundred_list_items() {
    // All 500 rows on screen (a very tall monitor), 20 px rows at 100%.
    let w = list(500, 20, 500 * 20, 0, 96);
    let o = Options {
        max_tags: 1000,
        ..Options::default()
    };
    let t0 = Instant::now();
    let h = Hints::show(&w.nodes, &w.frame, Filter::all(), o, 0);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    // 500 rows plus a checkbox on every third.
    assert_eq!(h.tags().len(), 500 + 167);
    no_overlaps(&h);
    assert!(h.tags().iter().all(|t| !t.crowded));
    // Row by row: each row's tag comes before the next row's.
    let rows: Vec<i32> = h.tags().iter().map(|t| t.target.top).collect();
    assert!(rows.windows(2).all(|p| p[0] <= p[1]));
    // Debug builds are slow; this only guards against quadratic blowups.
    assert!(ms < 2000.0, "{ms} ms");
}

#[test]
fn scrolled_list_tags_only_what_shows_and_keeps_numbers_while_scrolling() {
    let w = list(500, 30, 600, 0, 144);
    let mut h = Hints::show(&w.nodes, &w.frame, Filter::all(), Options::default(), 0);
    let first = h.tags().len();
    assert!((20..=30).contains(&first), "{first}");
    let row5 = h.tags().iter().find(|t| t.name == "Document 005.docx").unwrap().clone();
    let old_keys: Vec<_> = h.tags().iter().map(|t| t.key.clone()).collect();
    let old_max = h.tags().iter().map(|t| t.label.parse::<u32>().unwrap()).max().unwrap();
    // Scroll by two rows: rows 0 and 1 leave, two new rows arrive.
    let w2 = list(500, 30, 600, 60, 144);
    let up = h.refresh(&w2.nodes, &w2.frame, 50);
    assert_eq!(up, Update::Changed);
    let moved = h.tags().iter().find(|t| t.name == "Document 005.docx").unwrap();
    assert_eq!(moved.label, row5.label);
    assert_eq!(moved.target.top, row5.target.top - 60);
    // The labels of rows that left are gone, never reused.
    assert!(matches!(h.resolve("1", 10_000), Resolution::Gone { .. }));
    for t in h.tags().iter().filter(|t| !old_keys.contains(&t.key)) {
        assert!(t.label.parse::<u32>().unwrap() > old_max, "{} reused", t.label);
    }
}

#[test]
fn dialog_hides_what_is_under_it() {
    let w = dialog_over_content();
    let h = Hints::show(&w.nodes, &w.frame, Filter::all(), Options::default(), 0);
    let names: Vec<&str> = h.tags().iter().map(|t| t.name.as_str()).collect();
    assert!(names.contains(&"Save") && names.contains(&"Cancel"));
    let dlg = Rect::new(300, 200, 900, 600);
    for t in h.tags() {
        if !t.name.is_empty() && t.name.starts_with("Button") {
            assert!(t.target.overlap(&dlg) < t.target.area(), "{} is under the dialog", t.name);
        }
    }
    // Tags of content controls stay off the dialog.
    for t in h.tags().iter().filter(|t| t.name.starts_with("Button")) {
        assert_eq!(t.tag.overlap(&dlg), 0, "{} tag on the dialog", t.name);
    }
}

#[test]
fn tiny_controls_still_get_reachable_tags() {
    let win = Rect::new(0, 0, 400, 300);
    let mut nodes = vec![HintNode::new(vec![1], role::WINDOW, win)];
    for row in 0..6 {
        for col in 0..10 {
            let r = Rect::from_xywh(20 + col * 18, 20 + row * 18, 8, 8);
            nodes.push(HintNode::new(vec![2, row, col], role::BUTTON, r).child_of(0));
        }
    }
    let f = Frame::new(win, vec![monitor(Rect::new(0, 0, 1920, 1080), 96)]);
    let h = Hints::show(&nodes, &f, Filter::all(), Options::default(), 0);
    assert_eq!(h.tags().len(), 60);
    let crowded = h.tags().iter().filter(|t| t.crowded).count();
    // 8 px controls 18 px apart are tighter than any tag; most still find a free spot nearby.
    assert!(crowded <= 12, "{crowded} crowded");
    for t in h.tags() {
        assert!(t.tag.gap(&t.target) <= 3 * t.tag.height() + t.tag.width());
    }
}

#[test]
fn mixed_dpi_window() {
    let win = Rect::new(2200, 100, 3000, 400);
    let nodes = vec![
        HintNode::new(vec![1], role::WINDOW, win),
        HintNode::new(vec![2], role::BUTTON, Rect::from_xywh(2250, 150, 120, 40))
            .named("Left")
            .child_of(0),
        HintNode::new(vec![3], role::BUTTON, Rect::from_xywh(2700, 150, 120, 40))
            .named("Right")
            .child_of(0),
    ];
    let f = Frame::new(
        win,
        vec![
            monitor(Rect::new(0, 0, 2560, 1440), 144),
            monitor(Rect::new(2560, 0, 4480, 1080), 96),
        ],
    );
    let h = Hints::show(&nodes, &f, Filter::all(), Options::default(), 0);
    assert_eq!(h.tags()[0].tag.height(), 24);
    assert_eq!(h.tags()[1].tag.height(), 16);
}

#[test]
fn filters_narrow_and_renumber() {
    let win = Rect::new(0, 0, 1200, 800);
    let mut nodes = vec![HintNode::new(vec![1], role::WINDOW, win)];
    nodes.push(HintNode::new(vec![2], role::TOOLBAR, Rect::new(0, 0, 1200, 40)).child_of(0));
    for i in 0..5 {
        nodes.push(HintNode::new(vec![3, i], role::BUTTON, Rect::from_xywh(10 + i * 50, 5, 40, 30)).child_of(1));
    }
    nodes.push(
        HintNode::new(vec![4], role::LINK, Rect::from_xywh(400, 5, 60, 30))
            .named("Help")
            .child_of(1),
    );
    for i in 0..5 {
        nodes.push(
            HintNode::new(vec![5, i], role::BUTTON, Rect::from_xywh(10 + i * 120, 400, 100, 30))
                .named("Body")
                .child_of(0),
        );
    }
    let f = Frame::new(win, vec![monitor(Rect::new(0, 0, 1920, 1080), 96)]);
    let mut h = Hints::show(&nodes, &f, Filter::all(), Options::default(), 0);
    assert_eq!(h.tags().len(), 11);
    let g = h.generation();
    let up = h.narrow(&nodes, &f, &Filter::parse("only the toolbar").unwrap(), 1000);
    assert_eq!(up, Update::Renumbered);
    assert_eq!(h.generation(), g + 1);
    assert_eq!(h.tags().len(), 6);
    let up = h.narrow(&nodes, &f, &Filter::parse("buttons").unwrap(), 2000);
    assert_eq!(up, Update::Renumbered);
    assert_eq!(h.tags().len(), 5);
    assert_eq!(h.tags()[0].label, "1");
    // Speech that began before the renumbered tags showed is refused.
    assert!(matches!(h.resolve("2", 1500), Resolution::Stale { .. }));
    assert!(matches!(h.resolve("2", 2200), Resolution::Hit { .. }));
    // Nothing matches: cleared.
    let up = h.narrow(&nodes, &f, &Filter::parse("check boxes").unwrap(), 3000);
    assert_eq!(up, Update::Cleared(Reason::Empty));
}

#[test]
fn expiry_rules() {
    let w = toolbar(5, 24, 4, 96);
    let mut h = Hints::show(&w.nodes, &w.frame, Filter::all(), Options::default(), 0);
    assert_eq!(h.tick(60_000), Update::Same);
    h.touch(100_000);
    assert_eq!(h.tick(200_000), Update::Same);
    assert_eq!(h.tick(220_000), Update::Cleared(Reason::Idle));
    assert_eq!(h.resolve("1", 230_000), Resolution::NotShowing);

    let mut h = Hints::show(&w.nodes, &w.frame, Filter::all(), Options::default(), 0);
    assert!(matches!(h.resolve("3", 500), Resolution::Hit { .. }));
    assert_eq!(h.acted(600), Update::Cleared(Reason::Acted));

    let mut h = Hints::show(&w.nodes, &w.frame, Filter::all(), Options::default(), 0);
    assert_eq!(h.window_changed(), Update::Cleared(Reason::WindowChanged));
    let mut h = Hints::show(&w.nodes, &w.frame, Filter::all(), Options::default(), 0);
    assert_eq!(h.hide(), Update::Cleared(Reason::Hidden));
    assert_eq!(h.hide(), Update::Same);
}

#[test]
fn heard_thirty_means_thirteen() {
    let w = toolbar(40, 24, 4, 96);
    let h = Hints::show(&w.nodes, &w.frame, Filter::all(), Options::default(), 0);
    assert!(h.tag("30").is_none());
    match h.resolve("thirty", 1000) {
        Resolution::Hit { label, corrected_from, .. } => {
            assert_eq!(label, "13");
            assert_eq!(corrected_from.as_deref(), Some("30"));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(h.resolve("save", 1000), Resolution::NotALabel));
    assert!(matches!(h.resolve("99", 1000), Resolution::NoSuch { .. }));
}

#[test]
fn a_big_change_renumbers() {
    let w = toolbar(10, 24, 4, 96);
    let mut h = Hints::show(&w.nodes, &w.frame, Filter::all(), Options::default(), 0);
    let g = h.generation();
    // A different toolbar: every key new.
    let mut other = toolbar(10, 24, 4, 96);
    for (i, n) in other.nodes.iter_mut().enumerate() {
        n.key.0 = vec![7, i as i32];
    }
    assert_eq!(h.refresh(&other.nodes, &other.frame, 10), Update::Renumbered);
    assert_eq!(h.generation(), g + 1);
    // Unchanged: nothing to do.
    assert_eq!(h.refresh(&other.nodes, &other.frame, 20), Update::Same);
}
