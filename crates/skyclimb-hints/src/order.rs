//! Reading order for tags: the UI Automation tree decides what belongs together (a row, a toolbar, a
//! pane), and geometry decides the order among siblings. Within one container the siblings are ordered
//! by a recursive XY cut: split along the widest clear gap (rows on a tie), then order each part the
//! same way. So a list numbers row by row even when every row has a checkbox, a name and a button,
//! a sidebar is numbered before the content beside it, and a toolbar left to right.

use std::collections::HashMap;

use crate::geom::Rect;

/// Order `items` (node index, rect) for reading. `parents[i]` is node `i`'s parent. Returns positions
/// into `items`, each exactly once.
pub fn reading_order(items: &[(usize, Rect)], parents: &[Option<usize>]) -> Vec<usize> {
    const ROOT: usize = usize::MAX;
    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut seen: HashMap<usize, ()> = HashMap::new();
    let mut item_at: HashMap<usize, Vec<usize>> = HashMap::new();
    for (k, &(n, _)) in items.iter().enumerate() {
        item_at.entry(n).or_default().push(k);
        // Link the chain from this node up to the first node already linked (or the root).
        let mut cur = n;
        let mut steps = 0;
        loop {
            if seen.insert(cur, ()).is_some() {
                break;
            }
            let p = parents.get(cur).copied().flatten().filter(|&p| p < cur && steps < 4096);
            children.entry(p.unwrap_or(ROOT)).or_default().push(cur);
            steps += 1;
            match p {
                Some(p) => cur = p,
                None => break,
            }
        }
    }
    for v in children.values_mut() {
        v.sort_unstable();
    }
    let mut out = Vec::with_capacity(items.len());
    // Iterative post-order over the linked tree: each node returns its ordered items and their bounds.
    enum Frame {
        Enter(usize),
        Exit(usize),
    }
    let mut results: HashMap<usize, (Vec<usize>, Rect)> = HashMap::new();
    let mut stack = vec![Frame::Enter(ROOT)];
    while let Some(f) = stack.pop() {
        match f {
            Frame::Enter(n) => {
                stack.push(Frame::Exit(n));
                if let Some(cs) = children.get(&n) {
                    for &c in cs.iter().rev() {
                        stack.push(Frame::Enter(c));
                    }
                }
            }
            Frame::Exit(n) => {
                let mut units: Vec<(Rect, Vec<usize>)> = Vec::new();
                if let Some(ks) = item_at.get(&n) {
                    for &k in ks {
                        units.push((items[k].1, vec![k]));
                    }
                }
                if let Some(cs) = children.get(&n) {
                    for c in cs {
                        if let Some((v, bb)) = results.remove(c)
                            && !v.is_empty()
                        {
                            units.push((bb, v));
                        }
                    }
                }
                let merged = if units.len() == 1 {
                    units.pop().map(|(r, v)| (v, r)).unwrap_or_default()
                } else {
                    let rects: Vec<Rect> = units.iter().map(|u| u.0).collect();
                    let bb = rects.iter().fold(Rect::default(), |a, r| a.union(r));
                    let mut v = Vec::new();
                    for i in xy_cut(&rects) {
                        v.append(&mut units[i].1);
                    }
                    (v, bb)
                };
                results.insert(n, merged);
            }
        }
    }
    if let Some((v, _)) = results.remove(&ROOT) {
        out = v;
    }
    out
}

/// Extent along the cut axis, shrunk a little so a one or two pixel overlap between neighbours (shared
/// borders) does not hide the gap between them.
fn core(r: &Rect, rows: bool) -> (i32, i32) {
    let (a, b) = if rows { (r.top, r.bottom) } else { (r.left, r.right) };
    let s = ((b - a) / 6).clamp(0, 3);
    (a + s, (b - s).max(a + s))
}

/// Split into bands along one axis. Returns the bands (in order) and the widest gap between them.
fn bands(idx: &[usize], rects: &[Rect], rows: bool) -> (Vec<Vec<usize>>, i32) {
    let mut v = idx.to_vec();
    v.sort_by_key(|&i| {
        let (a, _) = core(&rects[i], rows);
        let other = if rows { rects[i].left } else { rects[i].top };
        (a, other, i)
    });
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut end = i32::MIN;
    let mut widest = i32::MIN;
    for i in v {
        let (a, b) = core(&rects[i], rows);
        if out.is_empty() || a >= end {
            if !out.is_empty() {
                widest = widest.max(a - end);
            }
            out.push(Vec::new());
        }
        if let Some(last) = out.last_mut() {
            last.push(i);
        }
        end = end.max(b);
    }
    (out, widest)
}

