//! Synthetic frame sequences, drawn with GDI into memory bitmaps (nothing is read from the
//! screen): an app-like window with text, fields, checkboxes, buttons and icon-only controls;
//! typing; scrolling; a checkbox toggle; a game canvas with moving sprites and a HUD. Each step
//! comes with the dirty and move rects DXGI would report, and with the drawn words as ground truth.

use std::collections::HashMap;

use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC, DeleteObject, Ellipse, FillRect, GdiFlush,
    GetTextExtentPoint32W, HBITMAP, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, PS_SOLID, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
    TextOutW,
};

use crate::frame::{Frame, Move, Update, pack};
use crate::geom::Rect;
use crate::ocr::Word;

/// A GDI memory bitmap to draw on.
pub struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    pub w: i32,
    pub h: i32,
    fonts: HashMap<(i32, bool), HFONT>,
    pub words: Vec<Word>,
    line: u32,
}

fn cref(p: u32) -> COLORREF {
    let (r, g, b) = ((p >> 16) & 255, (p >> 8) & 255, p & 255);
    COLORREF(r | g << 8 | b << 16)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Canvas {
        // SAFETY: a memory DC with a top-down 32-bit DIB section, freed in Drop.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).expect("CreateDIBSection");
            let old = SelectObject(dc, bmp.into());
            SetBkMode(dc, TRANSPARENT);
            Canvas {
                dc,
                bmp,
                old,
                bits: bits.cast(),
                w,
                h,
                fonts: HashMap::new(),
                words: Vec::new(),
                line: 0,
            }
        }
    }

    pub fn fill(&mut self, r: Rect, c: u32) {
        // SAFETY: GDI calls on our own DC.
        unsafe {
            let br = CreateSolidBrush(cref(c));
            FillRect(
                self.dc,
                &RECT {
                    left: r.x,
                    top: r.y,
                    right: r.right(),
                    bottom: r.bottom(),
                },
                br,
            );
            let _ = DeleteObject(br.into());
        }
    }

    /// A 1 px outlined box with a fill.
    pub fn boxed(&mut self, r: Rect, border: u32, inside: u32) {
        self.fill(r, border);
        self.fill(r.inflate(-1, -1), inside);
    }

    pub fn ellipse(&mut self, r: Rect, c: u32) {
        // SAFETY: GDI calls on our own DC.
        unsafe {
            let br = CreateSolidBrush(cref(c));
            let pen = CreatePen(PS_SOLID, 1, cref(c));
            let ob = SelectObject(self.dc, br.into());
            let op = SelectObject(self.dc, pen.into());
            let _ = Ellipse(self.dc, r.x, r.y, r.right(), r.bottom());
            SelectObject(self.dc, ob);
            SelectObject(self.dc, op);
            let _ = DeleteObject(br.into());
            let _ = DeleteObject(pen.into());
        }
    }

    fn font(&mut self, px: i32, bold: bool) -> HFONT {
        *self.fonts.entry((px, bold)).or_insert_with(|| {
            // SAFETY: font created here and deleted in Drop.
            unsafe {
                CreateFontW(
                    -px,
                    0,
                    0,
                    0,
                    if bold { 700 } else { 400 },
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    0,
                    windows::core::w!("Segoe UI"),
                )
            }
        })
    }

    /// Width of `s` in this font.
    pub fn measure(&mut self, s: &str, px: i32, bold: bool) -> i32 {
        let f = self.font(px, bold);
        // SAFETY: GDI calls on our own DC.
        unsafe {
            let old = SelectObject(self.dc, f.into());
            let mut sz = SIZE::default();
            let _ = GetTextExtentPoint32W(self.dc, &wide(s), &mut sz);
            SelectObject(self.dc, old);
            sz.cx
        }
    }

    /// Draws text with its top-left at x, y and records each word's box. Returns the text's box.
    pub fn text(&mut self, x: i32, y: i32, s: &str, px: i32, c: u32, bold: bool) -> Rect {
        let f = self.font(px, bold);
        // SAFETY: GDI calls on our own DC.
        unsafe {
            let old = SelectObject(self.dc, f.into());
            SetTextColor(self.dc, cref(c));
            let _ = TextOutW(self.dc, x, y, &wide(s));
            SelectObject(self.dc, old);
        }
        let h = px * 4 / 3;
        let mut off = 0;
        for (i, wd) in s.split(' ').enumerate() {
            let prefix: String = s.split(' ').take(i).collect::<Vec<_>>().join(" ");
            if i > 0 {
                off = self.measure(&format!("{prefix} "), px, bold);
            }
            let ww = self.measure(wd, px, bold);
            if !wd.is_empty() {
                self.words.push(Word {
                    text: wd.to_string(),
                    rect: Rect::new(x + off, y, ww, h),
                    line: self.line,
                });
            }
        }
        self.line += 1;
        Rect::new(x, y, self.measure(s, px, bold), h)
    }

    pub fn frame(&self) -> Frame {
        // SAFETY: GdiFlush finishes drawing; the DIB holds w*h pixels.
        unsafe {
            let _ = GdiFlush();
            let s = std::slice::from_raw_parts(self.bits, (self.w * self.h) as usize);
            Frame {
                w: self.w,
                h: self.h,
                px: s.iter().map(|p| p | 0xff00_0000).collect(),
            }
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: objects created in `new` and `font`.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            for f in self.fonts.values() {
                let _ = DeleteObject((*f).into());
            }
            let _ = DeleteDC(self.dc);
        }
    }
}

