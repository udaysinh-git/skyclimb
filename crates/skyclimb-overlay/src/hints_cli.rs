//! The hint layer in the standalone binary: serve commands, offscreen pictures over made-up windows,
//! and the layout and draw benchmark.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use skyclimb_hints::{self as hints, Filter, Frame, Grid, HintNode, Hints, Monitor, Options, Patterns, role};
use skyclimb_overlay::preview::{self, Board};
use skyclimb_overlay::tokens::Tokens;
use skyclimb_overlay::{AnnotOptions, Color, Geom, HintTag, Overlay, OverlayOptions, Rect, Shape, diag};

fn to_h(r: Rect) -> hints::Rect {
    hints::Rect::new(r.left, r.top, r.right, r.bottom)
}

fn to_o(r: hints::Rect) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

fn rect4(v: &Value) -> Option<Rect> {
    let a: [i32; 4] = serde_json::from_value(v.clone()).ok()?;
    Some(Rect {
        left: a[0],
        top: a[1],
        right: a[2],
        bottom: a[3],
    })
}

fn tags_of(v: &Value) -> Result<Vec<HintTag>, String> {
    let arr = v.get("tags").and_then(Value::as_array).ok_or("missing tags")?;
    arr.iter()
        .map(|t| {
            let text = t.get("text").and_then(Value::as_str).ok_or("tag needs text")?.to_string();
            let rect = t.get("rect").and_then(rect4).ok_or("tag needs rect [l,t,r,b]")?;
            let target = t.get("target").and_then(rect4).unwrap_or(rect);
            let lit = t.get("lit").and_then(Value::as_bool).unwrap_or(false);
            Ok(HintTag { text, rect, target, lit })
        })
        .collect()
}

/// Serve commands for the hint layer. `None` when the line is not one of them.
///   {"cmd":"hints","tags":[{"text":"7","rect":[l,t,r,b],"target":[l,t,r,b],"lit":false}],"group":"hints"}
///   {"cmd":"hints_update","id":7,"tags":[...]}   (or "rects":[[l,t,r,b],...] for the same tags moved)
///   {"cmd":"grid","rect":[l,t,r,b],"group":"grid"}   (narrow with {"cmd":"update","id":..,"rect":[..]})
pub fn command(ov: &Overlay, line: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(line).ok()?;
    let cmd = v.get("cmd")?.as_str()?.to_string();
    if !matches!(cmd.as_str(), "hints" | "hints_update" | "grid") {
        return None;
    }
    let opts = || AnnotOptions {
        group: v.get("group").and_then(Value::as_str).map(str::to_string),
        color: v
            .get("color")
            .and_then(Value::as_str)
            .and_then(|c| c.parse().ok())
            .unwrap_or(Color::Accent),
        ttl_ms: v.get("ttl_ms").and_then(Value::as_u64).map(|t| t as u32),
        delay_ms: None,
        dismiss: Default::default(),
    };
    let res: Result<Value, String> = match cmd.as_str() {
        "hints" => tags_of(&v).and_then(|t| ov.hints(t, opts()).map_err(|e| e.to_string()).map(|id| json!({"id": id}))),
        "grid" => match v.get("rect").and_then(rect4) {
            Some(r) => ov.grid(r, opts()).map_err(|e| e.to_string()).map(|id| json!({"id": id})),
            None => Err("grid needs rect [l,t,r,b]".into()),
        },
        _ => {
            let id = v.get("id").and_then(Value::as_u64);
            let geom = if let Some(rs) = v.get("rects").and_then(Value::as_array) {
                rs.iter()
                    .map(rect4)
                    .collect::<Option<Vec<_>>>()
                    .map(Geom::Rects)
                    .ok_or_else(|| "rects are [l,t,r,b]".to_string())
            } else {
                tags_of(&v).map(Geom::Tags)
            };
            match (id, geom) {
                (Some(id), Ok(g)) => ov.update(id, g).map_err(|e| e.to_string()).map(|_| json!({"id": id})),
                (None, _) => Err("hints_update needs id".into()),
                (_, Err(e)) => Err(e),
            }
        }
    };
    Some(match res {
        Ok(mut x) => {
            x["cmd"] = json!(cmd);
            x["ok"] = json!(true);
            x
        }
        Err(e) => json!({"cmd": cmd, "ok": false, "error": e}),
    })
}

// ---------------------------------------------------------------- made-up windows

#[derive(Clone, Copy)]
struct Theme {
    name: &'static str,
    desk: u32,
    win: u32,
    bar: u32,
    surface: u32,
    ctl: u32,
    edge: u32,
    ink: u32,
    ink2: u32,
    primary: u32,
    on_primary: u32,
    sel: u32,
}

const LIGHT: Theme = Theme {
    name: "light",
    desk: 0x7F95AE,
    win: 0xF3F3F3,
    bar: 0xEEF0F3,
    surface: 0xFFFFFF,
    ctl: 0xFBFBFB,
    edge: 0xE0E0E0,
    ink: 0x1B1B1B,
    ink2: 0x5F6368,
    primary: 0x005FB8,
    on_primary: 0xFFFFFF,
    sel: 0xDCEBFA,
};

const DARK: Theme = Theme {
    name: "dark",
    desk: 0x1E2733,
    win: 0x202020,
    bar: 0x1A1A1A,
    surface: 0x2B2B2B,
    ctl: 0x373737,
    edge: 0x3F3F3F,
    ink: 0xF2F2F2,
    ink2: 0xA8A8A8,
    primary: 0x60CDFF,
    on_primary: 0x0B1A26,
    sel: 0x34495E,
};

const HC: Theme = Theme {
    name: "hc",
    desk: 0x000000,
    win: 0x000000,
    bar: 0x000000,
    surface: 0x000000,
    ctl: 0x000000,
    edge: 0xFFFFFF,
    ink: 0xFFFFFF,
    ink2: 0xFFFFFF,
    primary: 0x1AEBFF,
    on_primary: 0x000000,
    sel: 0x1AEBFF,
};

/// Builds a fake window on a board and the UI Automation nodes that describe it.
struct Ui<'a> {
    b: &'a mut Board,
    nodes: Vec<HintNode>,
    s: f64,
    th: Theme,
    id: i32,
}

const FILES: &[&str] = &[
    "Quarterly report.xlsx",
    "Invoice 0142.pdf",
    "Holiday plan.docx",
    "Logo final.png",
    "Budget 2027.xlsx",
    "Meeting notes.txt",
    "Site photos",
    "Contract draft v3.docx",
    "Roadmap.pptx",
    "Receipts",
];