/// Order rects for reading by recursive XY cut. Overlapping clusters with no clear gap fall back to
/// lines (by centre height) read left to right.
pub fn xy_cut(rects: &[Rect]) -> Vec<usize> {
    let mut out = Vec::with_capacity(rects.len());
    let mut work: Vec<(Vec<usize>, u32)> = vec![((0..rects.len()).collect(), 0)];
    // Depth-first, keeping order: process the stack from the front.
    while let Some((idx, depth)) = work.pop() {
        if idx.len() <= 1 {
            out.extend(idx);
            continue;
        }
        let (h, hgap) = bands(&idx, rects, true);
        let (v, vgap) = bands(&idx, rects, false);
        let parts = if h.len() > 1 && (v.len() <= 1 || hgap >= vgap) {
            h
        } else if v.len() > 1 {
            v
        } else {
            out.extend(lines(&idx, rects));
            continue;
        };
        if depth > 256 {
            out.extend(lines(&idx, rects));
            continue;
        }
        for p in parts.into_iter().rev() {
            work.push((p, depth + 1));
        }
    }
    out
}

/// Fallback for overlapping rects: group into lines whose centres lie within half the smaller height,
/// top to bottom, each left to right.
fn lines(idx: &[usize], rects: &[Rect]) -> Vec<usize> {
    let mut v = idx.to_vec();
    v.sort_by_key(|&i| (rects[i].center().1, rects[i].left, i));
    let mut out = Vec::with_capacity(v.len());
    let mut line: Vec<usize> = Vec::new();
    let mut base: Option<(i32, i32)> = None;
    for i in v {
        let (cy, h) = (rects[i].center().1, rects[i].height().max(1));
        match base {
            Some((by, bh)) if (cy - by).abs() * 2 <= bh.min(h) => line.push(i),
            _ => {
                line.sort_by_key(|&j| (rects[j].left, j));
                out.append(&mut line);
                line.push(i);
                base = Some((cy, h));
            }
        }
    }
    line.sort_by_key(|&j| (rects[j].left, j));
    out.append(&mut line);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::from_xywh(x, y, w, h)
    }

    #[test]
    fn toolbar_left_to_right_then_rows() {
        let rects = vec![
            r(100, 0, 40, 24),
            r(0, 0, 40, 24),
            r(50, 0, 40, 24),
            r(0, 40, 200, 24),
            r(0, 70, 200, 24),
        ];
        assert_eq!(xy_cut(&rects), vec![1, 2, 0, 3, 4]);
    }

    #[test]
    fn sidebar_before_content() {
        // A sidebar of tight rows and content buttons spread out to its right.
        let mut rects = Vec::new();
        for i in 0..6 {
            rects.push(r(0, 40 + i * 24, 160, 24));
        }
        rects.push(r(200, 30, 80, 30));
        rects.push(r(200, 100, 80, 30));
        let o = xy_cut(&rects);
        assert_eq!(&o[..6], &[0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn rows_stay_rows_when_the_tree_groups_them() {
        // Three rows, each a list item (node 1..=3) holding a checkbox, a name and a button.
        let mut parents = vec![None];
        let mut items = Vec::new();
        for row in 0..3 {
            let item = parents.len();
            parents.push(Some(0));
            for (col, x) in [(0, 0), (1, 40), (2, 300)] {
                let n = parents.len();
                parents.push(Some(item));
                let _ = col;
                items.push((n, r(x, row * 30, if x == 40 { 200 } else { 24 }, 24)));
            }
        }
        let o = reading_order(&items, &parents);
        assert_eq!(o, (0..9).collect::<Vec<_>>());
    }

    #[test]
    fn container_items_come_before_their_children_when_above() {
        // A tree item (node 1) whose own row sits above its child items (nodes 2, 3).
        let parents = vec![None, Some(0), Some(1), Some(1)];
        let items = vec![(3, r(20, 60, 100, 20)), (1, r(0, 0, 200, 80)), (2, r(20, 30, 100, 20))];
        let o = reading_order(&items, &parents);
        assert_eq!(o.len(), 3);
        assert_eq!(o, vec![1, 2, 0]);
    }
}
