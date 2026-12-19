//! A CPU mirror of one display (or a synthetic frame): 32-bit pixels, 0xAARRGGBB, which is the
//! byte order B, G, R, A that DXGI and GDI both produce. Plus what changed between two frames.

use crate::geom::Rect;

#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Pixels are never printed.
        write!(f, "Frame({}x{})", self.w, self.h)
    }
}

/// A region that moved: `src` (frame pixels before the move) now sits at `src` shifted by dx, dy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move {
    pub src: Rect,
    pub dx: i32,
    pub dy: i32,
}

impl Move {
    pub fn dst(&self) -> Rect {
        self.src.translate(self.dx, self.dy)
    }
}

/// What changed in one frame, in frame pixels. Moves apply before dirty rects (as DXGI defines).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Update {
    pub moves: Vec<Move>,
    pub dirty: Vec<Rect>,
}

impl Update {
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty() && self.dirty.is_empty()
    }
    /// Every pixel area this update touched.
    pub fn touched(&self) -> Vec<Rect> {
        let mut v: Vec<Rect> = self.dirty.clone();
        for m in &self.moves {
            v.push(m.dst());
        }
        v
    }
}

#[inline]
pub fn rgb(p: u32) -> (i32, i32, i32) {
    (((p >> 16) & 255) as i32, ((p >> 8) & 255) as i32, (p & 255) as i32)
}

/// Largest per-channel difference.
#[inline]
pub fn dist(a: u32, b: u32) -> i32 {
    let (r1, g1, b1) = rgb(a);
    let (r2, g2, b2) = rgb(b);
    (r1 - r2).abs().max((g1 - g2).abs()).max((b1 - b2).abs())
}

#[inline]
pub fn luma(p: u32) -> i32 {
    let (r, g, b) = rgb(p);
    (r * 77 + g * 150 + b * 29) >> 8
}

