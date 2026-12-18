//! Synthetic windows shared by the property tests and fixtures.
#![allow(dead_code)]

use skyclimb_hints::{Frame, HintNode, Monitor, Patterns, Rect, role};

/// A small deterministic generator (xorshift64*), so failures reproduce from the printed seed.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
    pub fn range(&mut self, lo: i32, hi: i32) -> i32 {
        lo + self.below((hi - lo).max(1) as u64) as i32
    }
    pub fn chance(&mut self, p: f64) -> bool {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 <= p
    }
}

pub fn monitor(rect: Rect, dpi: u32) -> Monitor {
    Monitor { rect, dpi }
}

pub fn one_monitor() -> Vec<Monitor> {
    vec![monitor(Rect::new(0, 0, 2560, 1440), 144)]
}

pub struct Win {
    pub nodes: Vec<HintNode>,
    pub frame: Frame,
}

fn id(n: &mut i32) -> Vec<i32> {
    *n += 1;
    vec![42, *n]
}

/// A window with a toolbar of `count` icon buttons, `size` px square, `spacing` px apart.
pub fn toolbar(count: usize, size: i32, spacing: i32, dpi: u32) -> Win {
    let mut k = 0;
    let win = Rect::new(0, 0, 2400, 400);
    let mut nodes = vec![HintNode::new(id(&mut k), role::WINDOW, win)];
    nodes.push(HintNode::new(id(&mut k), role::TOOLBAR, Rect::new(0, 40, 2400, 40 + size + 8)).child_of(0));
    for i in 0..count as i32 {
        let r = Rect::from_xywh(8 + i * (size + spacing), 44, size, size);
        nodes.push(HintNode::new(id(&mut k), role::BUTTON, r).child_of(1));
    }
    Win {
        nodes,
        frame: Frame::new(win, vec![monitor(Rect::new(0, 0, 2560, 1440), dpi)]),
    }
}

/// A scrolling list of `count` rows of `row_h` px; the list viewport is `view_h` tall and scrolled by
/// `scroll` px. Every third row holds a checkbox at its right end.
pub fn list(count: usize, row_h: i32, view_h: i32, scroll: i32, dpi: u32) -> Win {
    let mut k = 0;
    let win = Rect::new(100, 50, 1100, 50 + view_h + 100);
    let mut nodes = vec![HintNode::new(id(&mut k), role::WINDOW, win)];
    let viewport = Rect::new(120, 120, 1080, 120 + view_h);
    nodes.push(
        HintNode::new(id(&mut k), role::LIST, viewport)
            .with(Patterns {
                scroll: true,
                ..Patterns::default()
            })
            .child_of(0),
    );
    for i in 0..count as i32 {
        let top = viewport.top + i * row_h - scroll;
        let r = Rect::new(viewport.left, top, viewport.right, top + row_h);
        let mut item = HintNode::new(vec![42, 1000 + i], role::LISTITEM, r)
            .named(&format!("Document {i:03}.docx"))
            .child_of(1);
        item.offscreen = r.top >= viewport.bottom || r.bottom <= viewport.top;
        let off = item.offscreen;
        let at = nodes.len();
        nodes.push(item);
        if i % 3 == 0 {
            let side = (row_h - 6).max(4);
            let mut cb = HintNode::new(
                vec![42, 5000 + i],
                role::CHECKBOX,
                Rect::from_xywh(r.right - side - 8, r.top + 3, side, side),
            )
            .invoke()
            .child_of(at);
            cb.offscreen = off;
            nodes.push(cb);
        }
    }
    Win {
        nodes,
        frame: Frame::new(win, vec![monitor(Rect::new(0, 0, 2560, 100_000), dpi)]),
    }
}

