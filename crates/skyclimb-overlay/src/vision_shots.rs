//! Offscreen pictures of the shapes `draw` puts on a snapshot picture (circle, ellipse, box, arrow,
//! underline, highlight, label, numbered marker), each over a made-up screen at 100, 125 and 150 %.
//! Nothing is shown on screen. The pictures go to `SKYCLIMB_SHOTS_DIR` when it is set (look at them),
//! else to the temp folder.

use std::path::PathBuf;

use crate::preview::Board;
use crate::sys::MonitorInfo;
use crate::{Color, Corner, HighlightStyle, Rect, Shape, Side};

/// The made-up screen: a window with a toolbar, a canvas with a red disc on it and a line of text.
struct Fake {
    disc: Rect,
    word: Rect,
}

fn screen(b: &mut Board, s: f64) -> Fake {
    let px = |v: f64| (v * s).round() as i32;
    b.fill(Rect::from_xywh(px(20.0), px(20.0), px(600.0), px(340.0)), 0xF3F3F3, 6.0);
    b.fill(Rect::from_xywh(px(20.0), px(20.0), px(600.0), px(34.0)), 0xFFFFFF, 0.0);
    b.paint_text("Sketch", px(32.0), px(28.0), 13.0 * s as f32, 0x26272B, true);
    b.fill(Rect::from_xywh(px(40.0), px(70.0), px(360.0), px(270.0)), 0xFFFFFF, 2.0);
    let disc = Rect::from_xywh(px(170.0), px(150.0), px(70.0), px(70.0));
    b.fill(disc, 0xD02828, 35.0 * s as f32);
    let w = b.paint_text("Quarterly totals", px(420.0), px(90.0), 13.0 * s as f32, 0x26272B, false);
    Fake {
        disc,
        word: Rect::from_xywh(px(420.0), px(90.0), w, px(17.0)),
    }
}

fn dir() -> PathBuf {
    std::env::var_os("SKYCLIMB_SHOTS_DIR").map_or_else(|| std::env::temp_dir().join("skyclimb-vision"), PathBuf::from)
}

/// How many pixels differ from `before` inside `r` and outside it (by more than a little).
fn changed(before: &[u8], after: &[u8], w: usize, r: Rect) -> (usize, usize) {
    let (mut inside, mut outside) = (0, 0);
    for (i, (a, b)) in before.chunks(3).zip(after.chunks(3)).enumerate() {
        let d = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u32).sum::<u32>();
        if d < 24 {
            continue;
        }
        let (x, y) = ((i % w) as i32, (i / w) as i32);
        if x >= r.left && x < r.right && y >= r.top && y < r.bottom {
            inside += 1;
        } else {
            outside += 1;
        }
    }
    (inside, outside)
}

#[test]
fn every_picture_shape_renders() {
    let out = dir();
    std::fs::create_dir_all(&out).expect("shots folder");
    let accent = crate::OverlayOptions::default().accent;
    for (pct, dpi) in [(100, 96), (125, 120), (150, 144)] {
        let s = dpi as f64 / 96.0;
        let px = |v: f64| (v * s).round() as i32;
        let full = Rect::from_xywh(0, 0, px(640.0), px(380.0));
        let mons = [MonitorInfo {
            rect: full,
            work: full,
            dpi,
            primary: true,
        }];
        let mut base = Board::new(full, 0x8FA3B8, accent);
        let f = screen(&mut base, s);
        let blank = base.bytes();
        let d = f.disc;
        let (cx, cy) = d.center();
        let shapes: Vec<(&str, Shape, Color, Rect)> = vec![
            (
                "circle",
                Shape::Circle { rect: d, enclose: true },
                Color::Accent,
                Rect::from_xywh(d.left - px(60.0), d.top - px(60.0), d.width() + px(120.0), d.height() + px(120.0)),
            ),
            (
                "ellipse",
                Shape::Circle {
                    rect: Rect::from_xywh(d.left - px(30.0), d.top - px(10.0), d.width() + px(60.0), d.height() + px(20.0)),
                    enclose: false,
                },
                Color::Accent,
                Rect::from_xywh(d.left - px(36.0), d.top - px(16.0), d.width() + px(72.0), d.height() + px(32.0)),
            ),
            (
                "box",
                Shape::Highlight {
                    rect: d,
                    style: HighlightStyle::Outline,
                    fill: false,
                },
                Color::Success,
                Rect::from_xywh(d.left - px(10.0), d.top - px(10.0), d.width() + px(20.0), d.height() + px(20.0)),
            ),
            (
                "arrow",
                Shape::Arrow {
                    from: (cx + px(160.0), cy + px(90.0)),
                    to: (d.right + px(4.0), d.bottom + px(4.0)),
                },
                Color::Accent,
                Rect::from_xywh(d.right - px(30.0), d.bottom - px(30.0), px(240.0), px(160.0)),
            ),
            (
                "underline",
                Shape::Line {
                    from: (f.word.left, f.word.bottom + px(2.0)),
                    to: (f.word.right, f.word.bottom + px(2.0)),
                },
                Color::Warning,
                Rect::from_xywh(f.word.left - px(8.0), f.word.bottom - px(6.0), f.word.width() + px(16.0), px(16.0)),
            ),
            (
                "highlight",
                Shape::Highlight {
                    rect: f.word,
                    style: HighlightStyle::Outline,
                    fill: true,
                },
                Color::Warning,
                Rect::from_xywh(
                    f.word.left - px(10.0),
                    f.word.top - px(10.0),
                    f.word.width() + px(20.0),
                    f.word.height() + px(20.0),
                ),
            ),
            (
                "label",
                Shape::Label {
                    text: "This red dot".into(),
                    anchor: crate::Anchor::Rect(d),
                    placement: Side::Auto,
                },
                Color::Accent,
                full,
            ),
            (
                "marker",
                Shape::Badge {
                    n: 2,
                    rect: Rect::from_xywh(cx, cy, 0, 0),
                    corner: Corner::Center,
                },
                Color::Accent,
                Rect::from_xywh(cx - px(20.0), cy - px(16.0), px(40.0), px(32.0)),
            ),
        ];
        let mut all = Board::new(full, 0x8FA3B8, accent);
        screen(&mut all, s);
        for (name, shape, color, area) in &shapes {
            let mut b = Board::new(full, 0x8FA3B8, accent);
            screen(&mut b, s);
            // Long after it was created: drawn on and faded in.
            b.annotate(shape, *color, &mons, 1e4);
            let (inside, outside) = changed(&blank, &b.bytes(), b.width(), *area);
            assert!(inside > 40, "{name} at {pct}%: only {inside} pixels drawn where it belongs");
            if *name != "label" {
                assert!(
                    outside < inside / 4 + 40,
                    "{name} at {pct}%: {outside} pixels drawn outside {area:?}"
                );
            }
            b.save_png(&out.join(format!("{name}-{pct}.png"))).expect("save");
            all.annotate(shape, *color, &mons, 1e4);
        }
        all.save_png(&out.join(format!("all-{pct}.png"))).expect("save");
    }
}
