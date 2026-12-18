//! Offscreen pictures of the close buttons: idle, pointer near (mid fade and shown), hover, pressed,
//! a reply card, a group of numbered steps, "Clear all", and a mark at the screen's corner, in the
//! dark and light app theme at 100 and 150 %. Nothing is shown on screen. The pictures go to
//! `SKYCLIMB_SHOTS_DIR` when it is set, else to the temp folder; every name starts with `close-`.

use std::path::PathBuf;

use crate::dismiss::{self, ChipSkin, Face, Group, Member};
use crate::draw::IRect;
use crate::preview::Board;
use crate::reply_shots::screen;
use crate::sys::MonitorInfo;
use crate::{Anchor, Color, HighlightStyle, Rect, ReplyKind, Shape, Side, TargetState};

fn dir() -> PathBuf {
    std::env::var_os("SKYCLIMB_SHOTS_DIR").map_or_else(|| std::env::temp_dir().join("skyclimb-close"), PathBuf::from)
}

/// How a group's button is drawn in a picture.
#[derive(Clone, Copy)]
enum Look {
    Hidden,
    Fading,
    Shown,
    Hover,
    Pressed,
}

impl Look {
    fn alpha_face(self) -> (f32, Face) {
        match self {
            Look::Hidden => (0.0, Face::default()),
            Look::Fading => (0.5, Face::default()),
            Look::Shown => (1.0, Face::default()),
            Look::Hover => (
                1.0,
                Face {
                    hover: true,
                    pressed: false,
                },
            ),
            Look::Pressed => (
                1.0,
                Face {
                    hover: true,
                    pressed: true,
                },
            ),
        }
    }
}

/// Draw the groups (each a list of shapes) and their buttons as the overlay would.
fn paint(
    b: &mut Board,
    mons: &[MonitorInfo],
    groups: &[(Vec<Shape>, Look)],
    bar: Option<Rect>,
    clear: Option<Look>,
    skin: &ChipSkin,
) -> Vec<IRect> {
    let mut gs: Vec<Group> = Vec::new();
    for (shapes, _) in groups {
        let mut members: Vec<Member> = Vec::new();
        for sh in shapes {
            let (_, sc) = b.annotate_scene(sh, Color::Accent, mons, 1e4);
            members.push(dismiss::member(sh, &sc.ops, &sc.facts));
        }
        let refs: Vec<&Member> = members.iter().collect();
        gs.push(Group::of(&refs).expect("drawn"));
    }
    let bar_i = bar.map(|r| IRect::new(r.left, r.top, r.right, r.bottom));
    let grefs: Vec<&Group> = gs.iter().collect();
    let placed = dismiss::place_all(&grefs, bar_i, mons);
    let mut hits = Vec::new();
    for ((hit, s), (_, look)) in placed.iter().zip(groups) {
        let (alpha, face) = look.alpha_face();
        if alpha > 0.0 {
            b.paint_ops(&dismiss::chip_ops(hit, *s, skin, face), alpha);
        }
        // Every button keeps clear of every target and label.
        for g in &gs {
            for k in g.keep() {
                let c = ((hit.l + hit.r) as f32 * 0.5, (hit.t + hit.b) as f32 * 0.5);
                let dx = (k.l as f32 - c.0).max(0.0).max(c.0 - k.r as f32);
                let dy = (k.t as f32 - c.1).max(0.0).max(c.1 - k.b as f32);
                assert!((dx * dx + dy * dy).sqrt() >= dismiss::chip_r(*s), "button {hit:?} covers {k:?}");
            }
        }
        hits.push(*hit);
    }
    if let Some(look) = clear {
        let mut keep = dismiss::keep_all(&grefs, bar_i);
        keep.extend(grefs.iter().filter_map(|g| g.card));
        keep.extend(placed.iter().map(|(h, s)| dismiss::disc_box(h, *s)));
        let a = grefs[0].anchor();
        let at = ((a.l + a.r) as f32 * 0.5, (a.t + a.b) as f32 * 0.5);
        let s = mons[0].dpi as f32 / 96.0;
        let (label, w) = dismiss::clear_label(b.text_source(), s).expect("text");
        let (pill, s) = dismiss::place_clear_all(w, bar_i, at, mons, &keep);
        for k in &keep {
            assert!(pill.intersect(k).is_empty(), "clear all {pill:?} covers {k:?}");
        }
        let (alpha, face) = look.alpha_face();
        let win = dismiss::clear_window(&pill, s);
        b.paint_ops(&dismiss::clear_all_ops(&win, s, skin, face, label), alpha);
        hits.push(pill);
    }
    hits
}