impl Ui<'_> {
    fn px(&self, v: f64) -> i32 {
        (v * self.s).round() as i32
    }
    fn f(&self) -> f32 {
        self.s as f32
    }
    fn node(&mut self, ct: i32, r: Rect, name: &str, parent: Option<usize>) -> usize {
        self.id += 1;
        let mut n = HintNode::new(vec![42, self.id], ct, to_h(r)).named(name);
        n.parent = parent;
        self.nodes.push(n);
        self.nodes.len() - 1
    }
    fn text(&mut self, s: &str, x: i32, y: i32, size: f64, color: u32, bold: bool) -> i32 {
        self.b.paint_text(s, x, y, (size * self.s) as f32, color, bold)
    }

    /// The window frame with a title bar and its three caption buttons.
    fn window(&mut self, r: Rect, title: &str) -> usize {
        let th = self.th;
        let f = self.f();
        self.b.paint_box(
            Rect {
                top: r.top - 1,
                left: r.left - 1,
                right: r.right + 1,
                bottom: r.bottom + 1,
            },
            th.edge,
            8.0 * f,
        );
        self.b.paint_box(r, th.win, 8.0 * f);
        let w = self.node(role::WINDOW, r, title, None);
        let tb = Rect::from_xywh(r.left, r.top, r.width(), self.px(32.0));
        let bar = self.node(role::TITLEBAR, tb, "", Some(w));
        let ty = tb.top + self.px(8.0);
        self.text(title, r.left + self.px(14.0), ty, 12.0, th.ink, false);
        for (i, name) in ["Close", "Maximize", "Minimize"].into_iter().enumerate() {
            let bw = self.px(46.0);
            let br = Rect::from_xywh(r.right - (i as i32 + 1) * bw, r.top, bw, self.px(32.0));
            let (cx, cy) = br.center();
            let g = self.px(5.0);
            self.b
                .paint_box(Rect::from_xywh(cx - g, cy, 2 * g, self.px(1.0).max(1)), th.ink, 0.0);
            let n = self.node(role::BUTTON, br, name, Some(bar));
            self.nodes[n].patterns.invoke = true;
        }
        w
    }

    fn icon(&mut self, r: Rect, k: usize) {
        let colors = [0x2F6FEB, 0x23915A, 0xD9822B, 0x7A5AF8, 0xD93A2B, 0x0F9BA8];
        let c = colors[k % colors.len()];
        let i = (r.width().min(r.height()) as f64 * 0.28).round() as i32;
        let inner = Rect {
            left: r.left + i,
            top: r.top + i,
            right: r.right - i,
            bottom: r.bottom - i,
        };
        let f = self.f();
        self.b.paint_box(inner, c, 2.0 * f);
    }

    fn icon_button(&mut self, r: Rect, k: usize, parent: usize, name: &str) -> usize {
        let f = self.f();
        self.b.paint_box(r, self.th.ctl, 4.0 * f);
        self.icon(r, k);
        let n = self.node(role::BUTTON, r, name, Some(parent));
        self.nodes[n].patterns.invoke = true;
        n
    }

    fn button(&mut self, r: Rect, name: &str, parent: usize, primary: bool) -> usize {
        let th = self.th;
        let f = self.f();
        if !primary {
            self.b.paint_box(
                Rect {
                    left: r.left - 1,
                    top: r.top - 1,
                    right: r.right + 1,
                    bottom: r.bottom + 1,
                },
                th.edge,
                5.0 * f,
            );
        }
        self.b.paint_box(r, if primary { th.primary } else { th.ctl }, 4.0 * f);
        let tw = self.b.paint_text(name, -10_000, -10_000, 13.0 * f, 0, false);
        let (cx, cy) = r.center();
        self.text(
            name,
            cx - tw / 2,
            cy - self.px(9.0),
            13.0,
            if primary { th.on_primary } else { th.ink },
            false,
        );
        let n = self.node(role::BUTTON, r, name, Some(parent));
        self.nodes[n].patterns.invoke = true;
        n
    }

    fn edit(&mut self, r: Rect, hint: &str, parent: usize) -> usize {
        let th = self.th;
        let f = self.f();
        self.b.paint_box(
            Rect {
                left: r.left - 1,
                top: r.top - 1,
                right: r.right + 1,
                bottom: r.bottom + 1,
            },
            th.edge,
            5.0 * f,
        );
        self.b.paint_box(r, th.surface, 4.0 * f);
        self.text(
            hint,
            r.left + self.px(10.0),
            r.top + (r.height() - self.px(18.0)) / 2,
            13.0,
            th.ink2,
            false,
        );
        let n = self.node(role::EDIT, r, hint, Some(parent));
        self.nodes[n].focusable = true;
        self.nodes[n].patterns.value = true;
        n
    }

    fn row(&mut self, r: Rect, name: &str, parent: usize, k: usize, selected: bool, cols: bool) -> usize {
        let th = self.th;
        if selected {
            let f = self.f();
            self.b.paint_box(r, th.sel, 3.0 * f);
        }
        let ih = (r.height() - self.px(6.0)).max(4);
        let ic = Rect::from_xywh(r.left + self.px(8.0), r.top + (r.height() - ih) / 2, ih, ih);
        self.icon(ic, k);
        let size = if r.height() < self.px(22.0) { 12.0 } else { 13.0 };
        self.text(
            name,
            ic.right + self.px(8.0),
            r.top + (r.height() - self.px(size * 1.35)) / 2,
            size,
            th.ink,
            false,
        );
        if cols {
            let x = r.left + self.px(300.0);
            let dates = ["12/03/2026 09:14", "28/02/2026 17:40", "02/01/2026 11:02"];
            self.text(dates[k % 3], x, r.top + (r.height() - self.px(17.0)) / 2, 12.0, th.ink2, false);
            let sizes = ["24 KB", "1.2 MB", "380 KB", "8 KB"];
            self.text(
                sizes[k % 4],
                x + self.px(170.0),
                r.top + (r.height() - self.px(17.0)) / 2,
                12.0,
                th.ink2,
                false,
            );
        }
        let n = self.node(role::LISTITEM, r, name, Some(parent));
        self.nodes[n].patterns.selection_item = true;
        n
    }

    fn checkbox(&mut self, x: i32, y: i32, label: &str, parent: usize, on: bool) -> usize {
        let th = self.th;
        let f = self.f();
        let side = self.px(16.0);
        let bx = Rect::from_xywh(x, y, side, side);
        self.b.paint_box(
            Rect {
                left: bx.left - 1,
                top: bx.top - 1,
                right: bx.right + 1,
                bottom: bx.bottom + 1,
            },
            th.ink2,
            3.0 * f,
        );
        self.b.paint_box(bx, if on { th.primary } else { th.surface }, 3.0 * f);
        let tw = self.text(label, x + side + self.px(8.0), y - self.px(1.0), 13.0, th.ink, false);
        let r = Rect::from_xywh(x, y - self.px(2.0), side + self.px(8.0) + tw, side + self.px(4.0));
        let n = self.node(role::CHECKBOX, r, label, Some(parent));
        self.nodes[n].patterns.toggle = true;
        n
    }

    fn link(&mut self, x: i32, y: i32, text: &str, parent: usize, size: f64) -> (usize, i32) {
        let c = self.th.primary;
        let tw = self.text(text, x, y, size, c, false);
        let h = self.px(size * 1.35);
        self.b
            .paint_box(Rect::from_xywh(x, y + h - self.px(2.0), tw, self.px(1.0).max(1)), c, 0.0);
        let n = self.node(role::LINK, Rect::from_xywh(x, y, tw, h), text, Some(parent));
        (n, tw)
    }

    fn scroll_list(&mut self, r: Rect, parent: usize) -> usize {
        let n = self.node(role::LIST, r, "Items", Some(parent));
        self.nodes[n].patterns = Patterns {
            scroll: true,
            ..Patterns::default()
        };
        n
    }
}

