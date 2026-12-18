//! Offscreen pictures of the reply card (an answer beside the thing it is about, a caption above the
//! bar, a question, a failure, a status line, long text, screen edges) in the dark and light app theme at
//! 100 and 150 %. Nothing is shown on screen. The pictures go to `SKYCLIMB_SHOTS_DIR` when it is set,
//! else to the temp folder.

use std::path::PathBuf;

use crate::preview::Board;
use crate::sys::MonitorInfo;
use crate::{Color, Rect, ReplyKind, Shape, TargetState};

fn dir() -> PathBuf {
    std::env::var_os("SKYCLIMB_SHOTS_DIR").map_or_else(|| std::env::temp_dir().join("skyclimb-reply"), PathBuf::from)
}

/// A made-up app window with a toolbar of buttons; returns the Export button and the window.
pub(crate) struct Fake {
    pub(crate) export: Rect,
    pub(crate) save: Rect,
    pub(crate) print: Rect,
    pub(crate) corner: Rect,
    pub(crate) bar: Rect,
}

pub(crate) fn screen(b: &mut Board, s: f64, light: bool, w: i32, h: i32) -> Fake {
    let px = |v: f64| (v * s).round() as i32;
    let (win, chrome, ink, btn) = if light {
        (0xFFFFFF, 0xF3F3F3, 0x1B1B1F, 0xE6E6EA)
    } else {
        (0x202124, 0x2B2C30, 0xE8E8EA, 0x3A3B40)
    };
    b.fill(Rect::from_xywh(px(24.0), px(24.0), w - px(48.0), h - px(120.0)), win, 8.0);
    b.fill(Rect::from_xywh(px(24.0), px(24.0), w - px(48.0), px(40.0)), chrome, 0.0);
    b.paint_text("Quarterly report.docx", px(40.0), px(36.0), 13.0 * s as f32, ink, true);
    let mut x = px(40.0);
    let mut rects = Vec::new();
    for name in ["Save", "Export", "Print", "Share"] {
        let r = Rect::from_xywh(x, px(76.0), px(84.0), px(30.0));
        b.fill(r, btn, 5.0 * s as f32);
        b.paint_text(name, r.left + px(14.0), r.top + px(7.0), 13.0 * s as f32, ink, false);
        rects.push(r);
        x += px(94.0);
    }
    for i in 0..8 {
        let y = px(130.0 + 26.0 * i as f64);
        b.fill(Rect::from_xywh(px(48.0), y, px(520.0 - 40.0 * (i % 3) as f64), px(10.0)), btn, 4.0);
    }
    // A control in the window's top right corner, at the screen edge.
    let corner = Rect::from_xywh(w - px(24.0) - px(40.0), px(28.0), px(32.0), px(30.0));
    b.fill(corner, btn, 5.0 * s as f32);
    // The pill bar at the bottom centre, in the app theme.
    let bar = Rect::from_xywh(w / 2 - px(170.0), h - px(64.0), px(340.0), px(44.0));
    let (surface, line) = if light { (0xFBFBFC, 0xD9D9DE) } else { (0x1C1C1F, 0x3A3A41) };
    b.fill(
        Rect::from_xywh(bar.left - 1, bar.top - 1, bar.width() + 2, bar.height() + 2),
        line,
        22.0 * s as f32 + 1.0,
    );
    b.fill(bar, surface, 22.0 * s as f32);
    b.fill(
        Rect::from_xywh(bar.left + px(16.0), bar.top + px(16.0), px(12.0), px(12.0)),
        0xF2594B,
        6.0 * s as f32,
    );
    b.paint_text(
        "Listening",
        bar.left + px(38.0),
        bar.top + px(13.0),
        14.0 * s as f32,
        if light { 0x1B1B1F } else { 0xEDEDEF },
        false,
    );
    Fake {
        export: rects[1],
        save: rects[0],
        print: rects[2],
        corner,
        bar,
    }
}

const ANSWER: &str = "Export saves a PDF copy of this report.";
const LONG: &str = "Export writes a PDF of the open report to the folder you used last time. If you want it \
                    somewhere else, pick the folder in the dialog that opens, then press Save. Large reports \
                    with pictures can take a few seconds; the bar at the bottom of the dialog fills while it \
                    works and the dialog closes by itself when the file is written.";

