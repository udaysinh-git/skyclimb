//! Sprites in a canvas: colour blobs on a learned background, tracked across frames with stable
//! ids, a velocity in pixels per frame and, from the frames' capture times, a smoothed velocity in
//! pixels per second. Only dirty regions are looked at after the first frame.

use crate::frame::{Frame, rgb};
use crate::geom::{Rect, merge};

#[derive(Clone, Debug, PartialEq)]
pub struct Blob {
    pub rect: Rect,
    pub count: u32,
    pub colour: &'static str,
    /// Mean colour of the blob's pixels, 0xRRGGBB.
    pub rgb: u32,
}

impl Blob {
    pub fn fill(&self) -> f32 {
        self.count as f32 / self.rect.area().max(1) as f32
    }
    /// Shaped like a glyph rather than a sprite: small and thin or hollow.
    pub fn glyphish(&self) -> bool {
        let r = self.rect;
        r.h <= 40 && r.w <= 40 && r.h >= 6 && (self.fill() < 0.55 || r.w * 3 <= r.h)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// Store id number (`sN`).
    pub n: u32,
    pub colour: &'static str,
    pub rect: Rect,
    /// Pixels per frame (what scenes print).
    pub vel: (f32, f32),
    pub last: u64,
    /// Mean colour, 0xRRGGBB.
    pub rgb: u32,
    /// Pixels per second from capture times, smoothed.
    pub vel_s: (f32, f32),
    /// Capture time of the frame it was last seen in, microseconds on the store clock.
    pub seen_us: u64,
}

impl Track {
    /// Where the box will be at `t_us` (store clock) if it keeps its velocity.
    pub fn predict(&self, t_us: u64) -> Rect {
        predict_rect(self.rect, self.vel_s, self.seen_us, t_us)
    }
}

/// `r`, seen at `seen_us`, moved on at `vel` pixels per second until `t_us`.
pub fn predict_rect(r: Rect, vel: (f32, f32), seen_us: u64, t_us: u64) -> Rect {
    let dt = (t_us as i64 - seen_us as i64) as f32 / 1e6;
    r.translate((vel.0 * dt).round() as i32, (vel.1 * dt).round() as i32)
}

/// Exponential smoothing with a 40 ms time constant: one 60 Hz frame moves a velocity about 30%
/// of the way to the newest measurement.
pub fn smooth(old: (f32, f32), raw: (f32, f32), dt_s: f32, fresh: bool) -> (f32, f32) {
    if fresh {
        return raw;
    }
    let a = (dt_s / (dt_s + 0.04)).clamp(0.05, 1.0);
    (old.0 + (raw.0 - old.0) * a, old.1 + (raw.1 - old.1) * a)
}

/// Frame period assumed when no capture time is given (60 Hz).
pub const FRAME_US: u64 = 16_667;

/// What one frame did to the sprites.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    pub put: Vec<Track>,
    pub gone: Vec<u32>,
    /// Text-like areas that changed (HUD): for OCR.
    pub text: Vec<Rect>,
}

pub struct Tracker {
    pub canvas: Rect,
    bg: Vec<bool>,
    pub tracks: Vec<Track>,
    frame: u64,
    stamp: Vec<u8>,
    generation: u8,
    stack: Vec<(i32, i32)>,
    /// Blobs larger than this share of the canvas are scenery, not sprites.
    max_area: i64,
}

const COLOURS: &[(&str, (i32, i32, i32))] = &[
    ("red", (220, 40, 40)),
    ("orange", (240, 140, 30)),
    ("yellow", (240, 210, 40)),
    ("green", (50, 180, 60)),
    ("cyan", (40, 200, 220)),
    ("blue", (40, 80, 220)),
    ("purple", (140, 60, 200)),
    ("pink", (240, 110, 180)),
    ("brown", (140, 90, 40)),
    ("white", (245, 245, 245)),
    ("grey", (128, 128, 128)),
    ("black", (20, 20, 20)),
];

pub fn colour_name(r: i32, g: i32, b: i32) -> &'static str {
    COLOURS
        .iter()
        .min_by_key(|(_, (cr, cg, cb))| (r - cr).pow(2) + (g - cg).pow(2) + (b - cb).pow(2))
        .map(|c| c.0)
        .unwrap_or("grey")
}

#[inline]
fn qkey(p: u32) -> usize {
    let (r, g, b) = rgb(p);
    ((r >> 5) << 6 | (g >> 5) << 3 | (b >> 5)) as usize
}

