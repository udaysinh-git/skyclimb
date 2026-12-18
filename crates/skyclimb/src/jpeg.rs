//! Baseline JPEG for screen pictures: YCbCr with 4:2:0 chroma, the standard quantisation tables
//! scaled by quality, the standard Huffman tables, and the AAN floating-point DCT. A screen picture at
//! 1280 px is a few hundred KB as PNG and about a tenth of that as JPEG, for the same model token cost.
//! Pure data in, data out, so it is unit tested.

use crate::png::Bitmap;

/// Natural (row-major) index to zigzag position.
const ZIGZAG: [usize; 64] = [
    0, 1, 5, 6, 14, 15, 27, 28, 2, 4, 7, 13, 16, 26, 29, 42, 3, 8, 12, 17, 25, 30, 41, 43, 9, 11, 18, 24, 31, 40, 44, 53, 10, 19, 23, 32,
    39, 45, 52, 54, 20, 22, 33, 38, 46, 51, 55, 60, 21, 34, 37, 47, 50, 56, 59, 61, 35, 36, 48, 49, 57, 58, 62, 63,
];

/// Annex K luminance and chrominance quantisation tables, natural order.
const YQT: [u32; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22,
    37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];
const CQT: [u32; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// AAN scale factors (times 2*sqrt 2) for the descale folded into quantisation.
const AASF: [f32; 8] = [
    1.0 * 2.828_427,
    1.387_039_8 * 2.828_427,
    1.306_563 * 2.828_427,
    1.175_875_6 * 2.828_427,
    1.0 * 2.828_427,
    0.785_694_96 * 2.828_427,
    0.541_196_1 * 2.828_427,
    0.275_899_38 * 2.828_427,
];

/// Annex K Huffman tables: code counts per length 1..=16, then the symbols.
const DC_Y_COUNTS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_C_COUNTS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_VALUES: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_Y_COUNTS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_Y_VALUES: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91,
    0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a,
    0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53,
    0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79,
    0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9,
    0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2,
    0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];
const AC_C_COUNTS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const AC_C_VALUES: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14,
    0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17,
    0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a,
    0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78,
    0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3,
    0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7,
    0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2,
    0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

/// (code, length) per symbol, from the counts and symbols (Annex C).
fn codes(counts: &[u8; 16], values: &[u8]) -> [(u16, u8); 256] {
    let mut t = [(0u16, 0u8); 256];
    let (mut code, mut k) = (0u16, 0usize);
    for (i, &n) in counts.iter().enumerate() {
        for _ in 0..n {
            t[values[k] as usize] = (code, i as u8 + 1);
            code += 1;
            k += 1;
        }
        code <<= 1;
    }
    t
}

struct Bits {
    out: Vec<u8>,
    buf: u32,
    n: u32,
}

impl Bits {
    fn put(&mut self, code: u16, len: u8) {
        self.n += len as u32;
        self.buf |= (code as u32) << (24 - self.n);
        while self.n >= 8 {
            let c = ((self.buf >> 16) & 0xFF) as u8;
            self.out.push(c);
            if c == 0xFF {
                self.out.push(0);
            }
            self.buf <<= 8;
            self.n -= 8;
        }
    }
}

/// The magnitude category and the value bits of a coefficient.
fn category(v: i32) -> (u16, u8) {
    let a = v.unsigned_abs();
    let n = (32 - a.leading_zeros()) as u8;
    let bits = if v < 0 { v - 1 } else { v };
    ((bits & ((1 << n) - 1)) as u16, n)
}