#[test]
fn reply_cards_render() {
    let out = dir();
    std::fs::create_dir_all(&out).expect("shots folder");
    let accent = crate::OverlayOptions::default().accent;
    for light in [false, true] {
        let theme = if light { "light" } else { "dark" };
        for (pct, dpi) in [(100, 96u32), (150, 144)] {
            let s = dpi as f64 / 96.0;
            let px = |v: f64| (v * s).round() as i32;
            let (w, h) = (px(900.0), px(560.0));
            let full = Rect::from_xywh(0, 0, w, h);
            let mons = [MonitorInfo {
                rect: full,
                work: full,
                dpi,
                primary: true,
            }];
            let bg = if light { 0xC9D3DE } else { 0x1E2833 };
            let tok = crate::tokens::Tokens::standard(accent).with_light(light);
            let new = || {
                let mut b = Board::new(full, bg, accent);
                b.set_tokens(tok);
                b
            };
            let reply = |text: &str, kind: ReplyKind, about: Option<Rect>, near: Option<Rect>| Shape::Reply {
                text: text.into(),
                kind,
                about,
                near,
                at: (w / 2, h / 2),
                avoid: vec![],
            };
            let ring = |r: Rect, n: Option<u32>| Shape::Target {
                rect: r,
                state: TargetState::Active,
                n,
            };
            let mut shots: Vec<(&str, Vec<Shape>)> = Vec::new();
            let mut b0 = new();
            let f = screen(&mut b0, s, light, w, h);
            shots.push((
                "answer-beside",
                vec![ring(f.export, None), reply(ANSWER, ReplyKind::Answer, Some(f.export), Some(f.bar))],
            ));
            shots.push((
                "answer-long",
                vec![ring(f.export, None), reply(LONG, ReplyKind::Answer, Some(f.export), Some(f.bar))],
            ));
            shots.push(("caption", vec![reply(ANSWER, ReplyKind::Answer, None, Some(f.bar))]));
            shots.push(("caption-long", vec![reply(LONG, ReplyKind::Answer, None, Some(f.bar))]));
            shots.push((
                "question",
                vec![reply("Which folder should the PDF go to?", ReplyKind::Question, None, Some(f.bar))],
            ));
            shots.push((
                "failed",
                vec![
                    Shape::Target {
                        rect: f.print,
                        state: TargetState::Wrong,
                        n: None,
                    },
                    reply(
                        "No printer is set up, so Print is greyed out.",
                        ReplyKind::Failed,
                        Some(f.print),
                        Some(f.bar),
                    ),
                ],
            ));
            shots.push((
                "status",
                vec![reply("Opening Export\u{2026}", ReplyKind::Status, None, Some(f.bar))],
            ));
            shots.push((
                "edge-corner",
                vec![
                    ring(f.corner, None),
                    reply("Close the report here.", ReplyKind::Answer, Some(f.corner), Some(f.bar)),
                ],
            ));
            shots.push((
                "steps",
                vec![
                    ring(f.save, Some(1)),
                    Shape::Reply {
                        text: "Save first".into(),
                        kind: ReplyKind::Answer,
                        about: Some(f.save),
                        near: Some(f.bar),
                        at: (w / 2, h / 2),
                        avoid: vec![f.export],
                    },
                    Shape::Target {
                        rect: f.export,
                        state: TargetState::Next,
                        n: Some(2),
                    },
                    Shape::Arrow {
                        from: (f.save.right + px(40.0), f.save.bottom + px(46.0)),
                        // Aimed at the corner where the "2" sits: it ends at an edge instead.
                        to: crate::arrow_end_clear_of_badge(
                            (f.save.right + px(40.0), f.save.bottom + px(46.0)),
                            (f.export.left + px(4.0), f.export.top - px(4.0)),
                            f.export,
                            s as f32,
                        ),
                    },
                ],
            ));
            for (name, shapes) in shots {
                let mut b = new();
                screen(&mut b, s, light, w, h);
                for sh in &shapes {
                    let windows = b.annotate(sh, Color::Accent, &mons, 1e4);
                    assert!(!windows.is_empty(), "{name} {theme} {pct}%: nothing drawn");
                }
                b.save_png(&out.join(format!("{name}-{theme}-{pct}.png"))).expect("save");
            }
        }
    }
}