/// One step of a sequence.
pub struct Step {
    pub frame: Frame,
    pub update: Update,
    pub words: Vec<Word>,
}

pub const W: i32 = 1920;
pub const H: i32 = 1080;
const ROW: i32 = 36;
const TABLE: Rect = Rect::new(260, 176, 990, 684);
pub const FIELD: Rect = Rect::new(1400, 196, 380, 32);
pub const CHECK: Rect = Rect::new(1310, 252, 18, 18);

const FILES: &[(&str, &str, &str)] = &[
    ("Invoice March 2026.pdf", "1 Dec 2026", "876 KB"),
    ("Budget forecast.xlsx", "28 Nov 2026", "1.2 MB"),
    ("Team photo.jpg", "27 Nov 2026", "3.4 MB"),
    ("Meeting notes.docx", "25 Nov 2026", "48 KB"),
    ("Roadmap Q1.pptx", "24 Nov 2026", "5.1 MB"),
    ("Contract draft v3.docx", "22 Nov 2026", "112 KB"),
    ("Expenses October.csv", "20 Nov 2026", "19 KB"),
    ("Logo final.png", "18 Nov 2026", "640 KB"),
    ("Interview questions.txt", "17 Nov 2026", "6 KB"),
    ("Travel plan.pdf", "15 Nov 2026", "210 KB"),
    ("Survey results.xlsx", "14 Nov 2026", "820 KB"),
    ("Office floor plan.pdf", "12 Nov 2026", "2.2 MB"),
    ("Release checklist.md", "11 Nov 2026", "9 KB"),
    ("Partner list.csv", "10 Nov 2026", "31 KB"),
    ("Brand guide.pdf", "8 Nov 2026", "7.8 MB"),
    ("Onboarding.docx", "6 Nov 2026", "77 KB"),
    ("Server costs.xlsx", "5 Nov 2026", "64 KB"),
    ("Holiday rota.xlsx", "3 Nov 2026", "22 KB"),
    ("Product photos.zip", "2 Nov 2026", "48 MB"),
    ("Press release.docx", "1 Nov 2026", "55 KB"),
    ("Quarterly report.pdf", "30 Oct 2026", "3.9 MB"),
    ("Training video.mp4", "29 Oct 2026", "310 MB"),
    ("Feedback summary.txt", "28 Oct 2026", "12 KB"),
    ("Vendor quotes.pdf", "27 Oct 2026", "1.1 MB"),
    ("Sales pipeline.xlsx", "26 Oct 2026", "402 KB"),
];

/// State of the app window.
#[derive(Clone, Debug)]
pub struct App {
    pub location: String,
    pub caret: bool,
    pub allow_editing: bool,
    pub first_row: usize,
}

impl Default for App {
    fn default() -> Self {
        App {
            location: "Mumbai office".into(),
            caret: true,
            allow_editing: true,
            first_row: 0,
        }
    }
}

