//! Close-up pictures of overlay text: a label, a badge, a hint tag and the pointer's label, over a
//! light and a dark window at 100% and 150%, each cropped and enlarged 4x (nearest neighbour) so
//! edges, halos and fringes are visible. Nothing is shown on screen.

use std::path::{Path, PathBuf};

use skyclimb_overlay::preview::{self, Board};
use skyclimb_overlay::{Anchor, Color, Corner, HintTag, OverlayOptions, Rect, Shape, Side, diag};

const ZOOM: usize = 4;

/// `{"cmd":"font","family":"Segoe UI"}` sets the overlay text family (`null` or "" for the default).
/// `None` when the line is some other command.
pub fn command(line: &str) -> Option<serde_json::Value> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v.get("cmd")?.as_str()? != "font" {
        return None;
    }
    skyclimb_overlay::set_font_family(v.get("family").and_then(serde_json::Value::as_str));
    Some(serde_json::json!({"cmd": "font", "ok": true, "family": skyclimb_overlay::font_family()}))
}

struct Crop {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
}

fn crop(b: &Board, r: Rect) -> Crop {
    let (bw, bh) = (b.width() as i32, b.height() as i32);
    let (l, t) = (r.left.clamp(0, bw), r.top.clamp(0, bh));
    let (rr, bb) = (r.right.clamp(0, bw), r.bottom.clamp(0, bh));
    let (w, h) = ((rr - l).max(1) as usize, (bb - t).max(1) as usize);
    let src = b.bytes();
    let mut rgb = Vec::with_capacity(w * h * ZOOM * ZOOM * 3);
    for y in 0..h * ZOOM {
        for x in 0..w * ZOOM {
            let k = (((t as usize + y / ZOOM) * bw as usize) + l as usize + x / ZOOM) * 3;
            rgb.extend_from_slice(&src[k..k + 3]);
        }
    }
    Crop {
        w: w * ZOOM,
        h: h * ZOOM,
        rgb,
    }
}

fn union(rs: &[Rect]) -> Option<Rect> {
    rs.iter().copied().reduce(|a, b| Rect {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    })
}

fn grow(r: Rect, d: i32) -> Rect {
    Rect {
        left: r.left - d,
        top: r.top - d,
        right: r.right + d,
        bottom: r.bottom + d,
    }
}

/// Stack crops top to bottom on a mid grey sheet.
fn sheet(crops: &[Crop]) -> (usize, usize, Vec<u8>) {
    let gap = 16;
    let w = crops.iter().map(|c| c.w).max().unwrap_or(1) + 2 * gap;
    let h = crops.iter().map(|c| c.h + gap).sum::<usize>() + gap;
    let mut px = vec![0x80u8; w * h * 3];
    let mut y0 = gap;
    for c in crops {
        for y in 0..c.h {
            let d = ((y0 + y) * w + gap) * 3;
            px[d..d + c.w * 3].copy_from_slice(&c.rgb[y * c.w * 3..(y + 1) * c.w * 3]);
        }
        y0 += c.h + gap;
    }
    (w, h, px)
}

/// Write `text-{light,dark}-{100,150}.png` sheets into `dir`.
pub fn shots(dir: &Path) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let accent = OverlayOptions::default().accent;
    let mut out = Vec::new();
    for (theme, bg, panel, ink) in [
        ("light", 0xF3F3F3u32, 0xFFFFFFu32, 0x1B1B1Bu32),
        ("dark", 0x202020, 0x2B2B2B, 0xF2F2F2),
    ] {
        for dpi in [96u32, 144] {
            let s = dpi as f32 / 96.0;
            let px = |v: f32| (v * s).round() as i32;
            let area = Rect::from_xywh(0, 0, px(520.0), px(300.0));
            let mons = [diag::MonitorInfo {
                rect: area,
                work: area,
                dpi,
                primary: true,
            }];
            let mut crops = Vec::new();

            // A label pointing at a control, over an app surface with its own text.
            let mut b = Board::new(area, bg, accent);
            let ctl = Rect::from_xywh(px(20.0), px(40.0), px(120.0), px(32.0));
            b.paint_box(ctl, panel, 4.0 * s);
            b.paint_text("Save as", ctl.left + px(12.0), ctl.top + px(7.0), 13.0 * s, ink, false);
            let w = b.annotate(
                &Shape::Label {
                    text: "Save a copy here".into(),
                    anchor: Anchor::Rect(ctl),
                    placement: Side::Right,
                },
                Color::Accent,
                &mons,
                1e4,
            );
            let r = union(&w).map(|u| grow(u, px(2.0))).unwrap_or(area);
            crops.push(crop(&b, Rect { left: ctl.left, ..r }));

            // A step badge on a control.
            let mut b = Board::new(area, bg, accent);
            let ctl = Rect::from_xywh(px(40.0), px(40.0), px(90.0), px(30.0));
            b.paint_box(ctl, panel, 4.0 * s);
            let w = b.annotate(
                &Shape::Badge {
                    n: 3,
                    rect: ctl,
                    corner: Corner::TopLeft,
                },
                Color::Accent,
                &mons,
                1e4,
            );
            let r = union(&w).map(|u| grow(u, px(4.0))).unwrap_or(area);
            crops.push(crop(&b, r));

            // Hint tags, one lit.
            let mut b = Board::new(area, bg, accent);
            let mut tags = Vec::new();
            for (i, text) in ["7", "27", "143"].into_iter().enumerate() {
                let ctl = Rect::from_xywh(px(30.0 + 70.0 * i as f32), px(40.0), px(56.0), px(30.0));
                b.paint_box(ctl, panel, 4.0 * s);
                let tw = px(if text.len() == 1 { 16.0 } else { 7.0 * text.len() as f32 + 8.0 });
                tags.push(HintTag {
                    text: text.into(),
                    rect: Rect::from_xywh(ctl.left - tw / 2, ctl.top - px(8.0), tw, px(16.0)),
                    target: ctl,
                    lit: i == 1,
                });
            }
            let w = b.annotate(&Shape::Hints { tags }, Color::Accent, &mons, 1e4);
            let r = union(&w).map(|u| grow(u, px(4.0))).unwrap_or(area);
            crops.push(crop(&b, r));

            // The pointer with its label.
            let mut b = Board::new(area, bg, accent);
            b.pointer(px(40.0), px(30.0), Some("Clicking Save"), s);
            crops.push(crop(&b, Rect::from_xywh(px(34.0), px(24.0), px(170.0), px(56.0))));

            let (w, h, rgb) = sheet(&crops);
            let p = dir.join(format!("text-{theme}-{}.png", dpi * 100 / 96));
            preview::write_png(&p, w, h, &rgb).map_err(|e| format!("{}: {e}", p.display()))?;
            out.push(p);
        }
    }
    Ok(out)
}