/// An Explorer-like window: ribbon toolbar, address and search boxes, a folder tree, a file list with
/// columns, and a status bar with view buttons.
fn explorer(ui: &mut Ui, r: Rect) {
    let th = ui.th;
    let w = ui.window(r, "Documents");
    let px = |ui: &Ui, v: f64| ui.px(v);
    // Command bar.
    let cb = Rect::from_xywh(r.left, r.top + px(ui, 32.0), r.width(), px(ui, 44.0));
    let f = ui.f();
    ui.b.paint_box(cb, th.bar, 0.0);
    let bar = ui.node(role::TOOLBAR, cb, "Command bar", Some(w));
    let mut x = r.left + px(ui, 12.0);
    let new = Rect::from_xywh(x, cb.top + px(ui, 6.0), px(ui, 76.0), px(ui, 32.0));
    ui.button(new, "New", bar, false);
    x = new.right + px(ui, 12.0);
    for k in 0..6 {
        let ir = Rect::from_xywh(x, cb.top + px(ui, 6.0), px(ui, 32.0), px(ui, 32.0));
        ui.icon_button(ir, k, bar, ["Cut", "Copy", "Paste", "Rename", "Share", "Delete"][k]);
        x = ir.right + px(ui, 4.0);
    }
    for name in ["Sort", "View", "Filter"] {
        let br = Rect::from_xywh(x + px(ui, 8.0), cb.top + px(ui, 6.0), px(ui, 64.0), px(ui, 32.0));
        ui.button(br, name, bar, false);
        x = br.right;
    }
    // Address row.
    let ar = Rect::from_xywh(r.left, cb.bottom, r.width(), px(ui, 44.0));
    let nav = ui.node(role::TOOLBAR, ar, "Navigation", Some(w));
    let mut x = r.left + px(ui, 8.0);
    for k in 0..3 {
        let ir = Rect::from_xywh(x, ar.top + px(ui, 6.0), px(ui, 32.0), px(ui, 32.0));
        ui.icon_button(ir, k + 3, nav, ["Back", "Forward", "Up"][k]);
        x = ir.right + px(ui, 2.0);
    }
    let addr = Rect {
        left: x + px(ui, 8.0),
        top: ar.top + px(ui, 6.0),
        right: r.right - px(ui, 260.0),
        bottom: ar.top + px(ui, 38.0),
    };
    ui.edit(addr, "This PC > Documents", nav);
    let search = Rect {
        left: addr.right + px(ui, 8.0),
        top: addr.top,
        right: r.right - px(ui, 12.0),
        bottom: addr.bottom,
    };
    ui.edit(search, "Search Documents", nav);
    // Folder tree.
    let body_top = ar.bottom + px(ui, 4.0);
    let status_h = px(ui, 28.0);
    let tree = Rect {
        left: r.left + px(ui, 4.0),
        top: body_top,
        right: r.left + px(ui, 200.0),
        bottom: r.bottom - status_h,
    };
    ui.b.paint_box(tree, th.win, 0.0);
    let tn = ui.node(role::TREE, tree, "Navigation pane", Some(w));
    ui.nodes[tn].patterns.scroll = true;
    let folders = [
        "Home",
        "Gallery",
        "Desktop",
        "Downloads",
        "Documents",
        "Pictures",
        "Music",
        "Videos",
        "This PC",
        "Network",
    ];
    for (i, name) in folders.iter().enumerate() {
        let rr = Rect::from_xywh(
            tree.left + px(ui, 4.0),
            tree.top + px(ui, 4.0 + 30.0 * i as f64),
            tree.width() - px(ui, 8.0),
            px(ui, 28.0),
        );
        if rr.bottom > tree.bottom {
            break;
        }
        let n = ui.row(rr, name, tn, i + 2, *name == "Documents", false);
        ui.nodes[n].control_type = role::TREEITEM;
        ui.nodes[n].key.1 = role::TREEITEM;
        ui.nodes[n].patterns.expand = true;
    }
    // File list with column headers.
    let list = Rect {
        left: tree.right + px(ui, 6.0),
        top: body_top,
        right: r.right - px(ui, 6.0),
        bottom: r.bottom - status_h,
    };
    ui.b.paint_box(list, th.surface, 4.0 * f);
    let head = Rect::from_xywh(list.left, list.top, list.width(), px(ui, 30.0));
    let hn = ui.node(role::HEADER, head, "", Some(w));
    for (i, (name, wd)) in [("Name", 300.0), ("Date modified", 170.0), ("Size", 100.0)].iter().enumerate() {
        let x0 = list.left + px(ui, [0.0, 300.0, 470.0][i]);
        let hr = Rect::from_xywh(x0, head.top, px(ui, *wd), head.height());
        ui.text(name, hr.left + px(ui, 12.0), hr.top + px(ui, 6.0), 12.0, th.ink2, false);
        let n = ui.node(role::HEADERITEM, hr, name, Some(hn));
        ui.nodes[n].patterns.invoke = true;
    }
    let ln = ui.scroll_list(Rect { top: head.bottom, ..list }, w);
    let row_h = px(ui, 30.0);
    let mut y = head.bottom + px(ui, 2.0);
    let mut k = 0;
    while y + row_h <= list.bottom {
        let rr = Rect::from_xywh(list.left + px(ui, 4.0), y, list.width() - px(ui, 8.0), row_h);
        ui.row(rr, FILES[k % FILES.len()], ln, k, k == 2, true);
        y += row_h;
        k += 1;
    }
    // Status bar.
    let sb = Rect::from_xywh(r.left, r.bottom - status_h, r.width(), status_h);
    let sn = ui.node(role::STATUSBAR, sb, "", Some(w));
    ui.text(
        &format!("{k} items"),
        sb.left + px(ui, 12.0),
        sb.top + px(ui, 5.0),
        12.0,
        th.ink2,
        false,
    );
    for i in 0..2 {
        let ir = Rect::from_xywh(
            sb.right - px(ui, 64.0) + i * px(ui, 28.0),
            sb.top + px(ui, 2.0),
            px(ui, 24.0),
            px(ui, 24.0),
        );
        ui.icon_button(ir, i as usize, sn, ["Details", "Large icons"][i as usize]);
    }
}