const BG: u32 = pack(250, 250, 250);
const INK: u32 = pack(32, 32, 32);
const MUTED: u32 = pack(96, 96, 96);
const BLUE: u32 = pack(0, 95, 184);

/// Draws the app window.
pub fn app(s: &App) -> (Frame, Vec<Word>) {
    let mut c = Canvas::new(W, H);
    c.fill(Rect::new(0, 0, W, H), BG);
    // Title and menu.
    c.fill(Rect::new(0, 0, W, 40), pack(238, 238, 238));
    c.text(16, 10, "Contoso Files - Shared Documents", 15, INK, false);
    for (i, m) in ["File", "Edit", "View", "Tools", "Help"].iter().enumerate() {
        c.text(16 + i as i32 * 64, 50, m, 15, INK, false);
    }
    c.fill(Rect::new(0, 80, W, 1), pack(220, 220, 220));
    // Toolbar: icon-only controls, then a search field.
    let icons = [
        pack(40, 120, 200),
        pack(40, 120, 200),
        pack(30, 150, 80),
        pack(200, 50, 50),
        pack(120, 80, 180),
    ];
    for (i, col) in icons.iter().enumerate() {
        let x = 16 + i as i32 * 40;
        match i {
            0 | 1 => {
                // Arrows: a triangle-ish shape from stacked bars.
                for k in 0..9 {
                    let w = if i == 0 { 2 + k * 2 } else { 18 - k * 2 };
                    c.fill(Rect::new(x + if i == 0 { 18 - w } else { 0 }, 92 + k * 2, w, 2), *col);
                }
            }
            2 => c.ellipse(Rect::new(x, 91, 20, 20), *col),
            _ => c.fill(Rect::new(x + 2, 93, 16, 16), *col),
        }
    }
    c.boxed(Rect::new(300, 88, 300, 28), pack(140, 140, 140), pack(255, 255, 255));
    c.text(310, 93, "Search files", 14, MUTED, false);
    c.fill(Rect::new(0, 124, W, 1), pack(220, 220, 220));
    // Sidebar.
    for (i, item) in ["Home", "Recent", "Shared", "Documents", "Pictures", "Downloads"]
        .iter()
        .enumerate()
    {
        let y = 140 + i as i32 * 36;
        c.fill(Rect::new(16, y + 2, 18, 18), pack(90, 140, 200));
        c.text(46, y, item, 15, INK, false);
    }
    c.fill(Rect::new(244, 124, 1, 930), pack(220, 220, 220));
    // Table: header, then rows from `first_row`.
    c.text(272, 146, "Name", 14, MUTED, true);
    c.text(780, 146, "Modified", 14, MUTED, true);
    c.text(1100, 146, "Size", 14, MUTED, true);
    c.fill(Rect::new(TABLE.x, TABLE.y - 2, TABLE.w, 1), pack(210, 210, 210));
    let rows = (TABLE.h / ROW) as usize;
    for k in 0..rows {
        let i = s.first_row + k;
        let Some((n, d, z)) = FILES.get(i % FILES.len()) else { continue };
        let y = TABLE.y + k as i32 * ROW;
        let name = if i >= FILES.len() {
            format!("{} ({})", n, i / FILES.len() + 1)
        } else {
            n.to_string()
        };
        c.text(272, y + 9, &name, 15, INK, false);
        c.text(780, y + 9, d, 15, MUTED, false);
        c.text(1100, y + 9, z, 15, MUTED, false);
    }
    c.fill(Rect::new(1270, 124, 1, 930), pack(220, 220, 220));
    // Share panel.
    c.text(1300, 146, "Share settings", 18, INK, true);
    c.text(1300, 202, "Location", 15, INK, false);
    c.boxed(FIELD, pack(130, 130, 130), pack(255, 255, 255));
    let t = c.text(FIELD.x + 8, FIELD.y + 6, &s.location, 15, INK, false);
    if s.caret {
        c.fill(Rect::new(t.right() + 1, FIELD.y + 6, 1, 20), INK);
    }
    c.boxed(CHECK, pack(80, 80, 80), pack(255, 255, 255));
    if s.allow_editing {
        c.fill(CHECK.inflate(-4, -4), BLUE);
    }
    c.text(1338, 250, "Allow editing", 15, INK, false);
    c.boxed(Rect::new(1310, 292, 18, 18), pack(80, 80, 80), pack(255, 255, 255));
    c.text(1338, 290, "Notify by email", 15, INK, false);
    c.text(1300, 340, "People with the link can view and comment.", 14, MUTED, false);
    for (i, (label, primary)) in [("Copy link", false), ("Share", true), ("Cancel", false)].iter().enumerate() {
        let x = 1300 + i as i32 * 130;
        let r = Rect::new(x, 520, 110, 34);
        if *primary {
            c.fill(r, BLUE);
        } else {
            c.boxed(r, pack(140, 140, 140), pack(245, 245, 245));
        }
        let tw = c.measure(label, 15, false);
        c.text(
            x + (110 - tw) / 2,
            527,
            label,
            15,
            if *primary { pack(255, 255, 255) } else { INK },
            false,
        );
    }
    // Status bar, 12 px text.
    c.fill(Rect::new(0, H - 28, W, 28), pack(238, 238, 238));
    c.text(12, H - 23, "19 items | 3 selected | Synced 2 minutes ago", 12, MUTED, false);
    let words = std::mem::take(&mut c.words);
    (c.frame(), words)
}