/// A window with content buttons and a dialog (nested window) on top of some of them.
pub fn dialog_over_content() -> Win {
    let mut k = 0;
    let win = Rect::new(0, 0, 1200, 800);
    let mut nodes = vec![HintNode::new(id(&mut k), role::WINDOW, win)];
    let pane = nodes.len();
    nodes.push(HintNode::new(id(&mut k), role::PANE, Rect::new(0, 0, 1200, 800)).child_of(0));
    for row in 0..6 {
        for col in 0..8 {
            let r = Rect::from_xywh(20 + col * 140, 60 + row * 110, 120, 32);
            nodes.push(
                HintNode::new(id(&mut k), role::BUTTON, r)
                    .named(&format!("Button {row}{col}"))
                    .child_of(pane),
            );
        }
    }
    let dlg = nodes.len();
    nodes.push(
        HintNode::new(id(&mut k), role::WINDOW, Rect::new(300, 200, 900, 600))
            .named("Save as")
            .child_of(0),
    );
    nodes.push(
        HintNode::new(id(&mut k), role::EDIT, Rect::new(330, 260, 870, 292))
            .focusable()
            .child_of(dlg),
    );
    nodes.push(
        HintNode::new(id(&mut k), role::BUTTON, Rect::new(660, 540, 760, 572))
            .named("Save")
            .child_of(dlg),
    );
    nodes.push(
        HintNode::new(id(&mut k), role::BUTTON, Rect::new(770, 540, 870, 572))
            .named("Cancel")
            .child_of(dlg),
    );
    Win {
        nodes,
        frame: Frame::new(win, one_monitor()),
    }
}

/// A random but tidy window, the way real ones are laid out: a stack of sections (toolbars of icons,
/// lists of rows with an optional checkbox at the right end, forms of fields, button rows), controls
/// never overlapping, at DPI scale `dpi / 96`.
pub fn tidy(rng: &mut Rng, dpi: u32) -> Win {
    let s = dpi as f32 / 96.0;
    let px = |v: i32| (v as f32 * s).round() as i32;
    let mut k = 0;
    let w = px(rng.range(500, 1400));
    let win = Rect::from_xywh(rng.range(0, 300), rng.range(0, 200), w, px(1000));
    let mut nodes = vec![HintNode::new(id(&mut k), role::WINDOW, win)];
    let mut y = win.top + px(rng.range(4, 30));
    while y < win.bottom - px(60) {
        let sec = nodes.len();
        let kind = rng.below(4);
        let bottom = match kind {
            0 => {
                // Toolbar of icons.
                let size = px(rng.range(20, 40));
                let spacing = px(rng.range(0, 8)).max(2);
                nodes.push(HintNode::new(id(&mut k), role::TOOLBAR, Rect::new(win.left, y, win.right, y + size)).child_of(0));
                let mut x = win.left + px(rng.range(4, 40));
                while x + size < win.right - px(8) {
                    nodes.push(HintNode::new(id(&mut k), role::BUTTON, Rect::from_xywh(x, y, size, size)).child_of(sec));
                    x += size + spacing;
                }
                y + size
            }
            1 => {
                // List rows.
                let row = px(rng.range(18, 40));
                let n = rng.range(2, 25);
                let left = win.left + px(rng.range(0, 200));
                let right = (left + px(rng.range(200, 900))).min(win.right);
                nodes.push(
                    HintNode::new(id(&mut k), role::LIST, Rect::new(left, y, right, y + n * row))
                        .with(Patterns {
                            scroll: true,
                            ..Patterns::default()
                        })
                        .child_of(0),
                );
                let check = rng.chance(0.4);
                for i in 0..n {
                    let r = Rect::new(left, y + i * row, right, y + (i + 1) * row);
                    let it = nodes.len();
                    nodes.push(HintNode::new(id(&mut k), role::LISTITEM, r).named("Report.xlsx").child_of(sec));
                    if check {
                        let side = row - px(6);
                        nodes.push(
                            HintNode::new(
                                id(&mut k),
                                role::CHECKBOX,
                                Rect::from_xywh(right - side - px(8), r.top + px(3), side, side),
                            )
                            .invoke()
                            .child_of(it),
                        );
                    }
                }
                y + n * row
            }
            2 => {
                // A form: one field per row.
                let n = rng.range(1, 6);
                nodes.push(HintNode::new(id(&mut k), role::GROUP, Rect::new(win.left, y, win.right, y + n * px(40))).child_of(0));
                for i in 0..n {
                    let r = Rect::from_xywh(win.left + px(120), y + i * px(40), px(rng.range(120, 360)), px(28));
                    nodes.push(HintNode::new(id(&mut k), role::EDIT, r).focusable().child_of(sec));
                }
                y + n * px(40)
            }
            _ => {
                // A row of text buttons.
                nodes.push(HintNode::new(id(&mut k), role::PANE, Rect::new(win.left, y, win.right, y + px(32))).child_of(0));
                let mut x = win.left + px(rng.range(8, 300));
                loop {
                    let bw = px(rng.range(60, 140));
                    if x + bw > win.right - px(8) {
                        break;
                    }
                    nodes.push(
                        HintNode::new(id(&mut k), role::BUTTON, Rect::from_xywh(x, y, bw, px(32)))
                            .named("Continue")
                            .child_of(sec),
                    );
                    x += bw + px(rng.range(4, 16));
                }
                y + px(32)
            }
        };
        y = bottom + px(rng.range(12, 40));
    }
    Win {
        nodes,
        frame: Frame::new(win, vec![monitor(Rect::new(-4000, -2000, 8000, 8000), dpi)]),
    }
}

