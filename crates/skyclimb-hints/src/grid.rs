//! The pointing grid for places UI Automation does not describe (canvases, images, maps).
//!
//! "show grid" splits the window into a 3 x 3 grid numbered like a phone keypad (1 2 3 on top, 7 8 9 at
//! the bottom), as macOS Voice Control and Talon's mouse grid do. Saying a number shrinks the grid into
//! that cell; "3 5" does two steps at once. Refinement stops when a cell would be smaller than a
//! minimum size (24 logical pixels by default). The result is a point, always marked as a coordinate
//! target: the engine must apply its mouse rules (find the element under the point and its acting
//! owner, refuse when there is none) before anything is clicked. The grid itself never clicks.

use crate::geom::Rect;
use crate::label::parse_number;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grid {
    root: Rect,
    path: Vec<u8>,
    /// Smallest cell side, physical pixels.
    min_cell: i32,
}

/// Why a grid step was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridError {
    /// Cells are numbered 1 to 9.
    NoSuchCell(u8),
    /// The grid is as fine as it goes; the point is final.
    TooSmall,
    /// No digits were heard.
    Empty,
}

/// Where the grid points. `coordinate` is always true: acting here is a raw point action and goes
/// through the engine's mouse fallback rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridPoint {
    pub x: i32,
    pub y: i32,
    pub region: Rect,
    pub path: Vec<u8>,
    pub coordinate: bool,
}

impl Grid {
    /// A grid over `root` (the window, or a monitor for "show grid everywhere") at DPI scale `scale`.
    pub fn new(root: Rect, scale: f32) -> Grid {
        Grid {
            root,
            path: Vec::new(),
            min_cell: (24.0 * scale).round().max(4.0) as i32,
        }
    }

    pub fn root(&self) -> Rect {
        self.root
    }

    pub fn path(&self) -> &[u8] {
        &self.path
    }

    /// Cell `n` (1..=9) of `r`, rows top to bottom, each left to right. Integer edges, no gaps.
    pub fn cell(r: Rect, n: u8) -> Option<Rect> {
        if !(1..=9).contains(&n) {
            return None;
        }
        let (col, row) = (((n - 1) % 3) as i64, ((n - 1) / 3) as i64);
        let (w, h) = (r.width() as i64, r.height() as i64);
        let x = |c: i64| r.left + (w * c / 3) as i32;
        let y = |c: i64| r.top + (h * c / 3) as i32;
        Some(Rect::new(x(col), y(row), x(col + 1), y(row + 1)))
    }

    /// The region the grid covers now.
    pub fn region(&self) -> Rect {
        self.path.iter().fold(self.root, |r, &n| Grid::cell(r, n).unwrap_or(r))
    }

    /// The nine cells of the current region, numbered.
    pub fn cells(&self) -> Vec<(u8, Rect)> {
        let r = self.region();
        (1..=9).filter_map(|n| Grid::cell(r, n).map(|c| (n, c))).collect()
    }

    /// Whether the current region can be split again.
    pub fn can_refine(&self) -> bool {
        let r = self.region();
        r.width() / 3 >= self.min_cell && r.height() / 3 >= self.min_cell
    }

    /// Shrink into each cell of `digits` in turn. All or nothing: on an error the grid is unchanged.
    /// Returns whether the new region can be refined further.
    pub fn choose(&mut self, digits: &[u8]) -> Result<bool, GridError> {
        if digits.is_empty() {
            return Err(GridError::Empty);
        }
        let mut probe = self.clone();
        for &d in digits {
            if !(1..=9).contains(&d) {
                return Err(GridError::NoSuchCell(d));
            }
            if !probe.can_refine() {
                return Err(GridError::TooSmall);
            }
            probe.path.push(d);
        }
        *self = probe;
        Ok(self.can_refine())
    }

    /// One level up ("back"). False at the top.
    pub fn back(&mut self) -> bool {
        self.path.pop().is_some()
    }

    /// The centre of the current region, as a coordinate target.
    pub fn point(&self) -> GridPoint {
        let r = self.region();
        let (x, y) = r.center();
        GridPoint {
            x,
            y,
            region: r,
            path: self.path.clone(),
            coordinate: true,
        }
    }

    /// Spoken cell numbers: "3 5", "three five", "35", "3, 5". Each digit 1 to 9.
    pub fn parse_path(s: &str) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        for w in s
            .split(|c: char| c.is_whitespace() || c == ',' || c == '-')
            .filter(|w| !w.is_empty())
        {
            if w.chars().all(|c| c.is_ascii_digit()) {
                for c in w.chars() {
                    out.push(c.to_digit(10)? as u8);
                }
            } else {
                let n = parse_number(w)?;
                if n > 9 {
                    return None;
                }
                out.push(n as u8);
            }
        }
        (!out.is_empty() && out.iter().all(|d| (1..=9).contains(d))).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_tile_the_region() {
        let r = Rect::new(10, 20, 1010, 721);
        let area: i64 = (1..=9).map(|n| Grid::cell(r, n).unwrap().area()).sum();
        assert_eq!(area, r.area());
        assert_eq!(Grid::cell(r, 1).unwrap().left, 10);
        assert_eq!(Grid::cell(r, 9).unwrap().right, 1010);
        assert_eq!(Grid::cell(r, 0), None);
    }

    #[test]
    fn drill_down_and_back() {
        let mut g = Grid::new(Rect::new(0, 0, 900, 900), 1.0);
        assert_eq!(g.choose(&[3, 5]), Ok(true));
        assert_eq!(g.region(), Rect::new(700, 100, 800, 200));
        assert_eq!(g.point().x, 750);
        assert!(g.point().coordinate);
        assert_eq!(g.choose(&[1]), Ok(false));
        assert_eq!(g.choose(&[1]), Err(GridError::TooSmall));
        assert_eq!(g.choose(&[0]), Err(GridError::NoSuchCell(0)));
        assert!(g.back());
        assert_eq!(g.path(), &[3, 5]);
    }

    #[test]
    fn spoken_paths() {
        assert_eq!(Grid::parse_path("3 5"), Some(vec![3, 5]));
        assert_eq!(Grid::parse_path("three five"), Some(vec![3, 5]));
        assert_eq!(Grid::parse_path("35"), Some(vec![3, 5]));
        assert_eq!(Grid::parse_path("3, 0"), None);
        assert_eq!(Grid::parse_path("twelve"), None);
    }
}