/// Two rows of small icon buttons, like a word processor's ribbon.
fn ribbon(ui: &mut Ui, r: Rect) {
    let th = ui.th;
    let w = ui.window(r, "Report.docx");
    let tabs = Rect::from_xywh(r.left, r.top + ui.px(32.0), r.width(), ui.px(30.0));
    let tl = ui.node(role::TABLIST, tabs, "Ribbon tabs", Some(w));
    let mut x = r.left + ui.px(12.0);
    for name in [
        "File",
        "Home",
        "Insert",
        "Draw",
        "Design",
        "Layout",
        "References",
        "Review",
        "View",
        "Help",
    ] {
        let tw = ui.b.paint_text(name, -10_000, -10_000, 13.0 * ui.f(), 0, false);
        let tr = Rect::from_xywh(x, tabs.top + ui.px(3.0), tw + ui.px(16.0), ui.px(26.0));
        ui.text(name, tr.left + ui.px(8.0), tr.top + ui.px(4.0), 13.0, th.ink, name == "Home");
        let n = ui.node(role::TAB, tr, name, Some(tl));
        ui.nodes[n].patterns.selection_item = true;
        x = tr.right + ui.px(2.0);
    }
    let band = Rect::from_xywh(r.left + ui.px(6.0), tabs.bottom + ui.px(2.0), r.width() - ui.px(12.0), ui.px(64.0));
    let f = ui.f();
    ui.b.paint_box(band, th.surface, 6.0 * f);
    let tb = ui.node(role::TOOLBAR, band, "Home", Some(w));
    let size = ui.px(24.0);
    let mut k = 0;
    for rowi in 0..2 {
        let mut x = band.left + ui.px(10.0);
        let y = band.top + ui.px(5.0) + rowi * (size + ui.px(6.0));
        let mut count = 0;
        while x + size < band.right - ui.px(10.0) && count < 34 {
            let ir = Rect::from_xywh(x, y, size, size);
            ui.icon_button(ir, k, tb, "");
            k += 1;
            count += 1;
            x += size + if count % 6 == 0 { ui.px(14.0) } else { ui.px(2.0) };
        }
    }
    // A page with text below.
    let page = Rect {
        left: r.left + ui.px(120.0),
        top: band.bottom + ui.px(16.0),
        right: r.right - ui.px(120.0),
        bottom: r.bottom - ui.px(8.0),
    };
    ui.b.paint_box(page, th.surface, 0.0);
    let d = ui.node(role::DOCUMENT, page, "Page 1", Some(w));
    ui.nodes[d].focusable = true;
    let lines = [
        "Quarterly summary",
        "Revenue grew in every region this quarter, led by the new subscription plans.",
        "Costs stayed flat. The detailed figures are in the attached workbook.",
    ];
    for (i, l) in lines.iter().enumerate() {
        ui.text(
            l,
            page.left + ui.px(40.0),
            page.top + ui.px(30.0 + 26.0 * i as f64),
            if i == 0 { 18.0 } else { 13.0 },
            th.ink,
            i == 0,
        );
    }
}

/// A spreadsheet-like grid of `cols` x `rows` cells, every cell a data item.
fn cells(ui: &mut Ui, r: Rect, cols: i32, rows: i32) {
    let th = ui.th;
    let w = ui.window(r, "Budget 2027.xlsx");
    let grid = Rect {
        left: r.left + ui.px(40.0),
        top: r.top + ui.px(70.0),
        right: r.right - ui.px(8.0),
        bottom: r.bottom - ui.px(8.0),
    };
    ui.b.paint_box(grid, th.surface, 0.0);
    let g = ui.node(role::DATAGRID, grid, "Sheet1", Some(w));
    ui.nodes[g].patterns.scroll = true;
    let cw = grid.width() / cols;
    let ch = grid.height() / rows;
    for c in 0..cols {
        let x = grid.left + c * cw;
        ui.b.paint_box(Rect::from_xywh(x, grid.top, 1, grid.height()), th.edge, 0.0);
        ui.text(
            &((b'A' + c as u8) as char).to_string(),
            x + cw / 2 - ui.px(4.0),
            grid.top - ui.px(20.0),
            12.0,
            th.ink2,
            false,
        );
    }
    for rr in 0..rows {
        let y = grid.top + rr * ch;
        ui.b.paint_box(Rect::from_xywh(grid.left, y, grid.width(), 1), th.edge, 0.0);
        ui.text(&(rr + 1).to_string(), r.left + ui.px(10.0), y + ui.px(2.0), 11.0, th.ink2, false);
        for c in 0..cols {
            let cr = Rect::from_xywh(grid.left + c * cw, y, cw, ch);
            let v = ((rr * 37 + c * 101) % 9000 + 100).to_string();
            ui.text(&v, cr.right - ui.px(40.0), cr.top + (ch - ui.px(16.0)) / 2, 11.5, th.ink, false);
            let n = ui.node(role::DATAITEM, cr, &v, Some(g));
            ui.nodes[n].patterns.selection_item = true;
        }
    }
}

/// A list view with many short rows in columns (Explorer's List view).
fn many(ui: &mut Ui, r: Rect, count: usize, row_h: f64) {
    let th = ui.th;
    let w = ui.window(r, "Photos");
    let area = Rect {
        left: r.left + ui.px(6.0),
        top: r.top + ui.px(40.0),
        right: r.right - ui.px(6.0),
        bottom: r.bottom - ui.px(6.0),
    };
    let f = ui.f();
    ui.b.paint_box(area, th.surface, 4.0 * f);
    let l = ui.scroll_list(area, w);
    let rh = ui.px(row_h);
    let per_col = ((area.height() - ui.px(8.0)) / rh).max(1) as usize;
    let cols = count.div_ceil(per_col);
    let cw = (area.width() - ui.px(8.0)) / cols as i32;
    for i in 0..count {
        let (c, rr) = ((i / per_col) as i32, (i % per_col) as i32);
        let rect = Rect::from_xywh(
            area.left + ui.px(4.0) + c * cw,
            area.top + ui.px(4.0) + rr * rh,
            cw - ui.px(6.0),
            rh,
        );
        ui.row(rect, &format!("IMG_{:04}.jpg", 2100 + i), l, i, false, false);
    }
}

/// A dialog over a settings window: the controls under the dialog get no tags.
fn dialog(ui: &mut Ui, r: Rect) {
    let th = ui.th;
    let w = ui.window(r, "Settings");
    let pane = ui.node(role::PANE, r, "", Some(w));
    for i in 0..9 {
        let y = r.top + ui.px(60.0 + 44.0 * i as f64);
        if y + ui.px(30.0) > r.bottom {
            break;
        }
        ui.text(
            &format!("Option group {}", i + 1),
            r.left + ui.px(24.0),
            y + ui.px(6.0),
            13.0,
            th.ink,
            false,
        );
        ui.checkbox(r.left + ui.px(220.0), y + ui.px(7.0), "Enabled", pane, i % 2 == 0);
        ui.button(
            Rect::from_xywh(r.right - ui.px(140.0), y, ui.px(110.0), ui.px(30.0)),
            "Change",
            pane,
            false,
        );
    }
    // The dialog, a nested window above the middle.
    let dr = Rect::from_xywh(r.left + ui.px(150.0), r.top + ui.px(110.0), ui.px(420.0), ui.px(230.0));
    let f = ui.f();
    ui.b.paint_box(
        Rect {
            left: dr.left - ui.px(6.0),
            top: dr.top - ui.px(2.0),
            right: dr.right + ui.px(6.0),
            bottom: dr.bottom + ui.px(10.0),
        },
        if th.name == "dark" { 0x0B0B0B } else { 0xB8BCC2 },
        12.0 * f,
    );
    let d = ui.window(dr, "Rename item");
    ui.text("New name", dr.left + ui.px(20.0), dr.top + ui.px(48.0), 13.0, th.ink, false);
    ui.edit(
        Rect::from_xywh(dr.left + ui.px(20.0), dr.top + ui.px(72.0), dr.width() - ui.px(40.0), ui.px(32.0)),
        "Holiday plan.docx",
        d,
    );
    ui.checkbox(dr.left + ui.px(20.0), dr.top + ui.px(122.0), "Keep the file extension", d, true);
    ui.button(
        Rect::from_xywh(dr.right - ui.px(230.0), dr.bottom - ui.px(52.0), ui.px(100.0), ui.px(32.0)),
        "Rename",
        d,
        true,
    );
    ui.button(
        Rect::from_xywh(dr.right - ui.px(120.0), dr.bottom - ui.px(52.0), ui.px(100.0), ui.px(32.0)),
        "Cancel",
        d,
        false,
    );
}

