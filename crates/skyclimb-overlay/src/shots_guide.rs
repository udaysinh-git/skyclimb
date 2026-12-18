//! Headless pictures of the guide marks (target rings by state, callouts, the step list, wedges, the
//! explain connectors and a demonstration) on a made-up window, in four looks: light, dark, high
//! contrast and reduced motion. Nothing is shown on screen.

use std::path::Path;

use skyclimb_overlay::preview::Board;
use skyclimb_overlay::tokens::{self, Tokens};
use skyclimb_overlay::{Color, Rect, Shape, Side, TargetState, diag};

/// A made-up window with a menu bar, a list, a side panel and a dialog-like button row.
struct Ui {
    win: Rect,
    file: Rect,
    edit: Rect,
    view: Rect,
    rows: Vec<Rect>,
    list: Rect,
    apply: Rect,
    enable: Rect,
    save: Rect,
    format: Rect,
}

struct Theme {
    desk: u32,
    bg: u32,
    bar: u32,
    ctl: u32,
    ink: u32,
    line: u32,
}

const LIGHT: Theme = Theme {
    desk: 0x8FA3B8,
    bg: 0xF3F3F3,
    bar: 0xFFFFFF,
    ctl: 0xE3E4E8,
    ink: 0x26272B,
    line: 0xE0E1E4,
};
const DARK: Theme = Theme {
    desk: 0x253041,
    bg: 0x1F2023,
    bar: 0x2A2B2F,
    ctl: 0x3A3B40,
    ink: 0xD8D9DC,
    line: 0x34353A,
};
const HC: Theme = Theme {
    desk: 0x000000,
    bg: 0x000000,
    bar: 0x000000,
    ctl: 0x000000,
    ink: 0xFFFFFF,
    line: 0xFFFFFF,
};

fn ui(b: &mut Board, win: Rect, s: f64, th: &Theme) -> Ui {
    let px = |v: f64| (v * s).round() as i32;
    let f = s as f32;
    b.fill(win, th.bg, 6.0 * f);
    b.fill(Rect::from_xywh(win.left, win.top, win.width(), px(32.0)), th.bar, 0.0);
    let mut x = win.left + px(8.0);
    let mut menus = Vec::new();
    for name in ["File", "Edit", "View"] {
        let r = Rect::from_xywh(x, win.top + px(4.0), px(16.0 + 7.0 * name.len() as f64), px(24.0));
        b.caption(name, r.left + px(8.0), r.top + px(4.0), 13.0 * f, th.ink);
        menus.push(r);
        x = r.right + px(2.0);
    }
    let list = Rect::from_xywh(win.left + px(16.0), win.top + px(48.0), px(300.0), px(250.0));
    b.fill(list, th.bar, 3.0 * f);
    let mut rows = Vec::new();
    for i in 0..8 {
        let r = Rect::from_xywh(list.left + px(4.0), list.top + px(4.0 + 30.0 * i as f64), px(292.0), px(28.0));
        b.fill(Rect::from_xywh(r.left, r.bottom, r.width(), px(1.0).max(1)), th.line, 0.0);
        b.caption(&format!("Item {:02}", i + 1), r.left + px(8.0), r.top + px(6.0), 13.0 * f, th.ink);
        rows.push(r);
    }
    let side = Rect::from_xywh(win.left + px(332.0), win.top + px(48.0), px(200.0), px(250.0));
    b.fill(side, th.bar, 3.0 * f);
    b.caption("Notes", side.left + px(10.0), side.top + px(8.0), 13.0 * f, th.ink);
    let enable = Rect::from_xywh(win.left + px(16.0), win.top + px(316.0), px(130.0), px(24.0));
    b.fill(
        Rect::from_xywh(enable.left, enable.top + px(4.0), px(16.0), px(16.0)),
        th.ctl,
        2.0 * f,
    );
    b.caption("Enable apply", enable.left + px(24.0), enable.top + px(4.0), 13.0 * f, th.ink);
    let apply = Rect::from_xywh(win.left + px(160.0), win.top + px(314.0), px(90.0), px(28.0));
    b.fill(apply, th.ctl, 4.0 * f);
    b.caption(
        "Apply",
        apply.left + px(26.0),
        apply.top + px(6.0),
        13.0 * f,
        if th.bg == 0 { th.ink } else { 0x9A9CA2 },
    );
    let format = Rect::from_xywh(win.left + px(280.0), win.top + px(314.0), px(140.0), px(28.0));
    b.fill(format, th.bar, 3.0 * f);
    b.caption("Format: PNG", format.left + px(8.0), format.top + px(6.0), 13.0 * f, th.ink);
    let save = Rect::from_xywh(win.left + px(436.0), win.top + px(314.0), px(90.0), px(28.0));
    b.fill(save, 0x2563EB, 4.0 * f);
    b.caption("Save", save.left + px(30.0), save.top + px(6.0), 13.0 * f, 0xFFFFFF);
    Ui {
        win,
        file: menus[0],
        edit: menus[1],
        view: menus[2],
        rows,
        list,
        apply,
        enable,
        save,
        format,
    }
}

