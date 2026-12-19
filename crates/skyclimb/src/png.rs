//! Pictures for `snapshot image`: crop, mask, downscale and PNG encoding of a captured window, and
//! base64 for the MCP image block. Pure data in, data out, so all of it is unit tested.
//!
//! Deflate comes from miniz_oxide; the rest (row filters, chunks, CRC-32, base64) is written here.

/// A 32-bit top-down bitmap as GDI hands it over: B, G, R, X per pixel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Bitmap {
    pub fn new(w: u32, h: u32) -> Bitmap {
        Bitmap {
            w,
            h,
            px: vec![0; w as usize * h as usize * 4],
        }
    }

    fn at(&self, x: u32, y: u32) -> usize {
        (y as usize * self.w as usize + x as usize) * 4
    }
}

/// True when every pixel has the same colour (a capture that drew nothing).
pub fn uniform(b: &Bitmap) -> bool {
    let mut it = b.px.as_chunks::<4>().0.iter().map(|p| (p[0], p[1], p[2]));
    match it.next() {
        None => true,
        Some(first) => it.all(|p| p == first),
    }
}

/// Clips `r` (left, top, right, bottom in bitmap pixels) to the bitmap. None when nothing is left.
pub fn clip(b: &Bitmap, r: [i32; 4]) -> Option<[u32; 4]> {
    let l = r[0].clamp(0, b.w as i32);
    let t = r[1].clamp(0, b.h as i32);
    let rr = r[2].clamp(0, b.w as i32);
    let bb = r[3].clamp(0, b.h as i32);
    (rr > l && bb > t).then_some([l as u32, t as u32, rr as u32, bb as u32])
}

/// The part of `b` inside `r`, clipped to the bitmap.
pub fn crop(b: &Bitmap, r: [i32; 4]) -> Option<Bitmap> {
    let [l, t, rr, bb] = clip(b, r)?;
    let mut out = Bitmap::new(rr - l, bb - t);
    let row = (rr - l) as usize * 4;
    for y in t..bb {
        let s = b.at(l, y);
        let d = out.at(0, y - t);
        out.px[d..d + row].copy_from_slice(&b.px[s..s + row]);
    }
    Some(out)
}

/// Paints `r` (bitmap pixels, clipped) a flat mid grey with a darker border, so a masked field reads as masked.
pub fn mask(b: &mut Bitmap, r: [i32; 4]) -> bool {
    let Some([l, t, rr, bb]) = clip(b, r) else { return false };
    for y in t..bb {
        for x in l..rr {
            let edge = x == l || y == t || x + 1 == rr || y + 1 == bb;
            let v = if edge { 96 } else { 160 };
            let i = b.at(x, y);
            b.px[i..i + 3].copy_from_slice(&[v, v, v]);
        }
    }
    true
}

/// Scales down (area average) so the long side is at most `max_side`. Smaller bitmaps are returned as they are.
pub fn downscale(b: &Bitmap, max_side: u32) -> Bitmap {
    let long = b.w.max(b.h);
    if long <= max_side || max_side == 0 || b.w == 0 || b.h == 0 {
        return b.clone();
    }
    let ow = ((b.w as u64 * max_side as u64) / long as u64).max(1) as u32;
    let oh = ((b.h as u64 * max_side as u64) / long as u64).max(1) as u32;
    let mut out = Bitmap::new(ow, oh);
    let span = |o: u32, n: u32, src: u32| {
        let a = (o as u64 * src as u64 / n as u64) as u32;
        let z = (((o + 1) as u64 * src as u64 / n as u64) as u32).max(a + 1).min(src);
        (a, z)
    };
    for oy in 0..oh {
        let (y0, y1) = span(oy, oh, b.h);
        for ox in 0..ow {
            let (x0, x1) = span(ox, ow, b.w);
            let mut sum = [0u32; 3];
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = b.at(x, y);
                    sum[0] += b.px[i] as u32;
                    sum[1] += b.px[i + 1] as u32;
                    sum[2] += b.px[i + 2] as u32;
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            let d = out.at(ox, oy);
            for c in 0..3 {
                out.px[d + c] = ((sum[c] + n / 2) / n) as u8;
            }
            out.px[d + 3] = 255;
        }
    }
    out
}