impl Tracker {
    /// Learns the background of `canvas` (frame pixels) from `f`: colours covering over 4% of it.
    pub fn new(f: &Frame, canvas: Rect) -> Tracker {
        let canvas = canvas.clip_to(&f.bounds());
        let mut hist = vec![0u32; 512];
        let mut n = 0u32;
        for y in (canvas.y..canvas.bottom()).step_by(3) {
            for x in (canvas.x..canvas.right()).step_by(3) {
                hist[qkey(f.at(x, y))] += 1;
                n += 1;
            }
        }
        let bg = hist.iter().map(|&c| c as f32 > n as f32 * 0.04).collect();
        Tracker {
            canvas,
            bg,
            tracks: Vec::new(),
            frame: 0,
            stamp: vec![0; canvas.area() as usize],
            generation: 0,
            stack: Vec::new(),
            max_area: canvas.area() / 8,
        }
    }

    #[inline]
    fn is_bg(&self, p: u32) -> bool {
        self.bg[qkey(p)]
    }

    /// Blobs of non-background pixels reachable from inside `regions` (frame pixels).
    pub fn blobs(&mut self, f: &Frame, regions: &[Rect]) -> Vec<Blob> {
        let c = self.canvas;
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamp.fill(0);
            self.generation = 1;
        }
        if self.stamp.len() != c.area() as usize {
            self.stamp = vec![0; c.area() as usize];
        }
        let mut out = Vec::new();
        for reg in regions {
            let Some(reg) = reg.intersect(&c) else { continue };
            for y in reg.y..reg.bottom() {
                for x in reg.x..reg.right() {
                    let i = ((y - c.y) * c.w + x - c.x) as usize;
                    if self.stamp[i] == self.generation {
                        continue;
                    }
                    let p = f.at(x, y);
                    if self.is_bg(p) {
                        continue;
                    }
                    // Flood fill (4-connected) over non-background pixels.
                    self.stamp[i] = self.generation;
                    self.stack.clear();
                    self.stack.push((x, y));
                    let (mut l, mut t, mut r, mut b) = (x, y, x, y);
                    let (mut sr, mut sg, mut sb, mut n) = (0i64, 0i64, 0i64, 0u32);
                    let mut too_big = false;
                    while let Some((px, py)) = self.stack.pop() {
                        let q = f.at(px, py);
                        let (qr, qg, qb) = rgb(q);
                        sr += qr as i64;
                        sg += qg as i64;
                        sb += qb as i64;
                        n += 1;
                        l = l.min(px);
                        t = t.min(py);
                        r = r.max(px);
                        b = b.max(py);
                        if (n as i64) > self.max_area {
                            too_big = true;
                        }
                        for (nx, ny) in [(px + 1, py), (px - 1, py), (px, py + 1), (px, py - 1)] {
                            if nx < c.x || ny < c.y || nx >= c.right() || ny >= c.bottom() {
                                continue;
                            }
                            let j = ((ny - c.y) * c.w + nx - c.x) as usize;
                            if self.stamp[j] == self.generation || self.is_bg(f.at(nx, ny)) {
                                continue;
                            }
                            self.stamp[j] = self.generation;
                            self.stack.push((nx, ny));
                        }
                    }
                    if too_big || n < 12 {
                        continue;
                    }
                    let k = n as i64;
                    let (mr, mg, mb) = ((sr / k) as i32, (sg / k) as i32, (sb / k) as i32);
                    out.push(Blob {
                        rect: Rect::ltrb(l, t, r + 1, b + 1),
                        count: n,
                        colour: colour_name(mr, mg, mb),
                        rgb: (mr as u32) << 16 | (mg as u32) << 8 | mb as u32,
                    });
                }
            }
        }
        out
    }

    /// Glyph blobs grouped into text lines.
    fn text_lines(glyphs: &[Rect]) -> Vec<Rect> {
        let grown: Vec<Rect> = glyphs.iter().map(|g| g.inflate(g.h / 2 + 2, 1)).collect();
        merge(grown, 0)
            .into_iter()
            .filter(|r| glyphs.iter().filter(|g| r.contains(g)).count() >= 2)
            .collect()
    }

    /// Splits blobs into sprites and glyphs: small blobs standing in a row of three or more with
    /// similar heights and word-like gaps are text, whatever their fill.
    pub fn split(blobs: Vec<Blob>) -> (Vec<Blob>, Vec<Rect>) {
        let small: Vec<usize> = (0..blobs.len())
            .filter(|&i| {
                let r = blobs[i].rect;
                r.h <= 40 && r.w <= 40 && r.h >= 6
            })
            .collect();
        let grown: Vec<Rect> = small.iter().map(|&i| blobs[i].rect.inflate(blobs[i].rect.h / 2 + 2, 0)).collect();
        let rows = merge(grown, 0);
        let mut glyph = vec![false; blobs.len()];
        for row in rows {
            let members: Vec<usize> = small.iter().copied().filter(|&i| row.contains(&blobs[i].rect)).collect();
            let hmax = members.iter().map(|&i| blobs[i].rect.h).max().unwrap_or(0);
            let alike = members.iter().filter(|&&i| blobs[i].rect.h * 10 >= hmax * 5).count();
            if members.len() >= 3 && alike >= 3 {
                for i in members {
                    glyph[i] = true;
                }
            }
        }
        for (i, b) in blobs.iter().enumerate() {
            if !glyph[i] && b.glyphish() && b.fill() < 0.3 {
                glyph[i] = true;
            }
        }
        let mut sprites = Vec::new();
        let mut glyphs = Vec::new();
        for (i, b) in blobs.into_iter().enumerate() {
            if glyph[i] {
                glyphs.push(b.rect);
            } else {
                sprites.push(b);
            }
        }
        (sprites, glyphs)
    }

    /// The first frame: every blob in the canvas.
    pub fn first(&mut self, f: &Frame, next_id: &mut dyn FnMut() -> u32) -> Changes {
        let t = (self.frame + 1) * FRAME_US;
        self.first_at(f, t, next_id)
    }

    /// The first frame, captured at `t_us` (store clock).
    pub fn first_at(&mut self, f: &Frame, t_us: u64, next_id: &mut dyn FnMut() -> u32) -> Changes {
        let canvas = self.canvas;
        let blobs = self.blobs(f, &[canvas]);
        self.frame += 1;
        let mut ch = Changes::default();
        let (sprites, glyphs) = Tracker::split(blobs);
        for b in sprites {
            let t = Track {
                n: next_id(),
                colour: b.colour,
                rect: b.rect,
                vel: (0.0, 0.0),
                last: self.frame,
                rgb: b.rgb,
                vel_s: (0.0, 0.0),
                seen_us: t_us,
            };
            ch.put.push(t.clone());
            self.tracks.push(t);
        }
        ch.text = Tracker::text_lines(&glyphs);
        ch
    }

    /// One frame with these dirty regions (frame pixels).
    pub fn update(&mut self, f: &Frame, dirty: &[Rect], next_id: &mut dyn FnMut() -> u32) -> Changes {
        let t = (self.frame + 1) * FRAME_US;
        self.update_at(f, dirty, t, next_id)
    }

    /// One frame captured at `t_us` (store clock) with these dirty regions (frame pixels).
    pub fn update_at(&mut self, f: &Frame, dirty: &[Rect], t_us: u64, next_id: &mut dyn FnMut() -> u32) -> Changes {
        self.frame += 1;
        let regions: Vec<Rect> = dirty.iter().filter_map(|d| d.inflate(1, 1).intersect(&self.canvas)).collect();
        let mut ch = Changes::default();
        if regions.is_empty() {
            return ch;
        }
        let blobs = self.blobs(f, &regions);
        let (sprites, glyphs) = Tracker::split(blobs);
        // Candidates: tracks whose box a dirty region touched.
        let cand: Vec<usize> = (0..self.tracks.len())
            .filter(|&i| regions.iter().any(|r| r.overlaps(&self.tracks[i].rect)))
            .collect();
        let mut pairs: Vec<(i64, usize, usize)> = Vec::new();
        for (bi, b) in sprites.iter().enumerate() {
            let (bx, by) = b.rect.center();
            for &ti in &cand {
                let t = &self.tracks[ti];
                if t.colour != b.colour {
                    continue;
                }
                let dt = (self.frame - t.last) as f32;
                let (tx, ty) = t.rect.center();
                let px = tx as f32 + t.vel.0 * dt;
                let py = ty as f32 + t.vel.1 * dt;
                let d2 = (bx as f32 - px).powi(2) + (by as f32 - py).powi(2);
                let reach = (t.rect.w.max(t.rect.h) as f32 * 1.5).max(48.0) + (t.vel.0.abs() + t.vel.1.abs()) * dt;
                if d2 <= reach * reach {
                    pairs.push((d2 as i64, bi, ti));
                }
            }
        }
        pairs.sort();
        let mut b_used = vec![false; sprites.len()];
        let mut t_used = vec![false; self.tracks.len()];
        for (_, bi, ti) in pairs {
            if b_used[bi] || t_used[ti] {
                continue;
            }
            b_used[bi] = true;
            t_used[ti] = true;
            let b = &sprites[bi];
            let t = &mut self.tracks[ti];
            let dt = (self.frame - t.last).max(1) as f32;
            let (ox, oy) = t.rect.center();
            let (nx, ny) = b.rect.center();
            let v = ((nx - ox) as f32 / dt, (ny - oy) as f32 / dt);
            t.vel = if t.vel == (0.0, 0.0) {
                v
            } else {
                (t.vel.0 * 0.5 + v.0 * 0.5, t.vel.1 * 0.5 + v.1 * 0.5)
            };
            if t_us > t.seen_us {
                let dts = (t_us - t.seen_us) as f32 / 1e6;
                let raw = ((nx - ox) as f32 / dts, (ny - oy) as f32 / dts);
                t.vel_s = smooth(t.vel_s, raw, dts, t.vel_s == (0.0, 0.0));
                t.seen_us = t_us;
            }
            t.rgb = b.rgb;
            t.last = self.frame;
            if t.rect != b.rect {
                t.rect = b.rect;
                ch.put.push(t.clone());
            }
        }
        // Tracks in a dirty region that matched nothing are gone.
        let mut gone = Vec::new();
        for &ti in &cand {
            if !t_used[ti] {
                gone.push(ti);
            }
        }
        gone.sort_unstable_by(|a, b| b.cmp(a));
        for ti in gone {
            ch.gone.push(self.tracks.remove(ti).n);
        }
        for (bi, b) in sprites.into_iter().enumerate() {
            if b_used[bi] {
                continue;
            }
            let t = Track {
                n: next_id(),
                colour: b.colour,
                rect: b.rect,
                vel: (0.0, 0.0),
                last: self.frame,
                rgb: b.rgb,
                vel_s: (0.0, 0.0),
                seen_us: t_us,
            };
            ch.put.push(t.clone());
            self.tracks.push(t);
        }
        ch.text = Tracker::text_lines(&glyphs);
        ch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::pack;

    const SKY: u32 = pack(120, 190, 250);

    fn scene(player: (i32, i32), enemy: (i32, i32)) -> Frame {
        let mut f = Frame::new(400, 300, SKY);
        f.fill(Rect::new(0, 260, 400, 40), pack(90, 160, 60));
        f.fill(Rect::new(player.0, player.1, 20, 30), pack(220, 40, 40));
        f.fill(Rect::new(enemy.0, enemy.1, 24, 16), pack(140, 60, 200));
        f
    }

    #[test]
    fn ids_stay_and_velocity_follows() {
        let f0 = scene((50, 200), (300, 240));
        let mut tr = Tracker::new(&f0, f0.bounds());
        let mut next = 0u32;
        let mut id = || {
            next += 1;
            next
        };
        let c0 = tr.first(&f0, &mut id);
        assert_eq!(c0.put.len(), 2, "{c0:?}");
        let red = c0.put.iter().find(|t| t.colour == "red").unwrap().n;
        let purple = c0.put.iter().find(|t| t.colour == "purple").unwrap().n;
        let mut prev = f0;
        for step in 1..=5 {
            let p = (50 + step * 6, 200 - step * 2);
            let e = (300 - step * 4, 240);
            let f = scene(p, e);
            let dirty = crate::frame::tile_diff(&prev, &f, 8);
            let ch = tr.update(&f, &dirty, &mut id);
            assert!(ch.gone.is_empty(), "step {step}: {ch:?}");
            prev = f;
        }
        let r = tr.tracks.iter().find(|t| t.n == red).expect("red kept its id");
        assert!((r.vel.0 - 6.0).abs() < 0.6 && (r.vel.1 + 2.0).abs() < 0.6, "{:?}", r.vel);
        // Without capture times frames are 1/60 s apart: 6 px per frame is 360 px per second.
        assert!(
            (r.vel_s.0 - 360.0).abs() < 36.0 && (r.vel_s.1 + 120.0).abs() < 24.0,
            "{:?}",
            r.vel_s
        );
        assert_eq!(r.rgb, 0xdc2828);
        let ahead = r.predict(r.seen_us + 500_000);
        assert!((ahead.x - r.rect.x - 180).abs() <= 18, "{ahead:?}");
        let p = tr.tracks.iter().find(|t| t.n == purple).expect("purple kept its id");
        assert!((p.vel.0 + 4.0).abs() < 0.6, "{:?}", p.vel);
        assert_eq!(tr.tracks.len(), 2);
    }
}
