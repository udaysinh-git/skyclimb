//! Integer rectangles in physical screen pixels (or frame pixels, which are the same once the
//! display origin is added).

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    /// From left, top, right, bottom (right and bottom exclusive).
    pub fn ltrb(l: i32, t: i32, r: i32, b: i32) -> Rect {
        Rect::new(l, t, (r - l).max(0), (b - t).max(0))
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn area(&self) -> i64 {
        if self.is_empty() { 0 } else { self.w as i64 * self.h as i64 }
    }

    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }

    pub fn contains_pt(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub fn contains(&self, o: &Rect) -> bool {
        o.x >= self.x && o.y >= self.y && o.right() <= self.right() && o.bottom() <= self.bottom()
    }

    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let r = Rect::ltrb(
            self.x.max(o.x),
            self.y.max(o.y),
            self.right().min(o.right()),
            self.bottom().min(o.bottom()),
        );
        (!r.is_empty()).then_some(r)
    }

    pub fn overlaps(&self, o: &Rect) -> bool {
        self.intersect(o).is_some()
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        Rect::ltrb(
            self.x.min(o.x),
            self.y.min(o.y),
            self.right().max(o.right()),
            self.bottom().max(o.bottom()),
        )
    }

    pub fn inflate(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x - dx, self.y - dy, self.w + 2 * dx, self.h + 2 * dy)
    }

    pub fn translate(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    pub fn clip_to(&self, b: &Rect) -> Rect {
        self.intersect(b).unwrap_or_default()
    }

    /// Intersection over union.
    pub fn iou(&self, o: &Rect) -> f32 {
        let i = self.intersect(o).map(|r| r.area()).unwrap_or(0) as f32;
        let u = (self.area() + o.area()) as f32 - i;
        if u <= 0.0 { 0.0 } else { i / u }
    }

    /// Share of `self` covered by `o`.
    pub fn covered_by(&self, o: &Rect) -> f32 {
        let a = self.area();
        if a == 0 {
            return 0.0;
        }
        self.intersect(o).map(|r| r.area()).unwrap_or(0) as f32 / a as f32
    }

    /// Vertical overlap as a share of the shorter height.
    pub fn row_overlap(&self, o: &Rect) -> f32 {
        let t = self.y.max(o.y);
        let b = self.bottom().min(o.bottom());
        let m = self.h.min(o.h);
        if b <= t || m <= 0 { 0.0 } else { (b - t) as f32 / m as f32 }
    }

    /// `self` minus `o`: up to four pieces.
    pub fn subtract(&self, o: &Rect) -> Vec<Rect> {
        let Some(i) = self.intersect(o) else {
            return vec![*self];
        };
        let mut out = Vec::with_capacity(4);
        let top = Rect::ltrb(self.x, self.y, self.right(), i.y);
        let bot = Rect::ltrb(self.x, i.bottom(), self.right(), self.bottom());
        let left = Rect::ltrb(self.x, i.y, i.x, i.bottom());
        let right = Rect::ltrb(i.right(), i.y, self.right(), i.bottom());
        for r in [top, bot, left, right] {
            if !r.is_empty() {
                out.push(r);
            }
        }
        out
    }
}

/// Every rect minus every mask.
pub fn subtract_all(rects: &[Rect], masks: &[Rect]) -> Vec<Rect> {
    let mut cur: Vec<Rect> = rects.to_vec();
    for m in masks {
        let mut next = Vec::with_capacity(cur.len());
        for r in &cur {
            next.extend(r.subtract(m));
        }
        cur = next;
    }
    cur
}

/// Merges rects that overlap or lie within `gap` pixels of each other, until none do.
pub fn merge(mut rects: Vec<Rect>, gap: i32) -> Vec<Rect> {
    rects.retain(|r| !r.is_empty());
    loop {
        let mut merged = false;
        let mut out: Vec<Rect> = Vec::with_capacity(rects.len());
        for r in rects {
            if let Some(o) = out.iter_mut().find(|o| o.inflate(gap, gap).overlaps(&r)) {
                *o = o.union(&r);
                merged = true;
            } else {
                out.push(r);
            }
        }
        rects = out;
        if !merged {
            break;
        }
    }
    rects.sort();
    rects
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtract_and_merge() {
        let a = Rect::new(0, 0, 10, 10);
        let parts = a.subtract(&Rect::new(3, 3, 4, 4));
        assert_eq!(parts.iter().map(|r| r.area()).sum::<i64>(), 100 - 16);
        assert_eq!(a.subtract(&Rect::new(20, 20, 2, 2)), vec![a]);
        assert!(a.subtract(&Rect::new(-1, -1, 20, 20)).is_empty());
        let m = merge(vec![Rect::new(0, 0, 5, 5), Rect::new(6, 0, 5, 5), Rect::new(40, 40, 2, 2)], 2);
        assert_eq!(m, vec![Rect::new(0, 0, 11, 5), Rect::new(40, 40, 2, 2)]);
    }
}
