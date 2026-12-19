//! Growing a dirty rect to the text line or field it touches, so OCR reads whole words and lines
//! (a dirty rect from typing one character covers that character and the caret, nothing more).

use crate::frame::{Frame, dist};
use crate::geom::Rect;

/// Difference from the local background that counts as ink.
const INK: i32 = 40;
/// Regions larger than this are not grown (they already hold whole lines).
const BIG_AREA: i64 = 250_000;
const MAX_W: i32 = 1400;

/// Grows `r` (frame pixels) to the line or field it touches. `known` are boxes found earlier
/// (fields, buttons, checkboxes) in frame pixels: a rect inside one grows to the whole box.
pub fn grow(f: &Frame, r: Rect, known: &[Rect]) -> Rect {
    let b = f.bounds();
    let r = r.clip_to(&b);
    if r.is_empty() {
        return r;
    }
    if let Some(k) = known
        .iter()
        .filter(|k| k.inflate(2, 2).contains(&r) && k.area() < 200_000)
        .min_by_key(|k| k.area())
    {
        return k.clip_to(&b);
    }
    if r.area() > BIG_AREA {
        return r.inflate(2, 2).clip_to(&b);
    }
    let bg = f.border_mode(r.inflate(3, 3).clip_to(&b));
    let ink = |x: i32, y: i32| b.contains_pt(x, y) && dist(f.at(x, y), bg) > INK;
    // A border: a uniform run of ink over the whole span that also continues past both ends of
    // it (a glyph stroke stops where the glyph does; a field's edge does not).
    let row_stats = |y: i32, x0: i32, x1: i32| -> (i32, bool) {
        let mut n = 0;
        let first = f.at(x0, y);
        let mut uniform = true;
        for x in x0..x1 {
            if ink(x, y) {
                n += 1;
            }
            if dist(f.at(x, y), first) > 12 {
                uniform = false;
            }
        }
        let wall = uniform && n >= (x1 - x0) * 9 / 10 && ink(x0 - 3, y) && ink(x1 + 2, y);
        (n, wall)
    };
    let col_stats = |x: i32, y0: i32, y1: i32| -> (i32, bool) {
        let mut n = 0;
        let first = f.at(x, y0);
        let mut uniform = true;
        for y in y0..y1 {
            if ink(x, y) {
                n += 1;
            }
            if dist(f.at(x, y), first) > 12 {
                uniform = false;
            }
        }
        let wall = uniform && n >= (y1 - y0) * 9 / 10 && ink(x, y0 - 3) && ink(x, y1 + 2);
        (n, wall)
    };
    let max_h = (r.h * 3).max(48);
    // Vertical: rows with ink extend the line; a border row stops it.
    let vertical = |x0: i32, x1: i32, mut top: i32, mut bot: i32| -> (i32, i32) {
        while top > b.y && bot - top < max_h {
            let (n, wall) = row_stats(top - 1, x0, x1);
            if n == 0 || wall {
                break;
            }
            top -= 1;
        }
        while bot < b.bottom() && bot - top < max_h {
            let (n, wall) = row_stats(bot, x0, x1);
            if n == 0 || wall {
                break;
            }
            bot += 1;
        }
        (top, bot)
    };
    let (top, bot) = vertical(r.x, r.right(), r.y, r.bottom());
    let h = bot - top;

    // Horizontal: ink columns extend it; gaps up to about a word space are crossed; a border
    // column (a field's edge) stops it.
    let gap_max = (h * 9 / 10).max(6);
    let (mut left, mut right) = (r.x, r.right());
    let mut gap = 0;
    let mut x = r.x - 1;
    while x >= b.x && right - x <= MAX_W {
        let (n, wall) = col_stats(x, top, bot);
        if wall {
            break;
        }
        if n > 0 {
            left = x;
            gap = 0;
        } else {
            gap += 1;
            if gap > gap_max {
                break;
            }
        }
        x -= 1;
    }
    gap = 0;
    x = r.right();
    while x < b.right() && x - left <= MAX_W {
        let (n, wall) = col_stats(x, top, bot);
        if wall {
            break;
        }
        if n > 0 {
            right = x + 1;
            gap = 0;
        } else {
            gap += 1;
            if gap > gap_max {
                break;
            }
        }
        x += 1;
    }
    // Taller glyphs elsewhere on the line.
    let (top, bot) = vertical(left, right, top, bot);
    Rect::ltrb(left, top, right, bot).inflate(2, 2).clip_to(&b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::pack;

    fn page() -> Frame {
        let mut f = Frame::new(400, 120, pack(255, 255, 255));
        // A "line of text": five 6x10 glyph blocks with 3 px gaps, then a big gap, then another word.
        for i in 0..5 {
            f.fill(Rect::new(20 + i * 9, 30, 6, 10), pack(20, 20, 20));
        }
        f.fill(Rect::new(200, 30, 6, 10), pack(20, 20, 20));
        // A field: grey border, white inside, with text.
        let field = Rect::new(20, 70, 200, 30);
        f.fill(field, pack(120, 120, 120));
        f.fill(field.inflate(-1, -1), pack(255, 255, 255));
        for i in 0..3 {
            f.fill(Rect::new(30 + i * 9, 80, 6, 10), pack(20, 20, 20));
        }
        f
    }

    #[test]
    fn grows_to_the_line_not_beyond_a_wide_gap() {
        let f = page();
        // Dirty rect on the third glyph only.
        let g = grow(&f, Rect::new(38, 31, 6, 8), &[]);
        assert!(g.contains(&Rect::new(20, 30, 42, 10)), "{g:?}");
        assert!(g.right() < 200, "crossed the wide gap: {g:?}");
    }

    #[test]
    fn grows_to_a_known_field() {
        let f = page();
        let field = Rect::new(20, 70, 200, 30);
        assert_eq!(grow(&f, Rect::new(48, 80, 8, 10), &[field]), field);
        // Without the box it stays inside the field's border.
        let g = grow(&f, Rect::new(48, 80, 8, 10), &[]);
        assert!(g.contains(&Rect::new(30, 80, 24, 10)) && field.inflate(2, 2).contains(&g), "{g:?}");
    }
}
