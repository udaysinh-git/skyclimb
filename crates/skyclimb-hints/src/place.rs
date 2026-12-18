//! Where each tag goes.
//!
//! The first choice straddles the control's top left corner, mostly outside it (Vimium and Voice Access
//! both pin hints to the start of the control; straddling keeps the tag touching its control while
//! leaving the caption free). When that would cover the control's own caption, another control's
//! caption, another tag, an occluder or the window edge, the tag tries the left side, above, inside the
//! empty right end, and so on, then small nudges, and takes the spot with the lowest cost. Tags never
//! overlap each other unless no spot within reach is free; such tags are marked crowded.
//!
//! Captions are estimated, not measured: centred for buttons and tabs, left aligned (after a glyph
//! for checkboxes and radio buttons) for everything else, about 6.5 logical pixels per character.

use std::collections::HashMap;

use crate::geom::Rect;
use crate::node::role;

/// Tag size, in logical pixels (scaled by the control's monitor DPI).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TagStyle {
    pub height: f32,
    /// Space on each side of the text.
    pub pad_x: f32,
    /// Advance of one digit at the tag font (12.5 px Segoe UI Semibold).
    pub digit_w: f32,
    /// Advance of one capital letter.
    pub letter_w: f32,
    /// Clear space kept between two tags.
    pub gap: f32,
}

impl Default for TagStyle {
    fn default() -> TagStyle {
        TagStyle {
            height: 16.0,
            pad_x: 4.0,
            digit_w: 7.0,
            letter_w: 8.5,
            gap: 2.0,
        }
    }
}

impl TagStyle {
    /// Tag width and height in physical pixels. Never narrower than tall.
    pub fn size(&self, label: &str, scale: f32) -> (i32, i32) {
        let h = (self.height * scale).round() as i32;
        let text: f32 = label
            .chars()
            .map(|c| if c.is_ascii_digit() { self.digit_w } else { self.letter_w })
            .sum();
        let w = ((text + 2.0 * self.pad_x) * scale).round() as i32;
        (w.max(h), h)
    }
}

/// Which spot a tag took.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Spot {
    Corner,
    InsideTopLeft,
    InsideLeft,
    OutsideLeft,
    Above,
    InsideRight,
    OutsideRight,
    Below,
    Center,
    Nudged,
}

/// One control to place a tag for.
#[derive(Debug, Clone, Copy)]
pub struct Item<'a> {
    /// The visible part of the control.
    pub target: Rect,
    pub label: &'a str,
    pub scale: f32,
    pub role: i32,
    pub name: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    pub tag: Rect,
    pub spot: Spot,
    /// No free spot was found: this tag overlaps another.
    pub crowded: bool,
}

/// Where a control's caption (or, unnamed, its icon) probably is.
pub fn label_zone(t: Rect, ct: i32, name: &str, s: f32) -> Rect {
    let chars = name.trim().chars().count();
    let (cx, cy) = t.center();
    if chars == 0 {
        let side = (t.width().min(t.height()) as f32 * 0.7) as i32;
        return Rect::new(cx - side / 2, cy - side / 2, cx - side / 2 + side, cy - side / 2 + side).intersect(&t);
    }
    let h = ((15.0 * s) as i32).min(t.height());
    let (top, bottom) = (cy - h / 2, cy - h / 2 + h);
    let tw = (chars as f32 * 6.5 * s) as i32;
    let pad = ((8.0 * s) as i32).min(t.width() / 4);
    let (l, r) = match ct {
        role::BUTTON | role::TAB | role::SPLITBUTTON | role::HEADERITEM => {
            let w = tw.min((t.width() - 2 * pad).max(0));
            (cx - w / 2, cx - w / 2 + w)
        }
        role::CHECKBOX | role::RADIO => (t.left, t.left + (20.0 * s) as i32 + tw),
        // A link is bare text from its left edge.
        role::LINK => (t.left, t.left + tw),
        // A cell's value may sit at either end (numbers are right-aligned).
        role::DATAITEM => (t.left + pad, t.right - pad),
        _ => (t.left + pad, t.left + pad + tw),
    };
    Rect::new(l, top, r, bottom).intersect(&t)
}

/// A uniform grid of buckets for overlap queries.
struct Buckets {
    cell: i32,
    map: HashMap<(i32, i32), Vec<u32>>,
    rects: Vec<Rect>,
    stamp: Vec<u32>,
    query: u32,
}

impl Buckets {
    fn new(cell: i32) -> Buckets {
        Buckets {
            cell: cell.max(16),
            map: HashMap::new(),
            rects: Vec::new(),
            stamp: Vec::new(),
            query: 0,
        }
    }

    fn span(&self, r: &Rect) -> (i32, i32, i32, i32) {
        let c = self.cell;
        (
            r.left.div_euclid(c),
            r.top.div_euclid(c),
            (r.right - 1).div_euclid(c),
            (r.bottom - 1).div_euclid(c),
        )
    }

