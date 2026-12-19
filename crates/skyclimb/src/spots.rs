//! Finding things in a picture the model already has, locally and exactly: `find` window cN with
//! name "dot", "blob red", "blob #e03030", "shapes" or "colour X,Y". Centres are picture pixels with
//! sub-pixel accuracy (each pixel weighted by how far its colour is from the background, so the
//! soft edge of a drawn dot counts for what it shows), ready to pass as a gesture's ref.
//!
//! Pure: a bitmap in, text out. The pixels are the ones the picture was made from (`vision` keeps
//! them with the capture), so what is found is exactly what the model was shown.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::png::Bitmap;

/// A pixel counts as "not background" past this colour distance (sum of channel differences).
const FG: i32 = 60;
/// A colour matches a hex colour within this distance.
const NEAR: i32 = 70;

fn rgb(b: &Bitmap, x: u32, y: u32) -> (i32, i32, i32) {
    let i = (y as usize * b.w as usize + x as usize) * 4;
    (b.px[i + 2] as i32, b.px[i + 1] as i32, b.px[i] as i32)
}

fn dist(a: (i32, i32, i32), b: (i32, i32, i32)) -> i32 {
    (a.0 - b.0).abs() + (a.1 - b.1).abs() + (a.2 - b.2).abs()
}

fn hex(c: (i32, i32, i32)) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

/// The most common colour (5 bits a channel), averaged over its bucket: the background.
pub fn background(b: &Bitmap) -> (i32, i32, i32) {
    let mut count: HashMap<u16, (u32, i64, i64, i64)> = HashMap::new();
    let step = ((b.w as u64 * b.h as u64) / 200_000).max(1) as usize;
    for p in b.px.as_chunks::<4>().0.iter().step_by(step) {
        let key = ((p[2] as u16 >> 3) << 10) | ((p[1] as u16 >> 3) << 5) | (p[0] as u16 >> 3);
        let e = count.entry(key).or_insert((0, 0, 0, 0));
        e.0 += 1;
        e.1 += p[2] as i64;
        e.2 += p[1] as i64;
        e.3 += p[0] as i64;
    }
    count
        .values()
        .max_by_key(|e| e.0)
        .map(|e| ((e.1 / e.0 as i64) as i32, (e.2 / e.0 as i64) as i32, (e.3 / e.0 as i64) as i32))
        .unwrap_or((255, 255, 255))
}

/// HSV of an RGB colour: hue in degrees, saturation and value 0..1.
fn hsv(c: (i32, i32, i32)) -> (f64, f64, f64) {
    let (r, g, b) = (c.0 as f64 / 255.0, c.1 as f64 / 255.0, c.2 as f64 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if max == 0.0 { 0.0 } else { d / max }, max)
}

/// A colour's plain name.
pub fn name_of(c: (i32, i32, i32)) -> &'static str {
    let (h, s, v) = hsv(c);
    if v < 0.2 {
        return "black";
    }
    if s < 0.15 {
        return if v > 0.85 { "white" } else { "gray" };
    }
    match h {
        h if !(15.0..345.0).contains(&h) => "red",
        h if h < 40.0 => "orange",
        h if h < 70.0 => "yellow",
        h if h < 165.0 => "green",
        h if h < 195.0 => "cyan",
        h if h < 255.0 => "blue",
        h if h < 290.0 => "purple",
        _ => "pink",
    }
}

const NAMES: &[&str] = &[
    "black", "white", "gray", "grey", "red", "orange", "yellow", "green", "cyan", "blue", "purple", "pink",
];

/// Whether one colour is the one asked for.
type ColourTest = Box<dyn Fn((i32, i32, i32)) -> bool>;

/// A test for "this pixel is that colour": a name, or #rrggbb within NEAR.
fn matcher(what: &str) -> Result<ColourTest, String> {
    let w = what.trim().to_ascii_lowercase();
    if let Some(h) = w.strip_prefix('#')
        && h.len() == 6
        && let Ok(v) = u32::from_str_radix(h, 16)
    {
        let t = ((v >> 16) as i32 & 255, (v >> 8) as i32 & 255, v as i32 & 255);
        return Ok(Box::new(move |c| dist(c, t) <= NEAR));
    }
    let w = if w == "grey" { "gray".to_string() } else { w };
    if !NAMES.contains(&w.as_str()) {
        return Err(format!("{what:?}: a colour is a name ({}) or #rrggbb", NAMES.join(", ")));
    }
    Ok(Box::new(move |c| name_of(c) == w))
}