/// One 1-D AAN DCT over 8 values `stride` apart, in place.
fn dct8(d: &mut [f32; 64], o: usize, stride: usize) {
    let g = |i: usize| o + i * stride;
    let (d0, d1, d2, d3, d4, d5, d6, d7) = (d[g(0)], d[g(1)], d[g(2)], d[g(3)], d[g(4)], d[g(5)], d[g(6)], d[g(7)]);
    let (t0, t7, t1, t6, t2, t5, t3, t4) = (d0 + d7, d0 - d7, d1 + d6, d1 - d6, d2 + d5, d2 - d5, d3 + d4, d3 - d4);
    let (t10, t13, t11, t12) = (t0 + t3, t0 - t3, t1 + t2, t1 - t2);
    d[g(0)] = t10 + t11;
    d[g(4)] = t10 - t11;
    let z1 = (t12 + t13) * 0.707_106_77;
    d[g(2)] = t13 + z1;
    d[g(6)] = t13 - z1;
    let (t10, t11, t12) = (t4 + t5, t5 + t6, t6 + t7);
    let z5 = (t10 - t12) * 0.382_683_43;
    let z2 = t10 * 0.541_196_1 + z5;
    let z4 = t12 * 1.306_563 + z5;
    let z3 = t11 * 0.707_106_77;
    let (z11, z13) = (t7 + z3, t7 - z3);
    d[g(5)] = z13 + z2;
    d[g(3)] = z13 - z2;
    d[g(1)] = z11 + z4;
    d[g(7)] = z11 - z4;
}

/// DCT, quantise and entropy-code one 8x8 block. Returns its DC for the next block's difference.
fn block(bits: &mut Bits, d: &mut [f32; 64], fd: &[f32; 64], dc0: i32, dc: &[(u16, u8); 256], ac: &[(u16, u8); 256]) -> i32 {
    for r in 0..8 {
        dct8(d, r * 8, 1);
    }
    for c in 0..8 {
        dct8(d, c, 8);
    }
    let mut q = [0i32; 64];
    for (j, v) in d.iter().enumerate() {
        q[ZIGZAG[j]] = (v * fd[j]).round() as i32;
    }
    let diff = q[0] - dc0;
    let (v, n) = category(diff);
    bits.put(dc[n as usize].0, dc[n as usize].1);
    if n > 0 {
        bits.put(v, n);
    }
    let last = (1..64).rev().find(|&i| q[i] != 0).unwrap_or(0);
    let mut run = 0usize;
    for &c in &q[1..=last] {
        if c == 0 {
            run += 1;
            continue;
        }
        while run >= 16 {
            bits.put(ac[0xF0].0, ac[0xF0].1);
            run -= 16;
        }
        let (v, n) = category(c);
        let sym = (run << 4) | n as usize;
        bits.put(ac[sym].0, ac[sym].1);
        bits.put(v, n);
        run = 0;
    }
    if last != 63 {
        bits.put(ac[0].0, ac[0].1);
    }
    q[0]
}

fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.extend_from_slice(&[0xFF, marker]);
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(body);
}