    fn insert(&mut self, r: Rect) -> u32 {
        let id = self.rects.len() as u32;
        self.rects.push(r);
        self.stamp.push(0);
        if r.is_empty() {
            return id;
        }
        let (x0, y0, x1, y1) = self.span(&r);
        for y in y0..=y1 {
            for x in x0..=x1 {
                self.map.entry((x, y)).or_default().push(id);
            }
        }
        id
    }

    /// Every stored rect that intersects `r`, once each.
    fn hits(&mut self, r: &Rect, out: &mut Vec<u32>) {
        out.clear();
        if r.is_empty() {
            return;
        }
        self.query = self.query.wrapping_add(1).max(1);
        let (x0, y0, x1, y1) = self.span(r);
        for y in y0..=y1 {
            for x in x0..=x1 {
                if let Some(v) = self.map.get(&(x, y)) {
                    for &id in v {
                        let k = id as usize;
                        if self.stamp[k] != self.query && self.rects[k].intersects(r) {
                            self.stamp[k] = self.query;
                            out.push(id);
                        }
                    }
                }
            }
        }
    }
}

struct Scorer<'a> {
    view: Rect,
    blocked: &'a [Rect],
    tags: Buckets,
    zones: Buckets,
    targets: Buckets,
    scratch: Vec<u32>,
}

impl Scorer<'_> {
    fn cost(&mut self, c: &Rect, k: usize, own_zone: &Rect, own_target: &Rect, gap: i32) -> f32 {
        let a = c.area().max(1) as f32;
        let mut cost = 0.0;
        let grown = c.inflate(gap, gap);
        let mut hits = std::mem::take(&mut self.scratch);
        self.tags.hits(&grown, &mut hits);
        for &h in &hits {
            let o = self.tags.rects[h as usize].intersect(&grown).area() as f32;
            cost += 1000.0 + 100.0 * o / a;
        }
        let inside = c.intersect(&self.view).area() as f32;
        cost += 500.0 * (1.0 - inside / a);
        for b in self.blocked {
            if !b.contains_rect(own_target) {
                cost += 400.0 * c.overlap(b) as f32 / a;
            }
        }
        cost += 60.0 * c.overlap(own_zone) as f32 / a;
        self.zones.hits(c, &mut hits);
        for &h in &hits {
            if h as usize != k {
                cost += 25.0 * self.zones.rects[h as usize].overlap(c) as f32 / a;
            }
        }
        self.targets.hits(c, &mut hits);
        for &h in &hits {
            let t = self.targets.rects[h as usize];
            if h as usize != k && !t.contains_rect(own_target) && !own_target.contains_rect(&t) {
                cost += 6.0 * t.overlap(c) as f32 / a;
            }
        }
        self.scratch = hits;
        cost
    }
}

/// Place one tag per item. `view` is where tags may go (the window on its monitors); `blocked` are rects
/// tags should stay off (occluders, popups) unless their control lies inside one. Results are in item
/// order.
pub fn place(items: &[Item], view: Rect, blocked: &[Rect], style: &TagStyle) -> Vec<Placed> {
    place_with_ink(items, view, blocked, &[], style)
}