/// One connected region.
#[derive(Debug, Clone)]
pub struct Region {
    pub area: usize,
    pub bbox: [u32; 4],
    /// Weighted centre, picture pixels (pixel centres at +0.5 are not added: pixel (x, y) is x, y).
    pub cx: f64,
    pub cy: f64,
    pub colour: (i32, i32, i32),
}

impl Region {
    fn w(&self) -> u32 {
        self.bbox[2] - self.bbox[0] + 1
    }
    fn h(&self) -> u32 {
        self.bbox[3] - self.bbox[1] + 1
    }
    /// Area over the bounding ellipse's area: about 1 for a disc, lower for rings and lines.
    pub fn roundness(&self) -> f64 {
        let ell = std::f64::consts::PI / 4.0 * self.w() as f64 * self.h() as f64;
        (self.area as f64 / ell).min(1.0)
    }
}

/// 8-connected regions of pixels where `inside` holds (the largest 64 are kept).
fn regions(b: &Bitmap, inside: &dyn Fn(u32, u32) -> bool) -> Vec<Region> {
    let (w, h) = (b.w as usize, b.h as usize);
    let mut seen = vec![false; w * h];
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for y0 in 0..h {
        for x0 in 0..w {
            if seen[y0 * w + x0] || !inside(x0 as u32, y0 as u32) {
                continue;
            }
            seen[y0 * w + x0] = true;
            stack.push((x0, y0));
            let mut area = 0usize;
            let mut bbox = [x0 as u32, y0 as u32, x0 as u32, y0 as u32];
            let mut sum = (0i64, 0i64, 0i64);
            while let Some((x, y)) = stack.pop() {
                area += 1;
                bbox = [
                    bbox[0].min(x as u32),
                    bbox[1].min(y as u32),
                    bbox[2].max(x as u32),
                    bbox[3].max(y as u32),
                ];
                let c = rgb(b, x as u32, y as u32);
                sum = (sum.0 + c.0 as i64, sum.1 + c.1 as i64, sum.2 + c.2 as i64);
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                        if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                            continue;
                        }
                        let k = ny as usize * w + nx as usize;
                        if !seen[k] && inside(nx as u32, ny as u32) {
                            seen[k] = true;
                            stack.push((nx as usize, ny as usize));
                        }
                    }
                }
            }
            let n = area as i64;
            out.push(Region {
                area,
                bbox,
                cx: 0.0,
                cy: 0.0,
                colour: ((sum.0 / n) as i32, (sum.1 / n) as i32, (sum.2 / n) as i32),
            });
        }
    }
    out.sort_by_key(|r| std::cmp::Reverse(r.area));
    out.truncate(64);
    out
}

/// The centre of a region weighted by each pixel's distance from the background, over its box
/// grown by two pixels (the anti-aliased rim counts for its share). Pixels of other regions in the
/// box are left out by only counting those nearer the region's colour than the background.
fn weighted_centre(b: &Bitmap, r: &mut Region, bg: (i32, i32, i32)) {
    let full = dist(r.colour, bg).max(1) as f64;
    let (mut sw, mut sx, mut sy) = (0.0, 0.0, 0.0);
    let x0 = r.bbox[0].saturating_sub(2);
    let y0 = r.bbox[1].saturating_sub(2);
    let x1 = (r.bbox[2] + 2).min(b.w - 1);
    let y1 = (r.bbox[3] + 2).min(b.h - 1);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let c = rgb(b, x, y);
            let to_bg = dist(c, bg) as f64;
            if dist(c, r.colour) as f64 > full + 8.0 {
                continue;
            }
            let wgt = (to_bg / full).clamp(0.0, 1.0);
            sw += wgt;
            sx += wgt * x as f64;
            sy += wgt * y as f64;
        }
    }
    if sw > 0.0 {
        r.cx = sx / sw;
        r.cy = sy / sw;
    } else {
        r.cx = (r.bbox[0] + r.bbox[2]) as f64 / 2.0;
        r.cy = (r.bbox[1] + r.bbox[3]) as f64 / 2.0;
    }
}

fn line(r: &Region) -> String {
    format!(
        "{:.1},{:.1} size {}x{} area {} {} {} round {:.0}%",
        r.cx,
        r.cy,
        r.w(),
        r.h(),
        r.area,
        name_of(r.colour),
        hex(r.colour),
        r.roundness() * 100.0
    )
}

/// "X,Y" picture point.
fn point(s: &str) -> Result<(f64, f64), String> {
    let (a, b) = s.split_once(',').ok_or_else(|| format!("{s:?}: a picture point is X,Y"))?;
    Ok((
        a.trim().parse().map_err(|_| format!("{s:?}: a picture point is X,Y"))?,
        b.trim().parse().map_err(|_| format!("{s:?}: a picture point is X,Y"))?,
    ))
}