static CRC_TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();

fn crc32(parts: &[&[u8]]) -> u32 {
    let t = CRC_TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (n, e) in t.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *e = c;
        }
        t
    });
    let mut c = 0xFFFF_FFFFu32;
    for p in parts {
        for &b in *p {
            c = t[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
        }
    }
    c ^ 0xFFFF_FFFF
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i16 + b as i16 - c as i16;
    let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// 8-bit RGB PNG. Each row takes the filter (none, sub, up, paeth) with the smallest sum of absolute
/// residuals, the usual heuristic; then one zlib stream at level 6.
pub fn encode(b: &Bitmap) -> Vec<u8> {
    let (w, h) = (b.w as usize, b.h as usize);
    let stride = w * 3;
    let mut raw = Vec::with_capacity((stride + 1) * h);
    let mut prev = vec![0u8; stride];
    let mut cur = vec![0u8; stride];
    let mut cand = [vec![0u8; stride], vec![0u8; stride], vec![0u8; stride], vec![0u8; stride]];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            cur[x * 3] = b.px[i + 2];
            cur[x * 3 + 1] = b.px[i + 1];
            cur[x * 3 + 2] = b.px[i];
        }
        for i in 0..stride {
            let a = if i >= 3 { cur[i - 3] } else { 0 };
            let up = prev[i];
            let c = if i >= 3 { prev[i - 3] } else { 0 };
            cand[0][i] = cur[i];
            cand[1][i] = cur[i].wrapping_sub(a);
            cand[2][i] = cur[i].wrapping_sub(up);
            cand[3][i] = cur[i].wrapping_sub(paeth(a, up, c));
        }
        let score = |v: &Vec<u8>| v.iter().map(|&x| (x as i8).unsigned_abs() as u64).sum::<u64>();
        let (best, _) = cand
            .iter()
            .enumerate()
            .map(|(k, v)| (k, score(v)))
            .min_by_key(|&(_, s)| s)
            .unwrap_or((0, 0));
        raw.push([0u8, 1, 2, 4][best]);
        raw.extend_from_slice(&cand[best]);
        std::mem::swap(&mut prev, &mut cur);
    }
    let z = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6);
    let mut out = Vec::with_capacity(z.len() + 64);
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&b.w.to_be_bytes());
    ihdr.extend_from_slice(&b.h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

/// Decodes a PNG this module encoded (8-bit RGB, not interlaced, one zlib stream over its IDAT
/// chunks) back to a bitmap; None for anything else (a JPEG, another kind of PNG).
pub fn decode(data: &[u8]) -> Option<Bitmap> {
    let rest = data.strip_prefix(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])?;
    let (mut w, mut h) = (0u32, 0u32);
    let mut z = Vec::new();
    let mut at = 0usize;
    while at + 8 <= rest.len() {
        let len = u32::from_be_bytes(rest[at..at + 4].try_into().ok()?) as usize;
        let kind = &rest[at + 4..at + 8];
        let body = rest.get(at + 8..at + 8 + len)?;
        match kind {
            b"IHDR" => {
                if body.len() != 13 || body[8..13] != [8, 2, 0, 0, 0] {
                    return None;
                }
                w = u32::from_be_bytes(body[0..4].try_into().ok()?);
                h = u32::from_be_bytes(body[4..8].try_into().ok()?);
            }
            b"IDAT" => z.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        at += 12 + len;
    }
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return None;
    }
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&z).ok()?;
    let stride = w as usize * 3;
    if raw.len() != (stride + 1) * h as usize {
        return None;
    }
    let mut out = Bitmap::new(w, h);
    let mut prev = vec![0u8; stride];
    let mut cur = vec![0u8; stride];
    for y in 0..h as usize {
        let row = &raw[y * (stride + 1)..(y + 1) * (stride + 1)];
        let f = row[0];
        for i in 0..stride {
            let a = if i >= 3 { cur[i - 3] } else { 0 };
            let up = prev[i];
            let c = if i >= 3 { prev[i - 3] } else { 0 };
            let x = row[1 + i];
            cur[i] = match f {
                0 => x,
                1 => x.wrapping_add(a),
                2 => x.wrapping_add(up),
                3 => x.wrapping_add(((a as u16 + up as u16) / 2) as u8),
                4 => x.wrapping_add(paeth(a, up, c)),
                _ => return None,
            };
        }
        for x in 0..w as usize {
            let i = (y * w as usize + x) * 4;
            out.px[i + 2] = cur[x * 3];
            out.px[i + 1] = cur[x * 3 + 1];
            out.px[i] = cur[x * 3 + 2];
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    Some(out)
}

/// Standard base64 with padding.
pub fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(A[(n >> 18) as usize & 63] as char);
        s.push(A[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { A[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { A[n as usize & 63] as char } else { '=' });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(w: u32, h: u32) -> Bitmap {
        let mut b = Bitmap::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let i = b.at(x, y);
                let v = if (x / 4 + y / 4) % 2 == 0 { 250 } else { 10 };
                b.px[i..i + 4].copy_from_slice(&[v, (x % 256) as u8, (y % 256) as u8, 0]);
            }
        }
        b
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn crc_of_iend() {
        // The CRC every PNG ends with.
        assert_eq!(crc32(&[b"IEND"]), 0xAE42_6082);
    }

    #[test]
    fn png_round_trips_through_inflate() {
        let b = checker(37, 19);
        let png = encode(&b);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
        // IDAT starts after the signature (8) and IHDR (25).
        let idat_len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&png[41..41 + idat_len]).unwrap();
        let stride = 37 * 3;
        assert_eq!(raw.len(), (stride + 1) * 19);
        // Undo the filters and compare with the source pixels.
        let mut prev = vec![0u8; stride];
        for y in 0..19usize {
            let f = raw[y * (stride + 1)];
            let mut row = raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)].to_vec();
            for i in 0..stride {
                let a = if i >= 3 { row[i - 3] } else { 0 };
                let c = if i >= 3 { prev[i - 3] } else { 0 };
                row[i] = match f {
                    0 => row[i],
                    1 => row[i].wrapping_add(a),
                    2 => row[i].wrapping_add(prev[i]),
                    4 => row[i].wrapping_add(paeth(a, prev[i], c)),
                    _ => panic!("filter {f}"),
                };
            }
            for x in 0..37u32 {
                let s = b.at(x, y as u32);
                assert_eq!(&row[x as usize * 3..x as usize * 3 + 3], &[b.px[s + 2], b.px[s + 1], b.px[s]]);
            }
            prev = row;
        }
    }

    #[test]
    fn crop_mask_and_scale() {
        let b = checker(100, 50);
        let c = crop(&b, [90, 40, 130, 70]).unwrap();
        assert_eq!((c.w, c.h), (10, 10));
        assert!(crop(&b, [200, 0, 300, 10]).is_none());
        let mut m = c.clone();
        assert!(mask(&mut m, [2, 2, 6, 6]));
        assert_eq!(&m.px[m.at(3, 3)..m.at(3, 3) + 3], &[160, 160, 160]);
        assert!(!uniform(&m));
        let big = Bitmap::new(3000, 1200);
        let s = downscale(&big, 1024);
        assert_eq!((s.w, s.h), (1024, 409));
        assert!(uniform(&s));
        assert_eq!(downscale(&c, 1024), c);
    }

    #[test]
    fn our_png_decodes_back_to_its_pixels() {
        let b = checker(37, 19);
        let d = decode(&encode(&b)).unwrap();
        assert_eq!((d.w, d.h), (37, 19));
        for (p, q) in b.px.as_chunks::<4>().0.iter().zip(d.px.as_chunks::<4>().0) {
            assert_eq!(&p[..3], &q[..3]);
        }
        assert!(decode(&[0xFF, 0xD8, 0, 0]).is_none());
        assert!(decode(&encode(&b)[..40]).is_none());
    }
}