/// A web page over a busy, colourful hero image: nav links, inline links, buttons on the photo.
fn web(ui: &mut Ui, r: Rect) {
    let th = ui.th;
    let w = ui.window(r, "Trail guide - Browser");
    let doc = Rect {
        top: r.top + ui.px(32.0),
        ..r
    };
    let d = ui.node(role::DOCUMENT, doc, "Trail guide", Some(w));
    let nav = Rect::from_xywh(r.left, doc.top, r.width(), ui.px(48.0));
    let mut x = r.left + ui.px(24.0);
    for name in ["Trails", "Maps", "Weather", "Gear", "Community", "Sign in"] {
        let (_, tw) = ui.link(x, nav.top + ui.px(14.0), name, d, 14.0);
        x += tw + ui.px(28.0);
    }
    // The hero: overlapping coloured blobs stand in for a photo.
    let hero = Rect::from_xywh(r.left, nav.bottom, r.width(), ui.px(250.0));
    let mut seed = 7u32;
    let mut rnd = |m: i32| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        ((seed >> 8) % m.max(1) as u32) as i32
    };
    let palette = [
        0x2E5E3A, 0x8BB174, 0xE8C468, 0x4A7FB0, 0x9CC7E0, 0xF2F2E8, 0x6B4F3A, 0xC75D3B, 0x1F2A30,
    ];
    ui.b.paint_box(hero, 0x4A7FB0, 0.0);
    for _ in 0..160 {
        let bw = ui.px(30.0 + rnd(180) as f64);
        let bh = ui.px(20.0 + rnd(120) as f64);
        let bx = Rect::from_xywh(
            hero.left + rnd(hero.width()) - bw / 2,
            hero.top + rnd(hero.height()) - bh / 2,
            bw,
            bh,
        )
        .intersect_with(&hero);
        let c = palette[rnd(palette.len() as i32) as usize];
        let f = ui.f();
        ui.b.paint_box(bx, c, 18.0 * f);
    }
    ui.text(
        "Find your next trail",
        hero.left + ui.px(40.0),
        hero.top + ui.px(60.0),
        28.0,
        0xFFFFFF,
        true,
    );
    let b1 = Rect::from_xywh(hero.left + ui.px(40.0), hero.top + ui.px(130.0), ui.px(140.0), ui.px(38.0));
    ui.button(b1, "Explore maps", d, true);
    let b2 = Rect::from_xywh(b1.right + ui.px(12.0), b1.top, ui.px(120.0), ui.px(38.0));
    ui.button(b2, "Plan a trip", d, false);
    // Text with inline links.
    let mut y = hero.bottom + ui.px(24.0);
    let para: [&[(&str, bool)]; 3] = [
        &[
            ("Spring conditions are ", false),
            ("posted daily", true),
            (" by local rangers. Check the ", false),
            ("snow report", true),
            (" before you go.", false),
        ],
        &[
            ("New this year: ", false),
            ("accessible trails", true),
            (", ", false),
            ("dog friendly routes", true),
            (" and ", false),
            ("camp sites", true),
            (".", false),
        ],
        &[
            ("Read the ", false),
            ("safety guide", true),
            (" or ", false),
            ("ask the community", true),
            (" about routes near you.", false),
        ],
    ];
    for p in para {
        let mut x = r.left + ui.px(40.0);
        for (t, is_link) in p {
            if *is_link {
                let (_, tw) = ui.link(x, y, t, d, 14.0);
                x += tw;
            } else {
                let tw = ui.text(t, x, y, 14.0, th.ink, false);
                // Browsers expose plain runs as Text nodes; tags keep off them.
                let h = ui.px(14.0 * 1.35);
                ui.node(role::TEXT, Rect::from_xywh(x, y, tw, h), t, Some(d));
                x += tw;
            }
        }
        y += ui.px(30.0);
    }
    let sr = Rect::from_xywh(r.left + ui.px(40.0), y + ui.px(10.0), ui.px(320.0), ui.px(34.0));
    ui.edit(sr, "Search trails", d);
    ui.button(
        Rect::from_xywh(sr.right + ui.px(8.0), sr.top, ui.px(90.0), ui.px(34.0)),
        "Search",
        d,
        true,
    );
}

/// Tiny controls: a colour palette of 14 px swatches and small toggles.
fn tiny(ui: &mut Ui, r: Rect) {
    let th = ui.th;
    let w = ui.window(r, "Paint");
    let tb = Rect::from_xywh(r.left, r.top + ui.px(32.0), r.width(), ui.px(90.0));
    let f = ui.f();
    ui.b.paint_box(tb, th.bar, 0.0);
    let t = ui.node(role::TOOLBAR, tb, "Colours", Some(w));
    let sw = ui.px(14.0);
    let colors = [
        0x000000, 0x7F7F7F, 0x880015, 0xED1C24, 0xFF7F27, 0xFFF200, 0x22B14C, 0x00A2E8, 0x3F48CC, 0xA349A4, 0xFFFFFF, 0xC3C3C3, 0xB97A57,
        0xFFAEC9, 0xFFC90E, 0xEFE4B0, 0xB5E61D, 0x99D9EA, 0x7092BE, 0xC8BFE7,
    ];
    for row in 0..2 {
        for (i, c) in colors.iter().enumerate().skip(row * 10).take(10) {
            let col = (i % 10) as i32;
            let sr = Rect::from_xywh(
                tb.left + ui.px(300.0) + col * (sw + ui.px(4.0)),
                tb.top + ui.px(16.0) + row as i32 * (sw + ui.px(6.0)),
                sw,
                sw,
            );
            ui.b.paint_box(
                Rect {
                    left: sr.left - 1,
                    top: sr.top - 1,
                    right: sr.right + 1,
                    bottom: sr.bottom + 1,
                },
                th.ink2,
                2.0 * f,
            );
            ui.b.paint_box(sr, *c, 2.0 * f);
            let n = ui.node(role::BUTTON, sr, "", Some(t));
            ui.nodes[n].patterns.invoke = true;
        }
    }
    for k in 0..8 {
        let ir = Rect::from_xywh(
            tb.left + ui.px(16.0) + (k % 4) * ui.px(22.0),
            tb.top + ui.px(14.0) + (k / 4) * ui.px(22.0),
            ui.px(18.0),
            ui.px(18.0),
        );
        ui.icon_button(ir, k as usize, t, "");
    }
    let canvas = Rect {
        left: r.left + ui.px(10.0),
        top: tb.bottom + ui.px(10.0),
        right: r.right - ui.px(10.0),
        bottom: r.bottom - ui.px(10.0),
    };
    ui.b.paint_box(canvas, 0xFFFFFF, 0.0);
}