/// [`place`], also keeping tags off `ink`: text that is not a control (static text runs around inline
/// links, headings), weighed like another control's caption.
pub fn place_with_ink(items: &[Item], view: Rect, blocked: &[Rect], ink: &[Rect], style: &TagStyle) -> Vec<Placed> {
    let max_scale = items.iter().map(|i| i.scale).fold(1.0f32, f32::max);
    let cell = (48.0 * max_scale) as i32;
    let mut sc = Scorer {
        view,
        blocked,
        tags: Buckets::new(cell),
        zones: Buckets::new(cell),
        targets: Buckets::new(cell * 2),
        scratch: Vec::new(),
    };
    let zones: Vec<Rect> = items.iter().map(|it| label_zone(it.target, it.role, it.name, it.scale)).collect();
    for (it, z) in items.iter().zip(&zones) {
        sc.zones.insert(*z);
        sc.targets.insert(it.target);
    }
    // Indices past the items: never an item's own zone.
    for r in ink {
        if r.intersects(&view) {
            sc.zones.insert(*r);
        }
    }
    // Small controls first: they have the fewest good spots.
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&k| (items[k].target.area(), k));
    let mut out = vec![
        Placed {
            tag: Rect::default(),
            spot: Spot::Center,
            crowded: false,
        };
        items.len()
    ];
    for k in order {
        let it = &items[k];
        let s = it.scale;
        let (w, h) = style.size(it.label, s);
        let gap = (style.gap * s).round().max(1.0) as i32;
        let t = it.target;
        let (_, cy) = t.center();
        let m = (2.0 * s).round() as i32;
        let fits_inside = t.width() >= w + 2 * m && t.height() >= h;
        let big = t.width() >= 3 * w && t.height() >= 2 * h + 2 * m;
        let at = |x: i32, y: i32| Rect::from_xywh(x, y, w, h);
        let mut spots: Vec<(Spot, Rect, f32)> = vec![
            (
                Spot::Corner,
                at(t.left - (w as f32 * 0.55).round() as i32, t.top - (h as f32 * 0.5).round() as i32),
                0.0,
            ),
            (Spot::OutsideLeft, at(t.left - w - gap, cy - h / 2), 5.0),
            (Spot::Above, at(t.left, t.top - h - gap), 6.0),
            // Past the end of a row a tag reads as the next control's, so the left side wins ties.
            (Spot::OutsideRight, at(t.right + gap, cy - h / 2), 12.0),
            (Spot::Below, at(t.left, t.bottom + gap), 9.0),
            (Spot::Center, at(t.center().0 - w / 2, cy - h / 2), 40.0),
        ];
        if fits_inside {
            spots.push((Spot::InsideLeft, at(t.left + m, cy - h / 2), 4.0));
            // Costly: the right end of a row often holds more text (sizes, dates, right-aligned numbers).
            spots.push((Spot::InsideRight, at(t.right - w - m, cy - h / 2), 14.0));
        }
        if big {
            spots.push((Spot::InsideTopLeft, at(t.left + m, t.top + m), 2.0));
        }
        let fits_view = view.width() >= w && view.height() >= h;
        let zone = zones[k];
        let mut best: Option<(f32, Spot, Rect)> = None;
        let consider = |sc: &mut Scorer, spot: Spot, r: Rect, base: f32, best: &mut Option<(f32, Spot, Rect)>| {
            let r = if fits_view { r.clamp_into(&view) } else { r };
            let c = base + sc.cost(&r, k, &zone, &t, gap);
            if best.is_none_or(|b| c < b.0) {
                *best = Some((c, spot, r));
            }
        };
        for (spot, r, base) in &spots {
            consider(&mut sc, *spot, *r, *base, &mut best);
        }
        if best.is_some_and(|b| b.0 >= 1000.0) {
            // Everything near is taken: nudge around the corner spot, a step at a time.
            let anchor = spots[0].1;
            let reach = (2.5 * h as f32) as i32 + w;
            for ring in 1..=3 {
                for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)] {
                    let r = anchor.offset(dx * ring * (w + gap), dy * ring * (h + gap));
                    if r.gap(&t) > reach {
                        continue;
                    }
                    consider(&mut sc, Spot::Nudged, r, 15.0 + 10.0 * ring as f32, &mut best);
                }
            }
        }
        let (cost, spot, r) = best.unwrap_or((0.0, Spot::Corner, spots[0].1));
        sc.tags.insert(r);
        out[k] = Placed {
            tag: r,
            spot,
            crowded: cost >= 1000.0,
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(target: Rect, label: &'static str) -> Item<'static> {
        Item {
            target,
            label,
            scale: 1.0,
            role: role::BUTTON,
            name: "Save",
        }
    }

    #[test]
    fn sizes_scale() {
        let st = TagStyle::default();
        assert_eq!(st.size("7", 1.0), (16, 16));
        assert_eq!(st.size("12", 1.0), (22, 16));
        assert_eq!(st.size("123", 2.0), (58, 32));
        assert_eq!(st.size("AS", 1.0), (25, 16));
    }

    #[test]
    fn a_lone_button_gets_the_corner() {
        let view = Rect::new(0, 0, 800, 600);
        let p = place(&[item(Rect::from_xywh(100, 100, 80, 28), "1")], view, &[], &TagStyle::default());
        assert_eq!(p[0].spot, Spot::Corner);
        assert!(p[0].tag.intersects(&Rect::from_xywh(100, 100, 80, 28)));
        assert!(!p[0].crowded);
    }

    #[test]
    fn edge_controls_keep_their_tag_on_screen() {
        let view = Rect::new(0, 0, 800, 600);
        let p = place(&[item(Rect::from_xywh(0, 0, 80, 28), "1")], view, &[], &TagStyle::default());
        assert!(view.contains_rect(&p[0].tag), "{:?}", p[0]);
    }

    #[test]
    fn dense_rows_do_not_collide() {
        let view = Rect::new(0, 0, 800, 2000);
        let labels: Vec<String> = (1..=60).map(|i| i.to_string()).collect();
        let items: Vec<Item> = labels
            .iter()
            .enumerate()
            .map(|(i, l)| Item {
                target: Rect::from_xywh(0, i as i32 * 18, 300, 18),
                label: l,
                scale: 1.0,
                role: role::LISTITEM,
                name: "Quarterly report.xlsx",
            })
            .collect();
        let p = place(&items, view, &[], &TagStyle::default());
        for i in 0..p.len() {
            assert!(!p[i].crowded, "{i}");
            for j in i + 1..p.len() {
                assert!(!p[i].tag.intersects(&p[j].tag), "{i} {j}");
            }
        }
    }
}
