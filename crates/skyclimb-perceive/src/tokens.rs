//! A token estimate for scene text, close to o200k-style BPE counts on this format (calibrated on
//! the lines measured with tiktoken in the research; Claude's tokenizer runs 10 to 20% higher).
//! It is a budget guard, not a tokenizer.

/// Estimated tokens in `s`.
pub fn estimate(s: &str) -> usize {
    let b = s.as_bytes();
    let mut n = 0usize;
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        if c == b' ' {
            // A space joins the token that follows it.
            i += 1;
            continue;
        }
        if c == b'\n' {
            n += 1;
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() {
            let s0 = i;
            while i < b.len() && b[i].is_ascii_alphabetic() {
                i += 1;
            }
            let len = i - s0;
            n += if len <= 7 { 1 } else { len.div_ceil(5) };
            continue;
        }
        if c.is_ascii_digit() {
            let s0 = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            n += (i - s0).div_ceil(3);
            continue;
        }
        if c >= 0x80 {
            // Non-ASCII: roughly one token per character.
            let s0 = i;
            i += 1;
            while i < b.len() && (b[i] & 0xc0) == 0x80 {
                i += 1;
            }
            let _ = s0;
            n += 1;
            continue;
        }
        // Punctuation: pairs such as `="`, `"@` or `->` often merge.
        i += 1;
        if i < b.len() && b[i].is_ascii_punctuation() && b[i] != b'"' {
            i += 1;
        }
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines with their o200k_base counts from the research (`results\tok_samples.txt`).
    const SAMPLES: &[(usize, &str)] = &[
        (16, "~e37 edit \"Location\" = \"Mumbai office 2nd f\""),
        (14, "~e8 checkbox \"Allow editing\" [on]->[off]"),
        (
            32,
            "scrolled e30..e43 (table \"Files\") by 1 row | +e82 \"Interview questions\" @350,624 | -e27",
        ),
        (17, "s25 sprite red 41x65 @868,774 v+12,+4"),
    ];

    #[test]
    fn close_to_measured_counts() {
        let (mut est, mut real) = (0, 0);
        for (want, line) in SAMPLES {
            let got = estimate(line);
            let lo = want * 6 / 10;
            let hi = want * 15 / 10;
            assert!(got >= lo && got <= hi, "{line:?}: estimated {got}, measured {want}");
            est += got;
            real += want;
        }
        let ratio = est as f32 / real as f32;
        assert!((0.8..=1.25).contains(&ratio), "overall ratio {ratio}");
    }
}