trait Clip {
    fn intersect_with(&self, o: &Rect) -> Rect;
}

impl Clip for Rect {
    fn intersect_with(&self, o: &Rect) -> Rect {
        Rect {
            left: self.left.max(o.left),
            top: self.top.max(o.top),
            right: self.right.min(o.right),
            bottom: self.bottom.min(o.bottom),
        }
    }
}

fn mon(r: Rect, dpi: u32) -> diag::MonitorInfo {
    diag::MonitorInfo {
        rect: r,
        work: r,
        dpi,
        primary: r.left == 0,
    }
}

fn hint_mons(mons: &[diag::MonitorInfo]) -> Vec<Monitor> {
    mons.iter()
        .map(|m| Monitor {
            rect: to_h(m.rect),
            dpi: m.dpi,
        })
        .collect()
}

/// Lay out tags for the nodes, as the engine would.
fn layout(nodes: &[HintNode], win: Rect, mons: &[diag::MonitorInfo], filter: Filter, scheme: hints::Scheme) -> Hints {
    let frame = Frame::new(to_h(win), hint_mons(mons));
    let opts = Options {
        scheme,
        max_tags: 600,
        ..Options::default()
    };
    Hints::show(nodes, &frame, filter, opts, 0)
}

struct Shot {
    name: String,
    board: Board,
    /// Regions to also write at 2x, nearest neighbour, for checking legibility.
    zooms: Vec<Rect>,
}

fn write(dir: &Path, shot: &Shot, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let p = dir.join(format!("{}.png", shot.name));
    shot.board.save_png(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    out.push(p);
    let (bw, bh) = (shot.board.width(), shot.board.height());
    let rgb = shot.board.bytes();
    for (i, z) in shot.zooms.iter().enumerate() {
        let (x0, y0) = (z.left.max(0) as usize, z.top.max(0) as usize);
        let (x1, y1) = ((z.right.max(0) as usize).min(bw), (z.bottom.max(0) as usize).min(bh));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let (w, h) = ((x1 - x0) * 2, (y1 - y0) * 2);
        let mut px = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let k = ((y0 + y / 2) * bw + x0 + x / 2) * 3;
                px.extend_from_slice(&rgb[k..k + 3]);
            }
        }
        let p = dir.join(format!("{}-zoom{}.png", shot.name, i + 1));
        preview::write_png(&p, w, h, &px).map_err(|e| format!("{}: {e}", p.display()))?;
        out.push(p);
    }
    Ok(())
}

fn tags_shape(h: &Hints) -> Shape {
    Shape::Hints {
        tags: HintTag::from_hints(h.tags()),
    }
}