/// Typing `extra` into the Location field, one character per step.
pub fn typing(extra: &str) -> Vec<Step> {
    let mut s = App::default();
    let mut out = Vec::new();
    let (f0, w0) = app(&s);
    out.push(Step {
        frame: f0,
        update: Update::default(),
        words: w0,
    });
    let mut c = Canvas::new(8, 8);
    for ch in extra.chars() {
        let before = c.measure(&s.location, 15, false);
        s.location.push(ch);
        let after = c.measure(&s.location, 15, false);
        let (f, w) = app(&s);
        // The new glyph and both caret positions.
        let x0 = FIELD.x + 8 + before - 2;
        let x1 = FIELD.x + 8 + after + 3;
        out.push(Step {
            frame: f,
            update: Update {
                moves: Vec::new(),
                dirty: vec![Rect::ltrb(x0, FIELD.y + 4, x1, FIELD.y + 28)],
            },
            words: w,
        });
    }
    out
}

/// Scrolling the table one row per step.
pub fn scrolling(steps: usize) -> Vec<Step> {
    let mut s = App::default();
    let mut out = Vec::new();
    let (f0, w0) = app(&s);
    out.push(Step {
        frame: f0,
        update: Update::default(),
        words: w0,
    });
    for _ in 0..steps {
        s.first_row += 1;
        let (f, w) = app(&s);
        out.push(Step {
            frame: f,
            update: Update {
                moves: vec![Move {
                    src: Rect::new(TABLE.x, TABLE.y + ROW, TABLE.w, TABLE.h - ROW),
                    dx: 0,
                    dy: -ROW,
                }],
                dirty: vec![Rect::new(TABLE.x, TABLE.bottom() - ROW, TABLE.w, ROW)],
            },
            words: w,
        });
    }
    out
}

/// Toggling the "Allow editing" checkbox.
pub fn toggle() -> Vec<Step> {
    let mut s = App::default();
    let (f0, w0) = app(&s);
    s.allow_editing = false;
    let (f1, w1) = app(&s);
    vec![
        Step {
            frame: f0,
            update: Update::default(),
            words: w0,
        },
        Step {
            frame: f1,
            update: Update {
                moves: Vec::new(),
                dirty: vec![CHECK.inflate(-2, -2)],
            },
            words: w1,
        },
    ]
}

pub const GAME_CANVAS: Rect = Rect::new(160, 100, 1600, 900);
const SKY: u32 = pack(120, 190, 250);

#[derive(Clone, Debug, PartialEq)]
pub struct Sprite {
    pub name: &'static str,
    pub rect: Rect,
    pub colour: u32,
    pub round: bool,
}

