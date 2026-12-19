//! Cheap classical detection: connected regions of near-equal colour give boxes (outlined fields,
//! filled buttons, checkboxes), separators and small icon-like marks. No model, a few ms per frame
//! region.

use crate::frame::{Frame, dist, luma, rgb};
use crate::geom::{Rect, merge};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Field,
    Button,
    Checkbox,
    Box,
    Separator,
    Icon,
}

impl Kind {
    pub fn role(&self) -> &'static str {
        match self {
            Kind::Field => "field",
            Kind::Button => "button",
            Kind::Checkbox => "checkbox",
            Kind::Box => "box",
            Kind::Separator => "separator",
            Kind::Icon => "icon",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Det {
    pub rect: Rect,
    pub kind: Kind,
    pub checked: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Comp {
    pub key: u32,
    pub count: u32,
    pub rect: Rect,
}

/// Reusable buffers.
#[derive(Default)]
pub struct Scratch {
    labels: Vec<u32>,
    parent: Vec<u32>,
}

#[inline]
fn key(p: u32) -> u32 {
    // 4 bits per channel: anti-aliased edges split off, flat fills stay whole.
    (p >> 4) & 0x000f_0f0f
}

fn find(p: &mut [u32], mut x: u32) -> u32 {
    while p[x as usize] != x {
        let up = p[p[x as usize] as usize];
        p[x as usize] = up;
        x = up;
    }
    x
}

/// Connected regions of equal quantised colour in `r` (4-connected), with at least `min` pixels.
pub fn components(f: &Frame, r: Rect, s: &mut Scratch, min: u32) -> Vec<Comp> {
    let r = r.clip_to(&f.bounds());
    if r.is_empty() {
        return Vec::new();
    }
    let (w, h) = (r.w as usize, r.h as usize);
    s.labels.clear();
    s.labels.resize(w * h, 0);
    s.parent.clear();
    s.parent.push(0);
    for y in 0..h {
        let row = f.row(r.y + y as i32, r.x, r.right());
        for x in 0..w {
            let k = key(row[x]);
            let left = (x > 0 && key(row[x - 1]) == k).then(|| s.labels[y * w + x - 1]);
            let up = (y > 0 && key(f.at(r.x + x as i32, r.y + y as i32 - 1)) == k).then(|| s.labels[(y - 1) * w + x]);
            let l = match (left, up) {
                (Some(a), Some(b)) => {
                    let (ra, rb) = (find(&mut s.parent, a), find(&mut s.parent, b));
                    if ra != rb {
                        let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
                        s.parent[hi as usize] = lo;
                    }
                    ra.min(rb)
                }
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => {
                    let n = s.parent.len() as u32;
                    s.parent.push(n);
                    n
                }
            };
            s.labels[y * w + x] = l;
        }
    }
    let n = s.parent.len();
    // (count, l, t, r, b, key)
    let mut acc: Vec<(u32, i32, i32, i32, i32, u32)> = vec![(0, i32::MAX, i32::MAX, i32::MIN, i32::MIN, 0); n];
    for y in 0..h {
        for x in 0..w {
            let l = find(&mut s.parent, s.labels[y * w + x]) as usize;
            let a = &mut acc[l];
            if a.0 == 0 {
                a.5 = key(f.at(r.x + x as i32, r.y + y as i32));
            }
            a.0 += 1;
            a.1 = a.1.min(x as i32);
            a.2 = a.2.min(y as i32);
            a.3 = a.3.max(x as i32);
            a.4 = a.4.max(y as i32);
        }
    }
    acc.into_iter()
        .filter(|a| a.0 >= min)
        .map(|a| Comp {
            key: a.5,
            count: a.0,
            rect: Rect::ltrb(r.x + a.1, r.y + a.2, r.x + a.3 + 1, r.y + a.4 + 1),
        })
        .collect()
}

/// Share of the bbox border pixels of `c` that have its colour.
fn border_share(f: &Frame, c: &Comp) -> f32 {
    let r = c.rect;
    let mut hit = 0;
    let mut all = 0;
    let mut check = |x: i32, y: i32| {
        all += 1;
        if key(f.at(x, y)) == c.key {
            hit += 1;
        }
    };
    for x in (r.x..r.right()).step_by(2) {
        check(x, r.y);
        check(x, r.bottom() - 1);
    }
    for y in (r.y..r.bottom()).step_by(2) {
        check(r.x, y);
        check(r.right() - 1, y);
    }
    if all == 0 { 0.0 } else { hit as f32 / all as f32 }
}

/// Ink share inside `r` against its own most common colour.
fn ink_share(f: &Frame, r: Rect) -> f32 {
    if r.is_empty() {
        return 0.0;
    }
    let bg = f.border_mode(r);
    let mut n = 0;
    for y in r.y..r.bottom() {
        for &p in f.row(y, r.x, r.right()) {
            if dist(p, bg) > 60 {
                n += 1;
            }
        }
    }
    n as f32 / r.area() as f32
}

fn saturation(p: u32) -> i32 {
    let (r, g, b) = rgb(p);
    r.max(g).max(b) - r.min(g).min(b)
}

/// Boxes, separators and icon-like marks in region `r` of `f`.
pub fn detect(f: &Frame, r: Rect, s: &mut Scratch) -> Vec<Det> {
    let r = r.clip_to(&f.bounds());
    let comps = components(f, r, s, 4);
    let region_area = r.area().max(1);
    let mut out = Vec::new();
    let mut marks: Vec<Rect> = Vec::new();
    for c in &comps {
        let b = c.rect;
        let fill = c.count as f32 / b.area().max(1) as f32;
        let touches = [b.x == r.x, b.y == r.y, b.right() == r.right(), b.bottom() == r.bottom()]
            .iter()
            .filter(|t| **t)
            .count();
        if c.count as i64 > region_area / 3 || touches >= 3 {
            continue; // the background
        }
        // Separators: long thin lines.
        if (b.h <= 2 && b.w >= 80 && fill > 0.9) || (b.w <= 2 && b.h >= 80 && fill > 0.9) {
            out.push(Det {
                rect: b,
                kind: Kind::Separator,
                checked: false,
            });
            continue;
        }
        if b.w >= 10 && b.h >= 10 {
            let perim = 2 * (b.w + b.h) as u32;
            let outlined = c.count <= perim * 3 && c.count >= perim * 7 / 10 && fill < 0.6 && border_share(f, c) > 0.85;
            let filled = fill > 0.6 && b.h <= 80 && b.w <= 600;
            if outlined || filled {
                let square = (b.w - b.h).abs() <= 3 && (10..=26).contains(&b.w);
                let inner = b.inflate(-2, -2);
                let kind = if square && outlined {
                    Kind::Checkbox
                } else if square {
                    // A filled square is an icon (or the mark inside a checkbox).
                    marks.push(b);
                    continue;
                } else if outlined && b.w >= b.h * 3 && (16..=64).contains(&b.h) && luma(f.at(inner.x, inner.y)) > 180 {
                    Kind::Field
                } else if (16..=64).contains(&b.h) && (24..=420).contains(&b.w) {
                    Kind::Button
                } else if b.w > 40 && b.h > 40 {
                    Kind::Box
                } else {
                    marks.push(b);
                    continue;
                };
                let checked = kind == Kind::Checkbox && ink_share(f, inner) > 0.08;
                out.push(Det { rect: b, kind, checked });
                continue;
            }
        }
        // Icon-like marks: small, compact, coloured or dark shapes.
        if (3..=48).contains(&b.w) && (3..=48).contains(&b.h) {
            let p = f.at(b.x + b.w / 2, b.y + b.h / 2);
            if saturation(p) > 40 || fill > 0.35 {
                marks.push(b);
            }
        }
    }
    // A box filling most of a bigger box (its interior, a double border) collapses to the outer one.
    out.sort_by_key(|d| std::cmp::Reverse(d.rect.area()));
    let mut kept: Vec<Det> = Vec::new();
    for d in out {
        if kept
            .iter()
            .any(|k| k.rect.contains(&d.rect) && d.rect.area() * 10 > k.rect.area() * 7)
        {
            continue;
        }
        kept.push(d);
    }
    // Marks next to each other form one icon; icons must be roughly square and small.
    for m in merge(marks, 2) {
        let ratio = m.w as f32 / m.h.max(1) as f32;
        if (10..=56).contains(&m.w) && (10..=56).contains(&m.h) && (0.5..=2.0).contains(&ratio) {
            kept.push(Det {
                rect: m,
                kind: Kind::Icon,
                checked: false,
            });
        }
    }
    // Nothing is reported inside a checkbox (its interior and its check mark).
    let boxes: Vec<Rect> = kept.iter().filter(|d| d.kind == Kind::Checkbox).map(|d| d.rect).collect();
    kept.retain(|d| !boxes.iter().any(|b| *b != d.rect && b.contains(&d.rect)));
    kept.sort_by_key(|d| (d.rect.y, d.rect.x));
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::pack;

    #[test]
    fn finds_field_button_checkbox() {
        let mut f = Frame::new(500, 200, pack(240, 240, 240));
        let field = Rect::new(20, 20, 300, 30);
        f.fill(field, pack(120, 120, 120));
        f.fill(field.inflate(-1, -1), pack(255, 255, 255));
        let button = Rect::new(20, 80, 90, 32);
        f.fill(button, pack(0, 95, 184));
        let cb = Rect::new(20, 140, 18, 18);
        f.fill(cb, pack(60, 60, 60));
        f.fill(cb.inflate(-1, -1), pack(255, 255, 255));
        f.fill(Rect::new(24, 144, 10, 10), pack(0, 95, 184));
        f.fill(Rect::new(0, 190, 500, 1), pack(200, 200, 200));
        let mut s = Scratch::default();
        let d = detect(&f, f.bounds(), &mut s);
        let find = |k: Kind| d.iter().find(|x| x.kind == k).copied();
        assert_eq!(find(Kind::Field).map(|x| x.rect), Some(field), "{d:?}");
        assert_eq!(find(Kind::Button).map(|x| x.rect), Some(button), "{d:?}");
        let c = find(Kind::Checkbox).expect("checkbox");
        assert_eq!(c.rect, cb);
        assert!(c.checked);
    }
}