/// Render the hint layer over made-up windows into PNGs. Nothing is shown on screen.
pub fn shots(dir: &Path) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let accent = OverlayOptions::default().accent;
    let mut out = Vec::new();
    type Build = fn(&mut Ui, Rect);
    /// Name, builder, logical size, DPI list, themes.
    type Scene = (&'static str, Build, (f64, f64), &'static [u32], &'static [Theme]);
    let scenes: Vec<Scene> = vec![
        ("explorer", explorer, (980.0, 640.0), &[96, 144], &[LIGHT, DARK]),
        ("ribbon", ribbon, (1040.0, 360.0), &[96, 144], &[LIGHT]),
        ("dialog", dialog, (760.0, 460.0), &[144], &[LIGHT, DARK]),
        ("web", web, (900.0, 520.0), &[96, 144], &[LIGHT]),
        ("tiny", tiny, (720.0, 220.0), &[96, 144], &[LIGHT]),
    ];
    for (name, build, (lw, lh), dpis, themes) in &scenes {
        for &dpi in *dpis {
            for th in *themes {
                let s = dpi as f64 / 96.0;
                let px = |v: f64| (v * s).round() as i32;
                let full = Rect::from_xywh(0, 0, px(lw + 40.0), px(lh + 40.0));
                let mons = [mon(full, dpi)];
                let mut b = Board::new(full, th.desk, accent);
                let win = Rect::from_xywh(px(20.0), px(20.0), px(*lw), px(*lh));
                let mut ui = Ui {
                    b: &mut b,
                    nodes: Vec::new(),
                    s,
                    th: *th,
                    id: 0,
                };
                build(&mut ui, win);
                let nodes = std::mem::take(&mut ui.nodes);
                let h = layout(&nodes, win, &mons, Filter::all(), hints::Scheme::Numbers);
                b.annotate(&tags_shape(&h), Color::Accent, &mons, 1e4);
                let zoom = Rect::from_xywh(px(20.0), px(20.0), px(360.0), px(220.0));
                out_shot(dir, format!("{name}-{}-{}", th.name, dpi * 100 / 96), b, vec![zoom], &mut out)?;
            }
        }
    }

    // Explorer variants: a lit tag, high contrast, letters, a filter, mid-fade.
    /// Name, theme, tokens, filter, scheme, lit label, age in ms.
    type Variant = (
        &'static str,
        Theme,
        Option<Tokens>,
        Filter,
        hints::Scheme,
        Option<&'static str>,
        f64,
    );
    let variants: Vec<Variant> = vec![
        ("explorer-lit", LIGHT, None, Filter::all(), hints::Scheme::Numbers, Some("7"), 1e4),
        (
            "explorer-hc",
            HC,
            Some(Tokens::standard(accent).high_contrast(0x1AEBFF, 0x000000, 0x000000, 0xFFFFFF)),
            Filter::all(),
            hints::Scheme::Numbers,
            None,
            1e4,
        ),
        ("explorer-letters", DARK, None, Filter::all(), hints::Scheme::Letters, None, 1e4),
        (
            "explorer-only-toolbar",
            LIGHT,
            None,
            Filter::parse("only the toolbar").unwrap_or_default(),
            hints::Scheme::Numbers,
            None,
            1e4,
        ),
        ("explorer-fade-45ms", LIGHT, None, Filter::all(), hints::Scheme::Numbers, None, 45.0),
    ];
    for (name, th, tok, filter, scheme, lit, t) in variants {
        let dpi = 144;
        let s = 1.5;
        let px = |v: f64| (v * s).round() as i32;
        let full = Rect::from_xywh(0, 0, px(1020.0), px(680.0));
        let mons = [mon(full, dpi)];
        let mut b = Board::new(full, th.desk, accent);
        if let Some(t) = tok {
            b.set_tokens(t);
        }
        let win = Rect::from_xywh(px(20.0), px(20.0), px(980.0), px(640.0));
        let mut ui = Ui {
            b: &mut b,
            nodes: Vec::new(),
            s,
            th,
            id: 0,
        };
        explorer(&mut ui, win);
        let nodes = std::mem::take(&mut ui.nodes);
        let h = layout(&nodes, win, &mons, filter, scheme);
        let mut tags = HintTag::from_hints(h.tags());
        if let Some(l) = lit {
            for t in &mut tags {
                t.lit = t.text == l;
            }
        }
        b.annotate(&Shape::Hints { tags }, Color::Accent, &mons, t);
        let zoom = Rect::from_xywh(px(20.0), px(20.0), px(360.0), px(220.0));
        out_shot(dir, name.to_string(), b, vec![zoom], &mut out)?;
    }

    // Density: 300 cells, and 500 list rows at 100%.
    {
        let (dpi, s) = (96, 1.0);
        let full = Rect::from_xywh(0, 0, 1240, 760);
        let mons = [mon(full, dpi)];
        let mut b = Board::new(full, LIGHT.desk, accent);
        let win = Rect::from_xywh(20, 20, 1200, 720);
        let mut ui = Ui {
            b: &mut b,
            nodes: Vec::new(),
            s,
            th: LIGHT,
            id: 0,
        };
        cells(&mut ui, win, 12, 25);
        let nodes = std::mem::take(&mut ui.nodes);
        let h = layout(&nodes, win, &mons, Filter::all(), hints::Scheme::Numbers);
        b.annotate(&tags_shape(&h), Color::Accent, &mons, 1e4);
        out_shot(
            dir,
            format!("cells-{}", h.tags().len()),
            b,
            vec![Rect::from_xywh(20, 60, 500, 300)],
            &mut out,
        )?;
    }
    for (th, dpi) in [(LIGHT, 96), (DARK, 96)] {
        let s = dpi as f64 / 96.0;
        let full = Rect::from_xywh(0, 0, 1640, 1100);
        let mons = [mon(full, dpi)];
        let mut b = Board::new(full, th.desk, accent);
        let win = Rect::from_xywh(20, 20, 1600, 1060);
        let mut ui = Ui {
            b: &mut b,
            nodes: Vec::new(),
            s,
            th,
            id: 0,
        };
        many(&mut ui, win, 500, 20.0);
        let nodes = std::mem::take(&mut ui.nodes);
        let h = layout(&nodes, win, &mons, Filter::all(), hints::Scheme::Numbers);
        b.annotate(&tags_shape(&h), Color::Accent, &mons, 1e4);
        out_shot(
            dir,
            format!("list-{}-{}", h.tags().len(), th.name),
            b,
            vec![Rect::from_xywh(20, 40, 520, 300)],
            &mut out,
        )?;
    }

    // Mixed DPI: one window across a 100% and a 150% monitor.
    {
        let left = Rect::from_xywh(0, 0, 700, 560);
        let right = Rect::from_xywh(700, 0, 1050, 840);
        let mons = [mon(left, 96), mon(right, 144)];
        let full = Rect::from_xywh(0, 0, 1750, 840);
        let mut b = Board::new(full, LIGHT.desk, accent);
        // Below the 100% monitor there is no screen.
        b.paint_box(Rect::from_xywh(0, 560, 700, 280), 0x101010, 0.0);
        let win = Rect::from_xywh(260, 40, 1000, 500);
        let mut ui = Ui {
            b: &mut b,
            nodes: Vec::new(),
            s: 1.0,
            th: LIGHT,
            id: 0,
        };
        explorer(&mut ui, win);
        let nodes = std::mem::take(&mut ui.nodes);
        let h = layout(&nodes, win, &mons, Filter::all(), hints::Scheme::Numbers);
        b.annotate(&tags_shape(&h), Color::Accent, &mons, 1e4);
        b.paint_box(Rect::from_xywh(699, 0, 2, 840), 0xFF00FF, 0.0);
        out_shot(dir, "mixed-dpi".into(), b, vec![Rect::from_xywh(560, 40, 400, 260)], &mut out)?;
    }

    // The grid over a canvas: the whole window, then after "3 5".
    for (th, steps) in [(LIGHT, &[][..]), (LIGHT, &[3u8, 5][..]), (DARK, &[7u8][..])] {
        let (dpi, s) = (144, 1.5);
        let px = |v: f64| (v * s).round() as i32;
        let full = Rect::from_xywh(0, 0, px(940.0), px(560.0));
        let mons = [mon(full, dpi)];
        let mut b = Board::new(full, th.desk, accent);
        let win = Rect::from_xywh(px(20.0), px(20.0), px(900.0), px(520.0));
        let mut ui = Ui {
            b: &mut b,
            nodes: Vec::new(),
            s,
            th,
            id: 0,
        };
        web(&mut ui, win);
        let client = Rect {
            top: win.top + px(32.0),
            ..win
        };
        let mut g = Grid::new(to_h(client), s as f32);
        let _ = g.choose(steps);
        let mut area = to_o(g.region());
        if steps.is_empty() {
            b.annotate(&Shape::Grid { area, depth: 0 }, Color::Accent, &mons, 1e4);
        } else {
            // Show the narrowed grid, with the pointer where "click" would aim.
            area = to_o(g.region());
            b.annotate(
                &Shape::Grid {
                    area,
                    depth: steps.len() as u8,
                },
                Color::Accent,
                &mons,
                1e4,
            );
            let p = g.point();
            b.pointer(p.x, p.y, None, s as f32);
        }
        let tag: String = if steps.is_empty() {
            "window".into()
        } else {
            steps.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("-")
        };
        out_shot(dir, format!("grid-{tag}-{}", th.name), b, vec![], &mut out)?;
    }
    Ok(out)
}

fn out_shot(dir: &Path, name: String, board: Board, zooms: Vec<Rect>, out: &mut Vec<PathBuf>) -> Result<(), String> {
    write(dir, &Shot { name, board, zooms }, out)
}

// ---------------------------------------------------------------- benchmark

