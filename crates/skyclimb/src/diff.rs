//! Diff between two reads of one window, keyed on session refs.
//!
//! A line counts as changed when its full (untruncated) body differs, when its parent differs,
//! or when it moved among the siblings it shares with the previous read. Sibling moves are the
//! lines outside a longest increasing subsequence of old positions, so one insertion does not
//! mark every later sibling as moved.

use std::collections::HashMap;

/// A line of a read with its session ref. `parent` is the parent line's ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefLine {
    pub r: u64,
    pub parent: Option<u64>,
    pub body: String,
}

#[derive(Debug, Default, Clone)]
pub struct Diff {
    /// Indexes into `cur`, document order.
    pub added: Vec<usize>,
    /// Indexes into `cur`, document order.
    pub changed: Vec<usize>,
    /// Refs from `prev`, document order. Always empty when removals were not allowed.
    pub removed: Vec<u64>,
    pub unchanged: usize,
}

impl Diff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
    pub fn len(&self) -> usize {
        self.added.len() + self.removed.len() + self.changed.len()
    }
}

/// `allow_removed` must be false when `cur` comes from a partial read.
pub fn diff(prev: &[RefLine], cur: &[RefLine], allow_removed: bool) -> Diff {
    let mut d = Diff::default();
    let prev_at: HashMap<u64, usize> = prev.iter().enumerate().map(|(i, l)| (l.r, i)).collect();

    // Sibling order: for each parent, old positions of the children it kept, in new order.
    let mut groups: HashMap<Option<u64>, Vec<(usize, usize)>> = HashMap::new();
    let mut flags = vec![0u8; cur.len()]; // 1 added, 2 changed
    for (i, l) in cur.iter().enumerate() {
        match prev_at.get(&l.r) {
            None => flags[i] = 1,
            Some(&j) => {
                let p = &prev[j];
                if p.parent != l.parent || p.body != l.body {
                    flags[i] = 2;
                }
                if p.parent == l.parent {
                    groups.entry(l.parent).or_default().push((i, j));
                }
            }
        }
    }
    for seq in groups.values() {
        let olds: Vec<usize> = seq.iter().map(|&(_, j)| j).collect();
        let keep = lis_mask(&olds);
        for (k, &(i, _)) in seq.iter().enumerate() {
            if !keep[k] {
                flags[i] = 2;
            }
        }
    }
    for (i, f) in flags.iter().enumerate() {
        match f {
            1 => d.added.push(i),
            2 => d.changed.push(i),
            _ => d.unchanged += 1,
        }
    }
    if allow_removed {
        let cur_refs: HashMap<u64, ()> = cur.iter().map(|l| (l.r, ())).collect();
        d.removed = prev.iter().filter(|l| !cur_refs.contains_key(&l.r)).map(|l| l.r).collect();
        // Elements without a stable RuntimeId get a new ref on every read. An added line with the same
        // body and parent as a removed one is that element again: report neither.
        let mut gone: Vec<(Option<u64>, &str, u64)> = d
            .removed
            .iter()
            .filter_map(|r| prev_at.get(r).map(|&j| (prev[j].parent, prev[j].body.as_str(), *r)))
            .collect();
        let mut same = Vec::new();
        d.added
            .retain(|&i| match gone.iter().position(|g| g.0 == cur[i].parent && g.1 == cur[i].body) {
                Some(k) => {
                    same.push(gone.swap_remove(k).2);
                    false
                }
                None => true,
            });
        d.removed.retain(|r| !same.contains(r));
        d.unchanged += same.len();
    }
    d
}

/// Marks the members of one longest strictly increasing subsequence.
fn lis_mask(v: &[usize]) -> Vec<bool> {
    let mut tails: Vec<usize> = Vec::new(); // index into v of the smallest tail for each length
    let mut prev: Vec<Option<usize>> = vec![None; v.len()];
    for i in 0..v.len() {
        let pos = tails.partition_point(|&t| v[t] < v[i]);
        if pos > 0 {
            prev[i] = Some(tails[pos - 1]);
        }
        if pos == tails.len() {
            tails.push(i);
        } else {
            tails[pos] = i;
        }
    }
    let mut mask = vec![false; v.len()];
    let mut at = tails.last().copied();
    while let Some(i) = at {
        mask[i] = true;
        at = prev[i];
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(r: u64, parent: Option<u64>, body: &str) -> RefLine {
        RefLine {
            r,
            parent,
            body: body.into(),
        }
    }

    #[test]
    fn added_changed_removed() {
        let a = vec![l(1, None, "w"), l(2, Some(1), "a"), l(3, Some(1), "b")];
        let b = vec![l(1, None, "w"), l(2, Some(1), "A"), l(4, Some(1), "c")];
        let d = diff(&a, &b, true);
        assert_eq!(d.changed, vec![1]);
        assert_eq!(d.added, vec![2]);
        assert_eq!(d.removed, vec![3]);
        assert_eq!(d.unchanged, 1);
        // Partial read: no removals.
        assert!(diff(&a, &b, false).removed.is_empty());
    }

    #[test]
    fn insertion_does_not_move_siblings() {
        let a = vec![l(1, None, "w"), l(2, Some(1), "a"), l(3, Some(1), "b"), l(4, Some(1), "c")];
        let b = vec![
            l(1, None, "w"),
            l(9, Some(1), "new"),
            l(2, Some(1), "a"),
            l(3, Some(1), "b"),
            l(4, Some(1), "c"),
        ];
        let d = diff(&a, &b, true);
        assert_eq!(d.added, vec![1]);
        assert!(d.changed.is_empty());
    }

    #[test]
    fn reorder_and_reparent() {
        let a = vec![l(1, None, "w"), l(2, Some(1), "a"), l(3, Some(1), "b"), l(4, Some(1), "c")];
        // c moved to the front; b moved under a.
        let b = vec![l(1, None, "w"), l(4, Some(1), "c"), l(2, Some(1), "a"), l(3, Some(2), "b")];
        let d = diff(&a, &b, true);
        assert_eq!(d.changed.len(), 2);
        assert!(d.changed.contains(&3)); // reparented
        assert!(d.changed.contains(&1) || d.changed.contains(&2)); // one of the reordered pair
    }

    #[test]
    fn unkeyed_element_read_again_is_not_a_change() {
        // e3 came back as e7 (no stable RuntimeId): same body, same parent.
        let a = vec![l(1, None, "w"), l(2, Some(1), "menubar"), l(3, Some(2), "menuitem \"System\"")];
        let b = vec![l(1, None, "w"), l(2, Some(1), "menubar"), l(7, Some(2), "menuitem \"System\"")];
        assert!(diff(&a, &b, true).is_empty());
        // A different body is still a change.
        let c = vec![l(1, None, "w"), l(2, Some(1), "menubar"), l(7, Some(2), "menuitem \"Other\"")];
        let d = diff(&a, &c, true);
        assert_eq!((d.added.len(), d.removed.len()), (1, 1));
    }

    #[test]
    fn change_past_truncation_is_seen() {
        let long_a = format!("text \"{}a\"", "x".repeat(200));
        let long_b = format!("text \"{}b\"", "x".repeat(200));
        let d = diff(&[l(1, None, &long_a)], &[l(1, None, &long_b)], true);
        assert_eq!(d.changed, vec![0]);
    }
}