/// A random window: panes (some scrolling) holding controls of random size and role, some disabled,
/// offscreen or password fields, acting children, popup menus, occluders and sometimes two monitors
/// with different DPI.
pub fn random(rng: &mut Rng, dpi: u32) -> Win {
    let mut k = 0;
    let w = rng.range(300, 2400);
    let h = rng.range(200, 1400);
    let win = Rect::from_xywh(rng.range(-50, 200), rng.range(-20, 100), w, h);
    let mut nodes = vec![HintNode::new(id(&mut k), role::WINDOW, win)];
    let roles = [
        role::BUTTON,
        role::LINK,
        role::LISTITEM,
        role::MENUITEM,
        role::TAB,
        role::CHECKBOX,
        role::EDIT,
        role::TEXT,
        role::IMAGE,
        role::TREEITEM,
        role::COMBOBOX,
    ];
    let panes = rng.range(1, 5);
    for _ in 0..panes {
        let pw = rng.range(80, w.max(81));
        let ph = rng.range(60, h.max(61));
        let pr = Rect::from_xywh(
            win.left + rng.range(0, (w - pw).max(1)),
            win.top + rng.range(0, (h - ph).max(1)),
            pw,
            ph,
        );
        let scrolls = rng.chance(0.4);
        let p = nodes.len();
        nodes.push(
            HintNode::new(id(&mut k), if scrolls { role::LIST } else { role::PANE }, pr)
                .with(Patterns {
                    scroll: scrolls,
                    ..Patterns::default()
                })
                .child_of(0),
        );
        let count = rng.range(0, 120);
        for _ in 0..count {
            let cw = rng.range(4, 220);
            let ch = rng.range(4, 48);
            let r = Rect::from_xywh(pr.left + rng.range(-20, pr.width()), pr.top + rng.range(-20, pr.height()), cw, ch);
            let ct = roles[rng.below(roles.len() as u64) as usize];
            let mut n = HintNode::new(id(&mut k), ct, r).named(if rng.chance(0.7) { "Label text" } else { "" });
            n.parent = Some(p);
            n.enabled = !rng.chance(0.08);
            n.offscreen = rng.chance(0.05);
            n.password = ct == role::EDIT && rng.chance(0.2);
            n.focusable = ct == role::EDIT || rng.chance(0.3);
            n.patterns.invoke = rng.chance(0.4);
            n.patterns.toggle = ct == role::CHECKBOX;
            n.patterns.value = ct == role::EDIT || ct == role::COMBOBOX;
            let at = nodes.len();
            nodes.push(n);
            if rng.chance(0.15) {
                // An acting child, sometimes filling its parent.
                let inner = if rng.chance(0.5) {
                    r.inflate(-1, -1)
                } else {
                    Rect::from_xywh(r.left + 2, r.top + 2, 10, 10)
                };
                nodes.push(HintNode::new(id(&mut k), role::LINK, inner).child_of(at));
            }
        }
        if rng.chance(0.2) {
            let m = nodes.len();
            let mr = Rect::from_xywh(pr.left + 10, pr.top + 10, 160, 200);
            nodes.push(HintNode::new(id(&mut k), role::MENU, mr).child_of(0));
            for i in 0..6 {
                nodes.push(
                    HintNode::new(id(&mut k), role::MENUITEM, Rect::from_xywh(mr.left, mr.top + 4 + i * 30, 160, 28))
                        .named("Menu item")
                        .child_of(m),
                );
            }
        }
    }
    let mons = if rng.chance(0.3) {
        let split = win.left + w / 2;
        vec![
            monitor(Rect::new(-4000, -2000, split, 4000), dpi),
            monitor(Rect::new(split, -2000, split + 4000, 4000), if dpi == 96 { 192 } else { 96 }),
        ]
    } else {
        vec![monitor(Rect::new(-4000, -2000, 6000, 4000), dpi)]
    };
    let mut frame = Frame::new(win, mons);
    if rng.chance(0.3) {
        frame
            .occluders
            .push(Rect::from_xywh(win.left + rng.range(0, w), win.top + rng.range(0, h), 300, 200));
    }
    Win { nodes, frame }
}