/// Answers one query on picture `cap` (its label) with pixels `b`.
pub fn find(b: &Bitmap, cap: &str, query: &str) -> Result<String, String> {
    if b.w == 0 || b.h == 0 {
        return Err("the picture is empty".into());
    }
    let q = query.trim();
    let mut words = q.split_whitespace();
    let head = words.next().unwrap_or_default().to_ascii_lowercase();
    let rest: Vec<&str> = words.collect();
    let bg = background(b);
    let mut out = String::new();
    match head.as_str() {
        "colour" | "color" => {
            let (x, y) = point(&rest.join(""))?;
            let (x, y) = (x.round() as i64, y.round() as i64);
            if x < 0 || y < 0 || x >= b.w as i64 || y >= b.h as i64 {
                return Err(format!("{x},{y} is outside {cap} ({}x{})", b.w, b.h));
            }
            // A 3x3 average, so one anti-aliased pixel does not decide it.
            let (mut s, mut n) = ((0, 0, 0), 0);
            for yy in (y - 1).max(0)..=(y + 1).min(b.h as i64 - 1) {
                for xx in (x - 1).max(0)..=(x + 1).min(b.w as i64 - 1) {
                    let c = rgb(b, xx as u32, yy as u32);
                    s = (s.0 + c.0, s.1 + c.1, s.2 + c.2);
                    n += 1;
                }
            }
            let c = (s.0 / n, s.1 / n, s.2 / n);
            let one = rgb(b, x as u32, y as u32);
            let _ = writeln!(
                out,
                "{cap} {x},{y}: {} {} (that pixel {}; rgb {},{},{})",
                name_of(c),
                hex(c),
                hex(one),
                c.0,
                c.1,
                c.2
            );
        }
        "dot" | "shape" | "shapes" => {
            let near = match rest.as_slice() {
                ["near", p] => Some(point(p)?),
                [] => None,
                _ => return Err(format!("{head} [near X,Y]")),
            };
            let mut rs = regions(b, &|x, y| dist(rgb(b, x, y), bg) > FG);
            let total = b.w as usize * b.h as usize;
            for r in rs.iter_mut() {
                weighted_centre(b, r, bg);
            }
            if head == "shapes" {
                let _ = writeln!(
                    out,
                    "{cap} background {} {}; the largest shapes (centre in picture pixels):",
                    name_of(bg),
                    hex(bg)
                );
                for r in rs.iter().filter(|r| r.area >= 4).take(8) {
                    let _ = writeln!(out, "  {}", line(r));
                }
                if rs.is_empty() {
                    out.push_str("  none: the picture is one colour\n");
                }
                return Ok(out);
            }
            // A dot: small, filled and round; "shape": any region, nearest first.
            let want_dot = head == "dot";
            let (cx, cy) = near.unwrap_or((b.w as f64 / 2.0, b.h as f64 / 2.0));
            let mut c: Vec<&Region> = rs
                .iter()
                .filter(|r| r.area >= 4 && r.area * 4 <= total)
                .filter(|r| {
                    !want_dot || (r.roundness() >= 0.6 && (0.6..=1.67).contains(&(r.w() as f64 / r.h() as f64)) && r.area * 50 <= total)
                })
                .collect();
            c.sort_by(|a, b| {
                let da = (a.cx - cx).hypot(a.cy - cy);
                let db = (b.cx - cx).hypot(b.cy - cy);
                da.total_cmp(&db)
            });
            let Some(best) = c.first() else {
                return Err(format!("no {head} found in {cap} (background {})", hex(bg)));
            };
            let _ = writeln!(out, "{cap} {head} centre {:.1},{:.1}: {}", best.cx, best.cy, line(best));
            if c.len() > 1 {
                let others: Vec<String> = c.iter().skip(1).take(3).map(|r| format!("{:.1},{:.1}", r.cx, r.cy)).collect();
                let _ = writeln!(out, "  also: {}", others.join("; "));
            }
        }
        "blob" => {
            let colour = rest.join(" ");
            let is = matcher(&colour)?;
            let mut rs = regions(b, &|x, y| is(rgb(b, x, y)));
            let Some(r) = rs.first_mut() else {
                return Err(format!("no {colour} in {cap}"));
            };
            // Binary weights inside the colour: the centre of the blob as matched.
            let (mut sx, mut sy, mut n) = (0.0, 0.0, 0.0);
            for y in r.bbox[1]..=r.bbox[3] {
                for x in r.bbox[0]..=r.bbox[2] {
                    if is(rgb(b, x, y)) {
                        sx += x as f64;
                        sy += y as f64;
                        n += 1.0;
                    }
                }
            }
            r.cx = sx / n;
            r.cy = sy / n;
            let r = r.clone();
            let _ = writeln!(out, "{cap} largest {colour} centre {:.1},{:.1}: {}", r.cx, r.cy, line(&r));
            if rs.len() > 1 {
                let _ = writeln!(out, "  {} more {colour} region(s), the next {} px", rs.len() - 1, rs[1].area);
            }
        }
        _ => {
            return Err(format!(
                "on a picture, find name is: dot [near X,Y], shape [near X,Y], shapes, blob COLOUR (name or #rrggbb), colour X,Y; got {q:?}"
            ));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A white picture with an anti-aliased disc of `colour` at (cx, cy), radius r.
    fn disc(w: u32, h: u32, cx: f64, cy: f64, r: f64, colour: (u8, u8, u8)) -> Bitmap {
        let mut b = Bitmap::new(w, h);
        for y in 0..h {
            for x in 0..w {
                // Coverage by 4x4 supersampling.
                let mut cov = 0.0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let px = x as f64 - 0.5 + (sx as f64 + 0.5) / 4.0;
                        let py = y as f64 - 0.5 + (sy as f64 + 0.5) / 4.0;
                        if (px - cx).hypot(py - cy) <= r {
                            cov += 1.0 / 16.0;
                        }
                    }
                }
                let mix = |c: u8| (255.0 * (1.0 - cov) + c as f64 * cov).round() as u8;
                let i = ((y * w + x) * 4) as usize;
                b.px[i] = mix(colour.2);
                b.px[i + 1] = mix(colour.1);
                b.px[i + 2] = mix(colour.0);
            }
        }
        b
    }

    fn centre(out: &str, word: &str) -> (f64, f64) {
        let s = out.split(word).nth(1).unwrap().trim_start();
        let p = s.split(':').next().unwrap();
        let (a, b) = p.split_once(',').unwrap();
        (a.parse().unwrap(), b.parse().unwrap())
    }

    #[test]
    fn a_dot_is_found_to_a_tenth_of_a_pixel() {
        for &(cx, cy, r) in &[(200.3, 150.7, 6.0), (61.55, 90.25, 3.5), (320.0, 240.0, 10.0)] {
            let b = disc(400, 300, cx, cy, r, (20, 20, 20));
            let out = find(&b, "c1", "dot").unwrap();
            let (x, y) = centre(&out, "centre");
            assert!((x - cx).abs() < 0.1 && (y - cy).abs() < 0.1, "{cx},{cy} r{r}: {out}");
        }
    }

    #[test]
    fn blobs_by_colour_and_shapes() {
        let mut b = disc(300, 200, 80.0, 60.0, 12.0, (220, 30, 30));
        let blue = disc(300, 200, 220.0, 140.0, 20.0, (30, 60, 220));
        // Paste the blue disc in.
        for (i, p) in blue.px.as_chunks::<4>().0.iter().enumerate() {
            if p[0] != 255 || p[1] != 255 || p[2] != 255 {
                b.px[i * 4..i * 4 + 4].copy_from_slice(p);
            }
        }
        let out = find(&b, "c2", "blob red").unwrap();
        let (x, y) = centre(&out, "centre");
        assert!((x - 80.0).abs() < 0.5 && (y - 60.0).abs() < 0.5, "{out}");
        let out = find(&b, "c2", "blob #1e3cdc").unwrap();
        let (x, y) = centre(&out, "centre");
        assert!((x - 220.0).abs() < 0.5 && (y - 140.0).abs() < 0.5, "{out}");
        let out = find(&b, "c2", "shapes").unwrap();
        assert!(
            out.contains("blue") && out.contains("red") && out.contains("background white"),
            "{out}"
        );
        let out = find(&b, "c2", "dot near 70,50").unwrap();
        assert!(out.contains("red"), "{out}");
        let out = find(&b, "c2", "colour 220,140").unwrap();
        assert!(out.contains("blue #1e3cdc"), "{out}");
        assert!(find(&b, "c2", "blob mauve").is_err());
        assert!(find(&b, "c2", "blob green").is_err());
        assert!(find(&b, "c2", "colour 999,1").is_err());
        assert!(find(&b, "c2", "teapot").is_err());
    }

    #[test]
    fn colour_names() {
        assert_eq!(name_of((250, 250, 250)), "white");
        assert_eq!(name_of((10, 10, 10)), "black");
        assert_eq!(name_of((128, 128, 128)), "gray");
        assert_eq!(name_of((230, 20, 20)), "red");
        assert_eq!(name_of((20, 200, 40)), "green");
        assert_eq!(name_of((30, 60, 220)), "blue");
        assert_eq!(name_of((250, 220, 20)), "yellow");
    }
}
