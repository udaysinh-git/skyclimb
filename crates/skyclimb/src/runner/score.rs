//! The score as the game draws it: five digit sprites at the canvas's top right. The pixel font
//! does not OCR, so the ten digits are learnt from the page itself: the leading zeros give "0" and
//! its cell pitch, then each new picture in the units cell after a "0" is the next digit. Reading
//! matches each cell against those pictures.

use super::{Geo, diff};

const GW: i32 = 10;
const GH: i32 = 13;
/// Bits that may differ for two pictures of one digit (anti-aliasing at a fractional scale).
const SAME: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Cells {
    /// Canvas x of the first (leftmost) cell, the pitch between cells, the top row, and the size
    /// of one sprite pixel across and down (Chrome's page can stretch the canvas unevenly).
    x0: f64,
    pitch: f64,
    top: f64,
    sx: f64,
    sy: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Digits {
    cells: Option<Cells>,
    tpl: [Option<Vec<bool>>; 10],
    /// The units digit last seen, when known.
    units: Option<usize>,
    units_bits: Option<Vec<bool>>,
    /// The units cell's offset from the grid (pixels), found when it first shows a "0": the
    /// sprites snap to whole pixels, so a cell can sit a pixel off the measured pitch.
    units_dx: Option<i32>,
}

fn dist(a: &[bool], b: &[bool]) -> u32 {
    a.iter().zip(b).filter(|(x, y)| x != y).count() as u32
}

/// Columns with ink in the score band, as runs (canvas x0, x1 exclusive, top, bottom exclusive).
fn runs(g: &Geo, w: i32, h: i32, px: &[u32], bg: u32) -> Vec<[i32; 4]> {
    let y0 = (g.foot - g.px(150.0)).max(0);
    let y1 = (g.foot - g.px(116.0)).clamp(0, h);
    let mut out: Vec<[i32; 4]> = Vec::new();
    let mut cur: Option<[i32; 4]> = None;
    for x in w / 2..super::canvas_end(g, w, h, px, bg) {
        let ink: Vec<i32> = (y0..y1).filter(|&y| diff(px[(y * w + x) as usize], bg) > g.tol).collect();
        match (ink.first(), ink.last()) {
            (Some(&t), Some(&b)) => {
                cur = Some(match cur {
                    None => [x, x + 1, t, b + 1],
                    Some(r) => [r[0], x + 1, r[2].min(t), r[3].max(b + 1)],
                });
            }
            _ => {
                if let Some(r) = cur.take() {
                    out.push(r);
                }
            }
        }
    }
    if let Some(r) = cur {
        out.push(r);
    }
    out
}

impl Digits {
    /// How far learning got: the digits known and the cells found.
    pub fn status(&self) -> String {
        let known: String = (0..10)
            .filter(|&d| self.tpl[d].is_some())
            .map(|d| char::from(b'0' + d as u8))
            .collect();
        match self.cells {
            None => "no score cells found".to_string(),
            Some(c) => format!(
                "known {known}, cells at {:.0} pitch {:.1} ({:.2} x {:.2} a pixel)",
                c.x0, c.pitch, c.sx, c.sy
            ),
        }
    }

    pub fn known(&self) -> usize {
        self.tpl.iter().filter(|t| t.is_some()).count()
    }

    #[allow(clippy::too_many_arguments)]
    fn bits(&self, g: &Geo, w: i32, h: i32, px: &[u32], bg: u32, k: usize, dx: i32) -> Option<Vec<bool>> {
        let c = self.cells?;
        let left = c.x0 + k as f64 * c.pitch + dx as f64;
        let mut v = Vec::with_capacity((GW * GH) as usize);
        for j in 0..GH {
            for i in 0..GW {
                let x = (left + (i as f64 + 0.5) * c.sx) as i32;
                let y = (c.top + (j as f64 + 0.5) * c.sy) as i32;
                if x < 0 || y < 0 || x >= w || y >= h {
                    return None;
                }
                v.push(diff(px[(y * w + x) as usize], bg) > g.tol);
            }
        }
        Some(v)
    }

    /// Learns from one frame of a running game (call on every frame until `known() == 10`).
    pub fn learn(&mut self, g: &Geo, w: i32, h: i32, px: &[u32], bg: u32) {
        if self.cells.is_none() {
            let r = runs(g, w, h, px, bg);
            // The current score: the last five glyph runs, about one digit wide and tall each
            // (the scale found for the T-rex is only a guide here).
            let digit = |r: &[i32; 4]| {
                let (ww, hh) = (g.game(r[1] - r[0]), g.game(r[3] - r[2]));
                (1.5..=15.0).contains(&ww) && (8.0..=18.0).contains(&hh)
            };
            if r.len() < 5 || !r[r.len() - 5..].iter().all(digit) {
                return;
            }
            let five = &r[r.len() - 5..];
            // The pitch from two leading zeros: same width and height, the full glyph height.
            let (w0, w1) = (five[0][1] - five[0][0], five[1][1] - five[1][0]);
            let (h0, h1) = (five[0][3] - five[0][2], five[1][3] - five[1][2]);
            if (w0 - w1).abs() > 1 || (h0 - h1).abs() > 1 {
                return;
            }
            let pitch = (five[1][0] - five[0][0]) as f64;
            if !(8.0..=15.0).contains(&(pitch / g.s)) {
                return;
            }
            self.cells = Some(Cells {
                x0: five[0][0] as f64,
                pitch,
                top: five[0][2] as f64,
                sx: pitch / 11.0,
                sy: h0 as f64 / 13.0,
            });
            self.tpl[0] = self.bits(g, w, h, px, bg, 0, 0);
            return;
        }
        let Some(z) = self.tpl[0].clone() else { return };
        // The units cell's offset: the shift at which it best shows the "0" learnt.
        if self.units_dx.is_none() {
            let best = (-3..=3)
                .filter_map(|dx| self.bits(g, w, h, px, bg, 4, dx).map(|b| (dist(&z, &b), dx)))
                .min();
            if let Some((d, dx)) = best
                && d <= SAME
            {
                self.units_dx = Some(dx);
            } else {
                return;
            }
        }
        let Some(u) = self.bits(g, w, h, px, bg, 4, self.units_dx.unwrap_or(0)) else {
            return;
        };
        // The same picture again (in one cell at one shift, a few bits at most: two digits can
        // be closer than two cells' pictures of one digit).
        if self.units_bits.as_ref().is_some_and(|b| dist(b, &u) <= 3) {
            return;
        }
        // A new picture in the units cell: the next digit after a known one.
        let zero = dist(&z, &u) <= SAME;
        self.units = if zero {
            Some(0)
        } else {
            match self.units {
                Some(d) if d < 9 => {
                    let n = d + 1;
                    if self.tpl[n].is_none() && !u.iter().all(|b| !b) {
                        self.tpl[n] = Some(u.clone());
                    }
                    Some(n)
                }
                _ => None,
            }
        };
        self.units_bits = Some(u);
    }

    /// Per cell, the nearest learnt digit and its distance (for a score that did not read).
    pub fn explain(&self, g: &Geo, w: i32, h: i32, px: &[u32], bg: u32) -> String {
        (0..5)
            .map(|k| {
                (-3..=3)
                    .filter_map(|dx| self.bits(g, w, h, px, bg, k, dx))
                    .flat_map(|b| {
                        self.tpl
                            .iter()
                            .enumerate()
                            .filter_map(|(d, t)| t.as_ref().map(|t| (dist(t, &b), d)))
                            .collect::<Vec<_>>()
                    })
                    .min()
                    .map_or("-".to_string(), |(e, d)| format!("{d}:{e}"))
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The score shown, when every cell matches a learnt digit.
    pub fn read(&self, g: &Geo, w: i32, h: i32, px: &[u32], bg: u32) -> Option<u32> {
        let mut n = 0u32;
        for k in 0..5 {
            // Each cell at the shift (up to 3 pixels) where it best matches a learnt digit.
            let (best, d) = (-3..=3)
                .filter_map(|dx| self.bits(g, w, h, px, bg, k, dx))
                .flat_map(|b| {
                    self.tpl
                        .iter()
                        .enumerate()
                        .filter_map(|(d, t)| t.as_ref().map(|t| (dist(t, &b), d)))
                        .collect::<Vec<_>>()
                })
                .min()?;
            // Another digit as near: not a reading.
            let second = (-3..=3)
                .filter_map(|dx| self.bits(g, w, h, px, bg, k, dx))
                .flat_map(|b| {
                    self.tpl
                        .iter()
                        .enumerate()
                        .filter(|(e, _)| *e != d)
                        .filter_map(|(_, t)| t.as_ref().map(|t| dist(t, &b)))
                        .collect::<Vec<_>>()
                })
                .min()
                .unwrap_or(u32::MAX);
            if best > 3 * SAME || second < best + 6 {
                return None;
            }
            n = n * 10 + d as u32;
        }
        Some(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up 10x13 font: digit d draws a frame plus a bar at row d (enough to tell them apart).
    fn glyph(d: u32) -> Vec<(i32, i32)> {
        let mut v = Vec::new();
        for y in 0..13 {
            for x in 0..10 {
                let frame = x == 0 || x == 9 || y == 0 || y == 12;
                let bar = y == 1 + d as i32 && x > 1 && x < 8;
                let hole = d == 1 && x == 0;
                if (frame && !hole) || bar {
                    v.push((x, y));
                }
            }
        }
        v
    }

    fn draw(px: &mut [u32], w: i32, g: &Geo, score: u32) {
        let s = format!("{score:05}");
        let x0 = w as f64 - 70.0 * g.s;
        let top = g.foot as f64 - 135.0 * g.s;
        for (k, ch) in s.chars().enumerate() {
            let d = ch.to_digit(10).unwrap();
            for (gx, gy) in glyph(d) {
                for dy in 0..g.s as i32 {
                    for dx in 0..g.s as i32 {
                        let x = (x0 + (k as f64 * 11.0 + gx as f64) * g.s) as i32 + dx;
                        let y = (top + gy as f64 * g.s) as i32 + dy;
                        px[(y * w + x) as usize] = 0x535353;
                    }
                }
            }
        }
    }

    #[test]
    fn digits_are_learnt_from_the_counting_score_and_read() {
        let g = Geo::new([1060, 500, 1104, 547], 2.0, 25, [0, 0, 4000, 4000], [1000, 2200]);
        let (w, h) = (g.canvas[2], g.canvas[3]);
        let mut d = Digits::default();
        for score in 7..=31 {
            let mut px = vec![0x202124; (w * h) as usize];
            draw(&mut px, w, &g, score);
            d.learn(&g, w, h, &px, 0x202124);
        }
        assert_eq!(d.known(), 10);
        let mut px = vec![0x202124; (w * h) as usize];
        draw(&mut px, w, &g, 4096);
        assert_eq!(d.read(&g, w, h, &px, 0x202124), Some(4096));
    }
}