#[test]
fn close_buttons_render() {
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
            let skin = ChipSkin::of(&tok);
            let new = || {
                let mut b = Board::new(full, bg, accent);
                b.set_tokens(tok);
                b
            };
            let mut probe = new();
            let f = screen(&mut probe, s, light, w, h);
            let mark = || {
                vec![
                    Shape::Highlight {
                        rect: f.export,
                        style: HighlightStyle::Outline,
                        fill: false,
                    },
                    Shape::Label {
                        text: "Saves a PDF".into(),
                        anchor: Anchor::Rect(f.export),
                        placement: Side::Auto,
                    },
                ]
            };
            let reply = |text: &str, about: Option<Rect>| Shape::Reply {
                text: text.into(),
                kind: ReplyKind::Answer,
                about,
                near: Some(f.bar),
                at: (w / 2, h / 2),
                avoid: vec![],
            };
            let steps = || {
                let from = (f.save.right + px(40.0), f.save.bottom + px(46.0));
                vec![
                    Shape::Target {
                        rect: f.save,
                        state: TargetState::Active,
                        n: Some(1),
                    },
                    Shape::Target {
                        rect: f.print,
                        state: TargetState::Next,
                        n: Some(2),
                    },
                    Shape::Arrow {
                        from,
                        to: crate::arrow_end_clear_of_badge(from, (f.print.left + px(4.0), f.print.top - px(4.0)), f.print, s as f32),
                    },
                ]
            };
            let corner = || {
                vec![
                    Shape::Circle {
                        rect: f.corner,
                        enclose: true,
                    },
                    Shape::Label {
                        text: "Close the report".into(),
                        anchor: Anchor::Rect(f.corner),
                        placement: Side::Auto,
                    },
                ]
            };
            type Shot = (&'static str, Vec<(Vec<Shape>, Look)>, Option<Look>);
            let shots: Vec<Shot> = vec![
                ("idle", vec![(mark(), Look::Hidden)], None),
                ("near-fading", vec![(mark(), Look::Fading)], None),
                ("near", vec![(mark(), Look::Shown)], None),
                ("hover", vec![(mark(), Look::Hover)], None),
                ("pressed", vec![(mark(), Look::Pressed)], None),
                (
                    "reply",
                    vec![(
                        vec![
                            Shape::Target {
                                rect: f.export,
                                state: TargetState::Active,
                                n: None,
                            },
                            reply("Export saves a PDF copy of this report.", Some(f.export)),
                        ],
                        Look::Shown,
                    )],
                    None,
                ),
                ("reply-caption", vec![(vec![reply("Saved to Documents.", None)], Look::Hover)], None),
                ("steps", vec![(steps(), Look::Shown)], None),
                (
                    "clear-all",
                    vec![
                        (steps(), Look::Shown),
                        (corner(), Look::Hidden),
                        (vec![reply("Two steps: save, then print.", None)], Look::Shown),
                    ],
                    Some(Look::Shown),
                ),
                (
                    "clear-all-hover",
                    vec![(steps(), Look::Hidden), (corner(), Look::Hidden)],
                    Some(Look::Hover),
                ),
                ("edge", vec![(corner(), Look::Shown)], None),
            ];
            for (name, groups, clear) in shots {
                let mut b = new();
                screen(&mut b, s, light, w, h);
                let hits = paint(&mut b, &mons, &groups, Some(f.bar), clear, &skin);
                for hit in &hits {
                    assert!(hit.l >= 0 && hit.t >= 0 && hit.r <= w && hit.b <= h, "{name}: {hit:?} off screen");
                    assert!(hit.h() as f64 >= 24.0 * s, "{name}: {hit:?} too small to hit");
                }
                b.save_png(&out.join(format!("close-{name}-{theme}-{pct}.png"))).expect("save");
            }
        }
    }
}