/// Encodes a BGRX bitmap (alpha ignored) as baseline JPEG at `quality` 1..=100.
pub fn encode(b: &Bitmap, quality: u8) -> Vec<u8> {
    let (w, h) = (b.w as usize, b.h as usize);
    let q = quality.clamp(1, 100) as u32;
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut ytab = [0u8; 64];
    let mut ctab = [0u8; 64];
    for i in 0..64 {
        ytab[ZIGZAG[i]] = ((YQT[i] * scale + 50) / 100).clamp(1, 255) as u8;
        ctab[ZIGZAG[i]] = ((CQT[i] * scale + 50) / 100).clamp(1, 255) as u8;
    }
    let mut fy = [0f32; 64];
    let mut fc = [0f32; 64];
    for (r, ar) in AASF.iter().enumerate() {
        for (c, ac) in AASF.iter().enumerate() {
            let k = r * 8 + c;
            fy[k] = 1.0 / (ytab[ZIGZAG[k]] as f32 * ar * ac);
            fc[k] = 1.0 / (ctab[ZIGZAG[k]] as f32 * ar * ac);
        }
    }
    let mut out = Vec::with_capacity(w * h / 4 + 1024);
    out.extend_from_slice(&[0xFF, 0xD8]);
    segment(&mut out, 0xE0, &[b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0]);
    let mut dqt = vec![0u8];
    dqt.extend_from_slice(&ytab);
    dqt.push(1);
    dqt.extend_from_slice(&ctab);
    segment(&mut out, 0xDB, &dqt);
    let (hb, wb) = ((h as u16).to_be_bytes(), (w as u16).to_be_bytes());
    segment(
        &mut out,
        0xC0,
        &[8, hb[0], hb[1], wb[0], wb[1], 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1],
    );
    let mut dht = Vec::new();
    for (class, counts, values) in [
        (0x00u8, &DC_Y_COUNTS, &DC_VALUES[..]),
        (0x10, &AC_Y_COUNTS, &AC_Y_VALUES[..]),
        (0x01, &DC_C_COUNTS, &DC_VALUES[..]),
        (0x11, &AC_C_COUNTS, &AC_C_VALUES[..]),
    ] {
        dht.push(class);
        dht.extend_from_slice(counts);
        dht.extend_from_slice(values);
    }
    segment(&mut out, 0xC4, &dht);
    segment(&mut out, 0xDA, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);
    let (dcy, acy) = (codes(&DC_Y_COUNTS, &DC_VALUES), codes(&AC_Y_COUNTS, &AC_Y_VALUES));
    let (dcc, acc) = (codes(&DC_C_COUNTS, &DC_VALUES), codes(&AC_C_COUNTS, &AC_C_VALUES));
    let mut bits = Bits { out, buf: 0, n: 0 };
    let (mut py, mut pcb, mut pcr) = (0i32, 0i32, 0i32);
    // One 16x16 MCU at a time: four luminance blocks and one of each chroma, averaged 2x2. Pixels
    // past the right or bottom edge repeat the last column or row.
    let mut ys = [0f32; 256];
    let mut cbs = [0f32; 256];
    let mut crs = [0f32; 256];
    for my in (0..h.max(1)).step_by(16) {
        for mx in (0..w.max(1)).step_by(16) {
            for r in 0..16 {
                let y = (my + r).min(h.saturating_sub(1));
                let row = y * w * 4;
                for c in 0..16 {
                    let x = (mx + c).min(w.saturating_sub(1));
                    let i = row + x * 4;
                    let (bl, g, rd) = if b.px.len() > i + 2 {
                        (b.px[i] as f32, b.px[i + 1] as f32, b.px[i + 2] as f32)
                    } else {
                        (0.0, 0.0, 0.0)
                    };
                    let k = r * 16 + c;
                    ys[k] = 0.299 * rd + 0.587 * g + 0.114 * bl - 128.0;
                    cbs[k] = -0.168_736 * rd - 0.331_264 * g + 0.5 * bl;
                    crs[k] = 0.5 * rd - 0.418_688 * g - 0.081_312 * bl;
                }
            }
            for (oy, ox) in [(0, 0), (0, 8), (8, 0), (8, 8)] {
                let mut d = [0f32; 64];
                for r in 0..8 {
                    d[r * 8..r * 8 + 8].copy_from_slice(&ys[(oy + r) * 16 + ox..(oy + r) * 16 + ox + 8]);
                }
                py = block(&mut bits, &mut d, &fy, py, &dcy, &acy);
            }
            for (src, prev) in [(&cbs, &mut pcb), (&crs, &mut pcr)] {
                let mut d = [0f32; 64];
                for r in 0..8 {
                    for c in 0..8 {
                        let k = r * 32 + c * 2;
                        d[r * 8 + c] = (src[k] + src[k + 1] + src[k + 16] + src[k + 17]) * 0.25;
                    }
                }
                *prev = block(&mut bits, &mut d, &fc, *prev, &dcc, &acc);
            }
        }
    }
    bits.put(0x7F, 7);
    let mut out = bits.out;
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(w: u32, h: u32) -> Bitmap {
        let mut b = Bitmap::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                // A gradient, a flat red patch and thin dark lines, like a screen.
                let (mut r, mut g, mut bl) = ((x * 255 / w) as u8, (y * 255 / h) as u8, 200u8);
                if (40..90).contains(&x) && (30..70).contains(&y) {
                    (r, g, bl) = (220, 30, 30);
                }
                if y % 23 == 0 {
                    (r, g, bl) = (20, 20, 20);
                }
                b.px[i..i + 4].copy_from_slice(&[bl, g, r, 255]);
            }
        }
        b
    }

    #[test]
    fn huffman_tables_are_complete() {
        let sum = |c: &[u8; 16]| c.iter().map(|&n| n as usize).sum::<usize>();
        assert_eq!(sum(&DC_Y_COUNTS), 12);
        assert_eq!(sum(&DC_C_COUNTS), 12);
        assert_eq!(sum(&AC_Y_COUNTS), AC_Y_VALUES.len());
        assert_eq!(sum(&AC_C_COUNTS), AC_C_VALUES.len());
        // Every symbol an encoder may need has a code: EOB, ZRL and every (run, size) pair.
        for t in [codes(&AC_Y_COUNTS, &AC_Y_VALUES), codes(&AC_C_COUNTS, &AC_C_VALUES)] {
            for run in 0..16 {
                for size in 1..=10 {
                    assert!(t[(run << 4) | size].1 > 0, "run {run} size {size}");
                }
            }
            assert!(t[0].1 > 0 && t[0xF0].1 > 0);
        }
        // Zigzag is a permutation.
        let mut seen = [false; 64];
        for &z in &ZIGZAG {
            seen[z] = true;
        }
        assert!(seen.iter().all(|&s| s));
    }

    #[test]
    fn categories() {
        assert_eq!(category(0), (0, 0));
        assert_eq!(category(1), (1, 1));
        assert_eq!(category(-1), (0, 1));
        assert_eq!(category(5), (5, 3));
        assert_eq!(category(-5), (2, 3));
        assert_eq!(category(1023), (1023, 10));
    }

    #[test]
    fn a_picture_is_a_well_formed_jpeg() {
        // Odd sizes exercise the edge padding.
        for (w, h) in [(1, 1), (17, 9), (203, 117)] {
            let j = encode(&picture(w, h), 85);
            assert_eq!(&j[..2], &[0xFF, 0xD8]);
            assert_eq!(&j[j.len() - 2..], &[0xFF, 0xD9]);
            // SOF0 carries the size.
            let sof = j.windows(2).position(|p| p == [0xFF, 0xC0]).expect("SOF0");
            assert_eq!(u16::from_be_bytes([j[sof + 5], j[sof + 6]]) as u32, h);
            assert_eq!(u16::from_be_bytes([j[sof + 7], j[sof + 8]]) as u32, w);
            // No marker inside the entropy-coded data: every 0xFF there is stuffed.
            let sos = j.windows(2).position(|p| p == [0xFF, 0xDA]).expect("SOS");
            let data = &j[sos + 2 + 12..j.len() - 2];
            for (i, p) in data.windows(2).enumerate() {
                if p[0] == 0xFF {
                    assert_eq!(p[1], 0, "unstuffed 0xFF at {i}");
                }
            }
        }
    }

    #[test]
    fn writes_a_sample_when_asked() {
        // SKYCLIMB_SHOTS_DIR set: a sample to open in a viewer or decoder.
        if let Some(d) = std::env::var_os("SKYCLIMB_SHOTS_DIR") {
            let d = std::path::PathBuf::from(d);
            let _ = std::fs::create_dir_all(&d);
            let p = picture(203, 117);
            std::fs::write(d.join("jpeg-sample.jpg"), encode(&p, 85)).unwrap();
            let rgb: Vec<u8> = p.px.chunks(4).flat_map(|c| [c[2], c[1], c[0]]).collect();
            std::fs::write(d.join("jpeg-sample.rgb"), rgb).unwrap();
        }
    }
}