/// The game world at frame `t`: sprites and the score.
pub fn game_state(t: i32) -> (Vec<Sprite>, i32) {
    let c = GAME_CANVAS;
    let ground = c.bottom() - 80;
    let mut v = Vec::new();
    let jump = ((t % 20) - 10).abs() * 6 - 60;
    v.push(Sprite {
        name: "player",
        rect: Rect::new(c.x + 200 + t * 12, ground - 65 + jump.min(0), 41, 65),
        colour: pack(220, 40, 40),
        round: false,
    });
    v.push(Sprite {
        name: "enemy1",
        rect: Rect::new(c.x + 500 + t * 18, ground - 32, 48, 32),
        colour: pack(140, 60, 200),
        round: false,
    });
    v.push(Sprite {
        name: "enemy2",
        rect: Rect::new(c.x + 1400 - t * 13, ground - 32, 48, 32),
        colour: pack(140, 60, 200),
        round: false,
    });
    for (i, cx) in [300, 820, 1340].iter().enumerate() {
        v.push(Sprite {
            name: "cloud",
            rect: Rect::new(c.x + cx + t + i as i32 * 7, c.y + 90 + i as i32 * 40, 141, 51),
            colour: pack(250, 250, 250),
            round: true,
        });
    }
    for (i, cx) in [280, 560, 840, 1120, 1400].iter().enumerate() {
        let bob = if i < 2 { ((t + i as i32 * 3) % 6 - 3).abs() } else { 0 };
        v.push(Sprite {
            name: "coin",
            rect: Rect::new(c.x + cx, c.y + 360 + bob + (i as i32 % 2) * 30, 29, 29),
            colour: pack(240, 205, 40),
            round: true,
        });
    }
    for (i, (x, y, w)) in [(290, 637, 300), (830, 532, 261), (1290, 432, 281)].iter().enumerate() {
        let _ = i;
        v.push(Sprite {
            name: "platform",
            rect: Rect::new(c.x + x, c.y + y, *w, 25),
            colour: pack(140, 90, 40),
            round: false,
        });
    }
    (v, 220 + (t / 5) * 10)
}

/// Draws the game page at frame `t`.
pub fn game(t: i32) -> (Frame, Vec<Word>, Vec<Sprite>) {
    let mut c = Canvas::new(W, H);
    c.fill(Rect::new(0, 0, W, H), pack(245, 245, 245));
    c.text(16, 12, "Coin Run - Play online", 15, INK, false);
    c.boxed(Rect::new(140, 46, 960, 30), pack(150, 150, 150), pack(255, 255, 255));
    c.text(150, 51, "games.example.com/coin-run", 15, INK, false);
    let g = GAME_CANVAS;
    c.fill(g, SKY);
    c.fill(Rect::new(g.x, g.bottom() - 80, g.w, 80), pack(90, 160, 60));
    let (sprites, score) = game_state(t);
    for s in &sprites {
        if s.round {
            c.ellipse(s.rect, s.colour);
        } else {
            c.fill(s.rect, s.colour);
        }
    }
    c.text(g.x + 40, g.y + 24, &format!("SCORE {score}"), 24, pack(20, 20, 60), true);
    c.text(g.x + 720, g.y + 24, "LEVEL 2", 24, pack(20, 20, 60), true);
    c.text(g.x + 1400, g.y + 24, "LIVES 3", 24, pack(20, 20, 60), true);
    let words = std::mem::take(&mut c.words);
    (c.frame(), words, sprites)
}

/// Game frames 0..=steps with per-sprite dirty rects (old box joined with new box).
pub fn gaming(steps: i32) -> Vec<(Step, Vec<Sprite>)> {
    let mut out = Vec::new();
    let (f0, w0, s0) = game(0);
    out.push((
        Step {
            frame: f0,
            update: Update::default(),
            words: w0,
        },
        s0,
    ));
    for t in 1..=steps {
        let (f, w, s) = game(t);
        let (prev, prev_score) = game_state(t - 1);
        let (_, score) = game_state(t);
        let mut dirty = Vec::new();
        for (a, b) in prev.iter().zip(&s) {
            if a.rect != b.rect {
                dirty.push(a.rect.union(&b.rect).inflate(1, 1).clip_to(&GAME_CANVAS));
            }
        }
        if score != prev_score {
            dirty.push(Rect::new(GAME_CANVAS.x + 40, GAME_CANVAS.y + 24, 200, 34));
        }
        out.push((
            Step {
                frame: f,
                update: Update { moves: Vec::new(), dirty },
                words: w,
            },
            s,
        ));
    }
    out
}