/// `n` controls in a realistic mix on a 2560 x 1440 window at 150%: a toolbar, a sidebar of rows, a
/// grid of buttons and fields.
fn bench_nodes(n: usize) -> (Vec<HintNode>, Rect) {
    let win = Rect::from_xywh(0, 0, 2560, 1400);
    let mut nodes = vec![HintNode::new(vec![1], role::WINDOW, to_h(win))];
    let mut id = 1;
    let mut push = |nodes: &mut Vec<HintNode>, ct: i32, r: Rect, parent: usize| {
        id += 1;
        let mut nd = HintNode::new(vec![9, id], ct, to_h(r)).named("Item name").child_of(parent);
        nd.patterns.invoke = true;
        nodes.push(nd);
        nodes.len() - 1
    };
    let bar = push(&mut nodes, role::TOOLBAR, Rect::from_xywh(0, 48, 2560, 54), 0);
    nodes[bar].patterns.invoke = false;
    let tools = (n / 10).clamp(5, 60);
    for i in 0..tools as i32 {
        push(&mut nodes, role::BUTTON, Rect::from_xywh(12 + i * 40, 54, 36, 36), bar);
    }
    let rest = n - tools;
    let side = rest / 3;
    for i in 0..side as i32 {
        let row_h = (1280 / side.max(1) as i32).clamp(20, 45);
        push(&mut nodes, role::LISTITEM, Rect::from_xywh(0, 110 + i * row_h, 360, row_h), 0);
    }
    let grid = rest - side;
    let cols = 10;
    let rows = grid.div_ceil(cols) as i32;
    let ch = (1270 / rows.max(1)).clamp(22, 60);
    for i in 0..grid as i32 {
        let (c, r) = (i % cols as i32, i / cols as i32);
        let ct = if i % 4 == 0 { role::EDIT } else { role::BUTTON };
        let k = push(&mut nodes, ct, Rect::from_xywh(400 + c * 214, 110 + r * ch, 200, ch - 4), 0);
        nodes[k].focusable = ct == role::EDIT;
    }
    (nodes, win)
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// Time laying out and drawing 50, 200 and 500 tags. With `--screen`, also show each set briefly on
/// a secondary monitor (left edge at x >= 2560) and read the overlay's own first frame time and memory.
pub fn bench(screen: bool) -> Result<(), String> {
    let accent = OverlayOptions::default().accent;
    let mons = [mon(Rect::from_xywh(0, 0, 2560, 1440), 144)];
    println!("tags  layout_ms(first/median)  draw_cold_ms  draw_warm_ms(build+layout+render)  windows  pixels  memory_kb");
    for n in [50usize, 200, 500] {
        let (nodes, win) = bench_nodes(n);
        let t0 = Instant::now();
        let h = layout(&nodes, win, &mons, Filter::all(), hints::Scheme::Numbers);
        let first = t0.elapsed().as_secs_f64() * 1000.0;
        let mut runs = Vec::new();
        for _ in 0..15 {
            let t = Instant::now();
            let h2 = layout(&nodes, win, &mons, Filter::all(), hints::Scheme::Numbers);
            runs.push(t.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(h2);
        }
        let shape = tags_shape(&h);
        let cold = preview::frame_cost(&shape, &mons, accent);
        let mut warm = Vec::new();
        let mut last = cold;
        for _ in 0..10 {
            last = preview::frame_cost(&shape, &mons, accent);
            warm.push((last.build_us + last.layout_us + last.render_us) as f64 / 1000.0);
        }
        let ms = |c: &preview::FrameCost| (c.build_us + c.layout_us + c.render_us) as f64 / 1000.0;
        println!(
            "{:>4}  {:>7.2} / {:>5.2}           {:>8.2}      {:>8.2} ({:.2}+{:.2}+{:.2})          {:>3}  {:>7}  {:>6}",
            h.tags().len(),
            first,
            median(runs),
            ms(&cold),
            median(warm),
            last.build_us as f64 / 1000.0,
            last.layout_us as f64 / 1000.0,
            last.render_us as f64 / 1000.0,
            last.windows,
            last.pixels,
            last.pixels * 4 / 1024,
        );
    }
    if screen {
        on_screen()?;
    }
    Ok(())
}

/// Show tag sets on a secondary monitor through the real overlay, then clear and close it.
fn on_screen() -> Result<(), String> {
    let all = diag::monitors();
    let Some(m) = all.iter().find(|m| m.rect.left >= 2560).copied() else {
        return Err("no secondary monitor at x >= 2560; skipped the on-screen run".into());
    };
    let ov = Overlay::start(OverlayOptions {
        park_after_ms: Some(200),
        start_at: Some((m.rect.left + 10, m.rect.top + 10)),
        ..OverlayOptions::default()
    })
    .map_err(|e| e.to_string())?;
    println!(
        "on screen: monitor at ({}, {}) {}x{} dpi {}",
        m.rect.left,
        m.rect.top,
        m.rect.width(),
        m.rect.height(),
        m.dpi
    );
    // first_frame: from the call until the first frame is on screen, which includes waiting for the
    // overlay thread's next frame. draw: building, drawing and presenting that frame.
    println!("shape        first_frame_ms  draw_ms  windows  memory_delta_kb");
    let base = diag::process_memory().map_or(0, |m| m.1);
    let wait_first = |id: u64| -> Result<skyclimb_overlay::AnnotInfo, String> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let l = ov.list().map_err(|e| e.to_string())?;
            if let Some(a) = l.iter().find(|a| a.id == id && a.first_frame_us.is_some()) {
                return Ok(a.clone());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Err("never reached the screen".into())
    };
    // Baseline: one ordinary label, twice (new windows, then reused ones).
    for round in ["cold", "warm"] {
        let (x, y) = (m.rect.left + 300, m.rect.top + 300);
        let id = ov
            .annotate(
                Shape::Label {
                    text: "Baseline label".into(),
                    anchor: skyclimb_overlay::Anchor::Point(x, y),
                    placement: skyclimb_overlay::Side::Right,
                },
                AnnotOptions::group("bench-hints"),
            )
            .map_err(|e| e.to_string())?;
        let a = wait_first(id)?;
        println!(
            "label {round}   {:>14.2}  {:>7.2}  {:>7}",
            a.first_frame_us.unwrap_or(0) as f64 / 1000.0,
            a.last_frame_us as f64 / 1000.0,
            a.windows
        );
        ov.clear(skyclimb_overlay::Clear::All).map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_millis(300));
    }
    for n in [50usize, 200, 500] {
        let (nodes, _) = bench_nodes(n);
        // Fit the synthetic window onto the monitor.
        let win = Rect::from_xywh(m.rect.left, m.rect.top, m.rect.width(), m.rect.height());
        let k = (m.rect.width() as f32 / 2560.0).min(m.rect.height() as f32 / 1400.0);
        let moved: Vec<HintNode> = nodes
            .into_iter()
            .map(|mut nd| {
                let r = nd.rect;
                let f = |v: i32| (v as f32 * k).round() as i32;
                nd.rect = hints::Rect::new(
                    m.rect.left + f(r.left),
                    m.rect.top + f(r.top),
                    m.rect.left + f(r.right),
                    m.rect.top + f(r.bottom),
                );
                nd
            })
            .collect();
        let mons = [mon(m.rect, m.dpi)];
        let h = layout(&moved, win, &mons, Filter::all(), hints::Scheme::Numbers);
        let before = diag::process_memory().map_or(0, |m| m.1);
        let id = ov
            .hints(HintTag::from_hints(h.tags()), AnnotOptions::group("bench-hints"))
            .map_err(|e| e.to_string())?;
        let a = wait_first(id)?;
        std::thread::sleep(Duration::from_millis(400));
        let after = diag::process_memory().map_or(0, |m| m.1);
        println!(
            "{:>4} tags    {:>14.2}  {:>7.2}  {:>7}  {:>15}",
            h.tags().len(),
            a.first_frame_us.unwrap_or(0) as f64 / 1000.0,
            a.last_frame_us as f64 / 1000.0,
            a.windows,
            (after as i64 - before as i64) / 1024
        );
        ov.clear(skyclimb_overlay::Clear::All).map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_millis(300));
    }
    let end = diag::process_memory().map_or(0, |m| m.1);
    println!("memory after clearing: {} KB above the start", (end as i64 - base as i64) / 1024);
    ov.shutdown();
    Ok(())
}