fn target(b: &mut Board, mons: &[diag::MonitorInfo], rect: Rect, state: TargetState, n: Option<u32>, t: f64) {
    let color = if state == TargetState::Disabled {
        Color::Neutral
    } else {
        Color::Accent
    };
    b.annotate(&Shape::Target { rect, state, n }, color, mons, t);
}

fn callout(b: &mut Board, mons: &[diag::MonitorInfo], rect: Rect, text: &str, tag: Option<&str>, avoid: Vec<Rect>) {
    b.annotate(
        &Shape::Callout {
            text: text.into(),
            rect,
            avoid,
            tag: tag.map(Into::into),
        },
        Color::Accent,
        mons,
        1e4,
    );
}

fn steps(b: &mut Board, mons: &[diag::MonitorInfo], u: &Ui, items: &[(&str, TargetState)], avoid: Vec<Rect>) {
    b.annotate(
        &Shape::StepList {
            items: items.iter().map(|(t, s)| (t.to_string(), *s)).collect(),
            near: u.win,
            avoid,
        },
        Color::Accent,
        mons,
        1e4,
    );
}

type Draw<'a> = Box<dyn Fn(&mut Board, &Ui, &[diag::MonitorInfo], f64, bool) + 'a>;

pub fn run(dir: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let accent = skyclimb_overlay::OverlayOptions::default().accent;
    let dpi = 144;
    let s = dpi as f64 / 96.0;
    let px = |v: f64| (v * s).round() as i32;
    let full = Rect::from_xywh(0, 0, px(860.0), px(400.0));
    let win = Rect::from_xywh(px(16.0), px(20.0), px(548.0), px(360.0));
    let mons = [diag::MonitorInfo {
        rect: full,
        work: full,
        dpi,
        primary: true,
    }];
    // A moment inside the first pulse, for the looks that animate.
    let pulse_t = tokens::RING_IN_MS + 180.0;
    let scenes: Vec<(&str, Draw)> = vec![
        (
            "preview",
            Box::new(|b, u, m, _, _| {
                target(b, m, u.file, TargetState::Planned, Some(1), 1e4);
                target(b, m, u.format, TargetState::Planned, Some(3), 1e4);
                target(b, m, u.save, TargetState::Planned, Some(4), 1e4);
                callout(
                    b,
                    m,
                    u.file,
                    "Export\u{2026} appears after step 1",
                    Some("Step 2"),
                    vec![u.format, u.save],
                );
                steps(
                    b,
                    m,
                    u,
                    &[
                        ("Open File", TargetState::Next),
                        ("Choose Export\u{2026}", TargetState::Next),
                        ("Pick PDF", TargetState::Next),
                        ("Click Save", TargetState::Next),
                    ],
                    vec![u.file, u.format, u.save],
                );
            }),
        ),
        (
            "active",
            Box::new(|b, u, m, t, _| {
                target(b, m, u.format, TargetState::Active, None, t);
                target(b, m, u.save, TargetState::Next, None, 1e4);
                callout(b, m, u.format, "Choose PDF in the Format list", Some("Step 3 of 4"), vec![u.save]);
                steps(
                    b,
                    m,
                    u,
                    &[
                        ("Open File", TargetState::Done),
                        ("Choose Export\u{2026}", TargetState::Done),
                        ("Pick PDF", TargetState::Active),
                        ("Click Save", TargetState::Next),
                    ],
                    vec![u.format, u.save],
                );
                let c = u.format.center();
                b.pointer(c.0 + px(30.0), u.format.bottom + px(10.0), None, s as f32);
            }),
        ),
        (
            "done-wrong",
            Box::new(|b, u, m, _, _| {
                target(b, m, u.file, TargetState::Done, None, 1e4);
                target(b, m, u.view, TargetState::Wrong, None, 1e4);
                callout(b, m, u.view, "That opened View. Press Esc to go back.", None, vec![u.file]);
            }),
        ),
        (
            "disabled-ambiguous",
            Box::new(|b, u, m, _, _| {
                target(b, m, u.apply, TargetState::Disabled, None, 1e4);
                callout(
                    b,
                    m,
                    u.apply,
                    "Apply is off until Enable apply is ticked",
                    None,
                    vec![u.enable, u.save, u.format],
                );
                target(b, m, u.rows[1], TargetState::Candidate, None, 1e4);
                target(b, m, u.rows[4], TargetState::Candidate, None, 1e4);
                callout(b, m, u.rows[1], "Two items match. Which one?", None, vec![u.rows[4]]);
            }),
        ),
        (
            "offscreen",
            Box::new(|b, u, m, _, _| {
                let l = u.list;
                let tip = ((l.left + l.right) / 2, l.bottom - px(4.0));
                b.annotate(
                    &Shape::Wedge {
                        x: tip.0,
                        y: tip.1,
                        dir: Side::Bottom,
                    },
                    Color::Accent,
                    m,
                    1e4,
                );
                callout(
                    b,
                    m,
                    Rect::from_xywh(tip.0 - px(10.0), tip.1 - px(18.0), px(20.0), px(18.0)),
                    "Item 28 is further down. Scroll the list.",
                    None,
                    vec![],
                );
            }),
        ),
        (
            "explain",
            Box::new(|b, u, m, t, _| {
                target(b, m, u.save, TargetState::Active, None, t);
                for (to, tag) in [(u.format, "picks the file type"), (u.enable, "turns Apply on")] {
                    b.annotate(
                        &Shape::Connector {
                            from: u.save,
                            to,
                            tag: tag.into(),
                        },
                        Color::Accent,
                        m,
                        1e4,
                    );
                }
                callout(b, m, u.save, "Writes the export to disk", Some("Save"), vec![u.format, u.enable]);
            }),
        ),
        (
            "numbered",
            Box::new(|b, u, m, _, _| {
                target(b, m, u.file, TargetState::Planned, Some(1), 1e4);
                b.annotate(
                    &Shape::Target {
                        rect: u.list,
                        state: TargetState::Planned,
                        n: Some(2),
                    },
                    Color::Neutral,
                    m,
                    1e4,
                );
                b.annotate(
                    &Shape::Target {
                        rect: u.save,
                        state: TargetState::Planned,
                        n: Some(3),
                    },
                    Color::Neutral,
                    m,
                    1e4,
                );
            }),
        ),
        (
            "demo",
            Box::new(|b, u, m, _, _| {
                let from = u.rows[2].center();
                let to = (u.win.left + px(430.0), u.win.top + px(170.0));
                b.annotate(&Shape::Trail { from, to }, Color::Accent, m, 1e4);
                b.pointer(to.0, to.1, None, s as f32);
                b.annotate(
                    &Shape::Keys {
                        keys: vec!["Ctrl".into(), "S".into()],
                        x: to.0 + px(18.0),
                        y: to.1 + px(22.0),
                    },
                    Color::Accent,
                    m,
                    1e4,
                );
            }),
        ),
        (
            "dim",
            Box::new(|b, u, m, t, hc| {
                if !hc {
                    b.annotate(
                        &Shape::Scrim {
                            area: u.win,
                            holes: vec![u.save],
                        },
                        Color::Accent,
                        m,
                        1e4,
                    );
                }
                target(b, m, u.save, TargetState::Active, None, t);
                callout(b, m, u.save, "Click Save", Some("Step 4 of 4"), vec![]);
                let _ = u.edit;
            }),
        ),
    ];
    let looks: [(&str, &Theme, Tokens); 4] = [
        ("light", &LIGHT, Tokens::standard(accent)),
        ("dark", &DARK, Tokens::standard(accent)),
        (
            "hc",
            &HC,
            Tokens::standard(accent).high_contrast(0x1AEBFF, 0x000000, 0x000000, 0xFFFFFF),
        ),
        ("reduced", &LIGHT, Tokens::standard(accent).reduced_motion()),
    ];
    let mut written = Vec::new();
    for (name, draw) in &scenes {
        for (look, th, tok) in &looks {
            let mut b = Board::new(full, th.desk, accent);
            b.set_tokens(*tok);
            let u = ui(&mut b, win, s, th);
            let t = if tok.motion() { pulse_t } else { 1e4 };
            draw(&mut b, &u, &mons, t, tok.is_high_contrast());
            let path = dir.join(format!("{name}-{look}.png"));
            b.save_png(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            written.push(path);
        }
    }
    Ok(written)
}
