//! Integer screen geometry in physical pixels. Right and bottom are exclusive, the shape of a UI
//! Automation `BoundingRectangle` read by a per-monitor DPI aware client.

/// A screen rectangle in physical pixels, right and bottom exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }

    pub const fn from_xywh(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new(x, y, x + w, y + h)
    }

    /// From the engine's `[left, top, right, bottom]` form.
    pub const fn from_array(r: [i32; 4]) -> Rect {
        Rect::new(r[0], r[1], r[2], r[3])
    }

    pub const fn to_array(self) -> [i32; 4] {
        [self.left, self.top, self.right, self.bottom]
    }

    pub fn width(&self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(&self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub fn area(&self) -> i64 {
        if self.is_empty() {
            0
        } else {
            self.width() as i64 * self.height() as i64
        }
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        Rect::new(
            self.left.max(o.left),
            self.top.max(o.top),
            self.right.min(o.right),
            self.bottom.min(o.bottom),
        )
    }

    /// The smallest rect holding both. An empty rect adds nothing.
    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        Rect::new(
            self.left.min(o.left),
            self.top.min(o.top),
            self.right.max(o.right),
            self.bottom.max(o.bottom),
        )
    }

    pub fn overlap(&self, o: &Rect) -> i64 {
        self.intersect(o).area()
    }

    pub fn intersects(&self, o: &Rect) -> bool {
        !self.intersect(o).is_empty()
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub fn contains_rect(&self, o: &Rect) -> bool {
        o.left >= self.left && o.top >= self.top && o.right <= self.right && o.bottom <= self.bottom
    }

    pub fn center(&self) -> (i32, i32) {
        (self.left + self.width() / 2, self.top + self.height() / 2)
    }

    pub fn inflate(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.left - dx, self.top - dy, self.right + dx, self.bottom + dy)
    }

    pub fn offset(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.left + dx, self.top + dy, self.right + dx, self.bottom + dy)
    }

    /// Slide inside `bounds` without resizing. A rect larger than `bounds` keeps its top left inside.
    pub fn clamp_into(&self, bounds: &Rect) -> Rect {
        let dx = if self.right > bounds.right { bounds.right - self.right } else { 0 };
        let dy = if self.bottom > bounds.bottom {
            bounds.bottom - self.bottom
        } else {
            0
        };
        let moved = self.offset(dx, dy);
        let dx = if moved.left < bounds.left { bounds.left - moved.left } else { 0 };
        let dy = if moved.top < bounds.top { bounds.top - moved.top } else { 0 };
        moved.offset(dx, dy)
    }

    /// Intersection over union, 0..=1.
    pub fn iou(&self, o: &Rect) -> f32 {
        let i = self.overlap(o);
        let u = self.area() + o.area() - i;
        if u <= 0 { 0.0 } else { i as f32 / u as f32 }
    }

    /// Distance between the two rects' nearest edges, 0 when they touch or overlap.
    pub fn gap(&self, o: &Rect) -> i32 {
        let dx = (o.left - self.right).max(self.left - o.right).max(0);
        let dy = (o.top - self.bottom).max(self.top - o.bottom).max(0);
        dx.max(dy)
    }
}

/// `r` minus `cut`, as up to four disjoint pieces.
pub fn subtract(r: Rect, cut: Rect) -> Vec<Rect> {
    let i = r.intersect(&cut);
    if i.is_empty() {
        return vec![r];
    }
    let mut out = Vec::with_capacity(4);
    let mut push = |x: Rect| {
        if !x.is_empty() {
            out.push(x);
        }
    };
    push(Rect::new(r.left, r.top, r.right, i.top));
    push(Rect::new(r.left, i.bottom, r.right, r.bottom));
    push(Rect::new(r.left, i.top, i.left, i.bottom));
    push(Rect::new(i.right, i.top, r.right, i.bottom));
    out
}

/// The parts of `r` that none of `covers` hides, as disjoint pieces (at most 256; past that the rest is
/// treated as hidden, which only makes a tag less likely, never misplaced).
pub fn uncovered(r: Rect, covers: &[Rect]) -> Vec<Rect> {
    let mut pieces = vec![r];
    for c in covers {
        if !c.intersects(&r) {
            continue;
        }
        let mut next = Vec::with_capacity(pieces.len() + 3);
        for p in pieces {
            next.extend(subtract(p, *c));
        }
        next.truncate(256);
        pieces = next;
        if pieces.is_empty() {
            break;
        }
    }
    pieces
}

/// A monitor: its bounds and effective DPI (96 is 100%).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Monitor {
    pub rect: Rect,
    pub dpi: u32,
}

/// Scale (DPI / 96) of the monitor holding the point, or of the nearest monitor. 1.0 with none.
pub fn scale_at(mons: &[Monitor], x: i32, y: i32) -> f32 {
    if let Some(m) = mons.iter().find(|m| m.rect.contains(x, y)) {
        return m.dpi as f32 / 96.0;
    }
    let d = |m: &Monitor| {
        let dx = (m.rect.left - x).max(0).max(x - m.rect.right) as i64;
        let dy = (m.rect.top - y).max(0).max(y - m.rect.bottom) as i64;
        dx * dx + dy * dy
    };
    mons.iter().min_by_key(|m| d(m)).map_or(1.0, |m| m.dpi as f32 / 96.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtract_and_cover() {
        let r = Rect::new(0, 0, 100, 100);
        let p = subtract(r, Rect::new(25, 25, 75, 75));
        assert_eq!(p.iter().map(Rect::area).sum::<i64>(), 10_000 - 2_500);
        assert!(uncovered(r, &[Rect::new(-5, -5, 200, 200)]).is_empty());
        let half = uncovered(r, &[Rect::new(0, 0, 50, 100)]);
        assert_eq!(half.iter().map(Rect::area).sum::<i64>(), 5_000);
    }

    #[test]
    fn clamp_and_gap() {
        let b = Rect::new(0, 0, 100, 100);
        assert_eq!(Rect::new(-10, 95, 10, 105).clamp_into(&b), Rect::new(0, 90, 20, 100));
        assert_eq!(Rect::new(0, 0, 10, 10).gap(&Rect::new(15, 0, 20, 10)), 5);
        assert_eq!(Rect::new(0, 0, 10, 10).gap(&Rect::new(5, 5, 20, 10)), 0);
    }

    #[test]
    fn mixed_dpi_scale() {
        let mons = [
            Monitor {
                rect: Rect::new(0, 0, 2560, 1440),
                dpi: 144,
            },
            Monitor {
                rect: Rect::new(2560, 0, 4480, 1080),
                dpi: 96,
            },
        ];
        assert_eq!(scale_at(&mons, 100, 100), 1.5);
        assert_eq!(scale_at(&mons, 3000, 100), 1.0);
        assert_eq!(scale_at(&mons, 3000, 1300), 1.0);
        assert_eq!(scale_at(&[], 0, 0), 1.0);
    }
}
