use super::*;

impl Rect {
    pub fn width(self) -> i32 {
        self.right - self.left
    }
    pub fn height(self) -> i32 {
        self.bottom - self.top
    }
    fn cell(self, x: i32, y: i32, w: i32, h: i32, cols: i32, rows: i32) -> Self {
        let col = |i| self.left + self.width() * i / cols;
        let row = |i| self.top + self.height() * i / rows;
        Self {
            left: col(x),
            top: row(y),
            right: col(x + w),
            bottom: row(y + h),
        }
    }
    pub(crate) fn near(self, r: Self) -> bool {
        self.left.abs_diff(r.left) <= 1
            && self.top.abs_diff(r.top) <= 1
            && self.right.abs_diff(r.right) <= 1
            && self.bottom.abs_diff(r.bottom) <= 1
    }
    pub(crate) fn outer(self, window: Self, frame: Self) -> Self {
        Self {
            left: self.left + window.left - frame.left,
            top: self.top + window.top - frame.top,
            right: self.right + window.right - frame.right,
            bottom: self.bottom + window.bottom - frame.bottom,
        }
    }
}
impl Zone {
    pub const ALL: [Self; 15] = {
        use Zone::*;
        [
            Left,
            Right,
            Top,
            Bottom,
            TopLeft,
            TopRight,
            BottomLeft,
            BottomRight,
            LeftThird,
            CenterThird,
            RightThird,
            LeftTwoThirds,
            RightTwoThirds,
            Center,
            Full,
        ]
    };
    pub fn rect(self, r: Rect) -> Rect {
        use Zone::*;
        match self {
            Left => r.cell(0, 0, 1, 1, 2, 1),
            Right => r.cell(1, 0, 1, 1, 2, 1),
            Top => r.cell(0, 0, 1, 1, 1, 2),
            Bottom => r.cell(0, 1, 1, 1, 1, 2),
            TopLeft => r.cell(0, 0, 1, 1, 2, 2),
            TopRight => r.cell(1, 0, 1, 1, 2, 2),
            BottomLeft => r.cell(0, 1, 1, 1, 2, 2),
            BottomRight => r.cell(1, 1, 1, 1, 2, 2),
            LeftThird => r.cell(0, 0, 1, 1, 3, 1),
            CenterThird => r.cell(1, 0, 1, 1, 3, 1),
            RightThird => r.cell(2, 0, 1, 1, 3, 1),
            LeftTwoThirds => r.cell(0, 0, 2, 1, 3, 1),
            RightTwoThirds => r.cell(1, 0, 2, 1, 3, 1),
            Center => r.cell(1, 1, 4, 4, 6, 6),
            Full => r,
        }
    }
}
impl Layout {
    pub fn rects(self, r: Rect, n: usize) -> Option<Vec<Rect>> {
        if !(2..=6).contains(&n) || (self == Self::SideBySide && n > 3) {
            return None;
        }
        let n = n as i32;
        Some(
            (0..n)
                .map(|i| match self {
                    Self::SideBySide => r.cell(i, 0, 1, 1, n, 1),
                    Self::Stacked => r.cell(0, i, 1, 1, 1, n),
                    Self::MainAndStack if i == 0 => Zone::LeftTwoThirds.rect(r),
                    Self::MainAndStack => r.cell(2, i - 1, 1, 1, 3, n - 1),
                    Self::Grid => {
                        let cols = if n > 4 { 3 } else { 2 };
                        let row = i / cols;
                        r.cell(i % cols, row, 1, 1, cols.min(n - row * cols), (n + cols - 1) / cols)
                    }
                })
                .collect(),
        )
    }
}
pub(crate) fn transfer(frame: Rect, a: &MonitorInfo, b: &MonitorInfo) -> Rect {
    for zone in Zone::ALL {
        if zone.rect(a.work).near(frame) {
            return zone.rect(b.work);
        }
    }
    // Preserve position in the available travel range, including edge anchors.
    let axis = |p: i32, len: i32, src: i32, span: i32, dst: i32, space: i32| {
        let size = ((len as f64 * b.dpi as f64 / a.dpi as f64).round() as i32).clamp(1, space);
        let fraction = if span > len {
            ((p - src) as f64 / (span - len) as f64).clamp(0., 1.)
        } else {
            0.5
        };
        let start = dst + ((space - size) as f64 * fraction).round() as i32;
        (start, start + size)
    };
    let (left, right) = axis(frame.left, frame.width(), a.work.left, a.work.width(), b.work.left, b.work.width());
    let (top, bottom) = axis(frame.top, frame.height(), a.work.top, a.work.height(), b.work.top, b.work.height());
    Rect { left, top, right, bottom }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }
    #[test]
    fn edges() {
        for work in [r(-1900, 0, 0, 1080), r(0, 40, 1919, 1081), r(0, 0, 1879, 1080), r(0, 0, 1919, 1039)] {
            assert_eq!(Zone::Left.rect(work).right, Zone::Right.rect(work).left);
            assert_eq!(Zone::CenterThird.rect(work).right, Zone::RightThird.rect(work).left);
            for zone in Zone::ALL {
                let z = zone.rect(work);
                assert!(z.left >= work.left && z.top >= work.top && z.right <= work.right && z.bottom <= work.bottom)
            }
            for n in 2..=6 {
                for layout in [Layout::Grid, Layout::Stacked, Layout::MainAndStack] {
                    let cells = layout.rects(work, n).unwrap();
                    assert_eq!(
                        cells.iter().map(|c| c.width() * c.height()).sum::<i32>(),
                        work.width() * work.height()
                    );
                }
            }
        }
    }
    #[test]
    fn borders() {
        assert_eq!(
            r(0, 40, 960, 1080).outer(r(88, 100, 511, 512), r(100, 100, 500, 500)),
            r(-12, 40, 971, 1092)
        )
    }
    #[test]
    fn mixed() {
        let m = |work, dpi| MonitorInfo {
            index: 0,
            bounds: work,
            work,
            dpi,
            primary: false,
        };
        let a = m(r(0, 0, 2560, 1380), 144);
        let b = m(r(2560, 0, 4480, 1040), 96);
        assert_eq!(transfer(r(0, 0, 1280, 1380), &a, &b), r(2560, 0, 3520, 1040));
        assert_eq!(transfer(r(1660, 780, 2560, 1380), &a, &b), r(3880, 640, 4480, 1040));
    }
}