pub const fn pack(r: u8, g: u8, b: u8) -> u32 {
    0xff00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

impl Frame {
    pub fn new(w: i32, h: i32, fill: u32) -> Frame {
        Frame {
            w,
            h,
            px: vec![fill; (w.max(0) * h.max(0)) as usize],
        }
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }

    #[inline]
    pub fn at(&self, x: i32, y: i32) -> u32 {
        self.px[(y * self.w + x) as usize]
    }

    #[inline]
    pub fn set(&mut self, x: i32, y: i32, p: u32) {
        let i = (y * self.w + x) as usize;
        self.px[i] = p;
    }

    pub fn row(&self, y: i32, x0: i32, x1: i32) -> &[u32] {
        let s = (y * self.w) as usize;
        &self.px[s + x0 as usize..s + x1 as usize]
    }

    /// BGRA bytes of a region with alpha forced opaque (what a SoftwareBitmap wants).
    pub fn crop_bgra(&self, r: Rect, scale: i32) -> Vec<u8> {
        let r = r.clamp_to(&self.bounds());
        let s = scale.max(1);
        let mut out = Vec::with_capacity((r.w * s * r.h * s * 4) as usize);
        for y in r.y..r.bottom() {
            let row = self.row(y, r.x, r.right());
            for _ in 0..s {
                for &p in row {
                    let b = (p | 0xff00_0000).to_le_bytes();
                    for _ in 0..s {
                        out.extend_from_slice(&b);
                    }
                }
            }
        }
        out
    }

    pub fn crop(&self, r: Rect) -> Frame {
        let r = r.clamp_to(&self.bounds());
        let mut f = Frame::new(r.w, r.h, 0);
        for y in 0..r.h {
            let src = self.row(r.y + y, r.x, r.right());
            let d = (y * r.w) as usize;
            f.px[d..d + r.w as usize].copy_from_slice(src);
        }
        f
    }

    /// Copies region `r` from `src` (same size frame).
    pub fn blit_from(&mut self, src: &Frame, r: Rect) {
        let r = r.clamp_to(&self.bounds()).clamp_to(&src.bounds());
        for y in r.y..r.bottom() {
            let a = (y * self.w + r.x) as usize;
            let b = (y * src.w + r.x) as usize;
            self.px[a..a + r.w as usize].copy_from_slice(&src.px[b..b + r.w as usize]);
        }
    }

    /// Paints `src` (a smaller frame) at x, y.
    pub fn paste(&mut self, src: &Frame, x: i32, y: i32) {
        let r = Rect::new(x, y, src.w, src.h).clamp_to(&self.bounds());
        for yy in r.y..r.bottom() {
            for xx in r.x..r.right() {
                let p = src.at(xx - x, yy - y);
                self.set(xx, yy, p);
            }
        }
    }

    pub fn fill(&mut self, r: Rect, p: u32) {
        let r = r.clamp_to(&self.bounds());
        for y in r.y..r.bottom() {
            let a = (y * self.w + r.x) as usize;
            self.px[a..a + r.w as usize].fill(p);
        }
    }

    /// Applies a move to the mirror (the region's pixels shift; overlap handled).
    pub fn apply_move(&mut self, m: &Move) {
        let src = m.src.clamp_to(&self.bounds());
        let dst = src.translate(m.dx, m.dy).clamp_to(&self.bounds());
        if dst.is_empty() {
            return;
        }
        let src = dst.translate(-m.dx, -m.dy);
        let rows: Box<dyn Iterator<Item = i32>> = if m.dy > 0 {
            Box::new((0..dst.h).rev())
        } else {
            Box::new(0..dst.h)
        };
        for i in rows {
            let s = ((src.y + i) * self.w + src.x) as usize;
            let d = ((dst.y + i) * self.w + dst.x) as usize;
            self.px.copy_within(s..s + dst.w as usize, d);
        }
    }

    /// FNV-1a over a region's pixels: equal regions give equal hashes (used to skip OCR when a
    /// dirty rect redraws the same pixels, such as a caret blink).
    pub fn region_hash(&self, r: Rect) -> u64 {
        let r = r.clamp_to(&self.bounds());
        let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ ((r.w as u64) << 32 | r.h as u64);
        for y in r.y..r.bottom() {
            for &p in self.row(y, r.x, r.right()) {
                h ^= (p & 0x00ff_ffff) as u64;
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        h
    }

    /// Most common colour among the pixels on the border of `r` (the local background).
    pub fn border_mode(&self, r: Rect) -> u32 {
        let r = r.clamp_to(&self.bounds());
        if r.is_empty() {
            return 0;
        }
        let mut counts: Vec<(u32, u32)> = Vec::with_capacity(8);
        let mut add = |p: u32| {
            let p = p & 0x00ff_ffff;
            if let Some(c) = counts.iter_mut().find(|c| c.0 == p) {
                c.1 += 1;
            } else if counts.len() < 32 {
                counts.push((p, 1));
            }
        };
        let step = 2;
        for x in (r.x..r.right()).step_by(step) {
            add(self.at(x, r.y));
            add(self.at(x, r.bottom() - 1));
        }
        for y in (r.y..r.bottom()).step_by(step) {
            add(self.at(r.x, y));
            add(self.at(r.right() - 1, y));
        }
        counts.iter().max_by_key(|c| (c.1, c.0)).map(|c| c.0 | 0xff00_0000).unwrap_or(0)
    }
}

/// Dirty rects between two equally sized frames by tile hashing: the GDI fallback's change source
/// (and the synthetic sequences' check that their declared rects are right).
pub fn tile_diff(a: &Frame, b: &Frame, tile: i32) -> Vec<Rect> {
    if a.w != b.w || a.h != b.h {
        return vec![b.bounds()];
    }
    let tw = (b.w + tile - 1) / tile;
    let th = (b.h + tile - 1) / tile;
    let mut dirty = vec![false; (tw * th) as usize];
    for ty in 0..th {
        let y0 = ty * tile;
        let y1 = (y0 + tile).min(b.h);
        for tx in 0..tw {
            let x0 = tx * tile;
            let x1 = (x0 + tile).min(b.w);
            let mut diff = false;
            for y in y0..y1 {
                if a.row(y, x0, x1) != b.row(y, x0, x1) {
                    diff = true;
                    break;
                }
            }
            dirty[(ty * tw + tx) as usize] = diff;
        }
    }
    // Runs of dirty tiles per tile row, then runs with the same span stacked vertically.
    let mut out: Vec<Rect> = Vec::new();
    let mut open: Vec<Rect> = Vec::new();
    for ty in 0..th {
        let mut runs = Vec::new();
        let mut tx = 0;
        while tx < tw {
            if dirty[(ty * tw + tx) as usize] {
                let s = tx;
                while tx < tw && dirty[(ty * tw + tx) as usize] {
                    tx += 1;
                }
                runs.push(Rect::new(s * tile, ty * tile, (tx - s) * tile, tile));
            } else {
                tx += 1;
            }
        }
        let mut next_open = Vec::new();
        for r in runs {
            if let Some(i) = open.iter().position(|o| o.x == r.x && o.w == r.w && o.bottom() == r.y) {
                let mut o = open.swap_remove(i);
                o.h += tile;
                next_open.push(o);
            } else {
                next_open.push(r);
            }
        }
        out.append(&mut open);
        open = next_open;
    }
    out.append(&mut open);
    let bounds = b.bounds();
    let mut v: Vec<Rect> = out.into_iter().map(|r| r.clamp_to(&bounds)).filter(|r| !r.is_empty()).collect();
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_diff_finds_changes() {
        let a = Frame::new(100, 80, pack(255, 255, 255));
        let mut b = a.clone();
        assert!(tile_diff(&a, &b, 16).is_empty());
        b.fill(Rect::new(20, 20, 5, 5), pack(0, 0, 0));
        b.fill(Rect::new(90, 70, 5, 5), pack(0, 0, 0));
        let d = tile_diff(&a, &b, 16);
        assert_eq!(d.len(), 2);
        assert!(d[0].contains(&Rect::new(20, 20, 5, 5)));
        assert!(d[1].contains(&Rect::new(90, 70, 5, 5)));
    }

    #[test]
    fn move_shifts_pixels() {
        let mut f = Frame::new(10, 10, 0);
        f.set(2, 5, 7);
        f.apply_move(&Move {
            src: Rect::new(0, 0, 10, 10),
            dx: 0,
            dy: -3,
        });
        assert_eq!(f.at(2, 2), 7);
        let mut g = Frame::new(10, 10, 0);
        g.set(2, 2, 9);
        g.apply_move(&Move {
            src: Rect::new(0, 0, 10, 8),
            dx: 1,
            dy: 2,
        });
        assert_eq!(g.at(3, 4), 9);
    }
}
