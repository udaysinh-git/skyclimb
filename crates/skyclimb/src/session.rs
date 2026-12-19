//! Session state for the MCP server: window refs (`wN`), element refs (`eN`), revisions.
//!
//! Element refs are monotonic per window and never reused. A line keeps its ref across reads
//! when its (RuntimeId, ControlType) matches exactly one line in the new read. Lines with an
//! empty or duplicated RuntimeId are unmatched and get a fresh ref on every read.

use std::collections::{HashMap, HashSet};

use crate::diff::RefLine;
use crate::outline::{Key, Line};
use crate::sys::win32::{self, Hwnd};

#[derive(Debug, Default)]
pub struct RefTable {
    /// Last ref handed out. Refs start at 1.
    last: u64,
    by_key: HashMap<Key, u64>,
    by_ref: HashMap<u64, Key>,
    /// Bounding rect and pointer label of each live ref, from the latest read that held it.
    meta: HashMap<u64, Meta>,
}

/// What the on-screen pointer needs about an element. Never printed in outlines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    /// left, top, right, bottom in physical pixels (UIA BoundingRectangle).
    pub rect: [i32; 4],
    pub label: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AssignStats {
    /// Lines with an empty RuntimeId.
    pub unkeyed: usize,
    /// Lines whose key appears more than once in the read.
    pub duplicate: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Lookup<'a> {
    Live(&'a Key),
    /// Handed out earlier, retired since (its element left a complete read).
    Retired,
    /// Never handed out.
    Unknown,
}

impl RefTable {
    fn alloc(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// Refs for `lines` in order. Refs not seen again are retired only when `complete` is true.
    pub fn assign(&mut self, lines: &[Line], complete: bool) -> (Vec<u64>, AssignStats) {
        let mut stats = AssignStats::default();
        let mut count: HashMap<&Key, u32> = HashMap::with_capacity(lines.len());
        for l in lines {
            if !l.key.0.is_empty() {
                *count.entry(&l.key).or_default() += 1;
            }
        }
        let mut refs = Vec::with_capacity(lines.len());
        let mut live: HashSet<u64> = HashSet::with_capacity(lines.len());
        for l in lines {
            let unique = if l.key.0.is_empty() {
                stats.unkeyed += 1;
                false
            } else if count[&l.key] > 1 {
                stats.duplicate += 1;
                false
            } else {
                true
            };
            let r = match (unique, self.by_key.get(&l.key)) {
                (true, Some(&r)) => r,
                (true, None) => {
                    let r = self.alloc();
                    self.by_key.insert(l.key.clone(), r);
                    r
                }
                (false, _) => self.alloc(),
            };
            self.by_ref.insert(r, l.key.clone());
            self.meta.insert(
                r,
                Meta {
                    rect: l.rect,
                    label: l.label.clone(),
                },
            );
            live.insert(r);
            refs.push(r);
        }
        if complete {
            self.by_ref.retain(|r, _| live.contains(r));
            self.by_key.retain(|_, r| live.contains(r));
            self.meta.retain(|r, _| live.contains(r));
        }
        (refs, stats)
    }

    /// Every live key with its ref.
    pub fn key_map(&self) -> HashMap<Key, u64> {
        self.by_key.clone()
    }

    /// Last known rect and label of a live ref.
    pub fn meta(&self, r: u64) -> Option<&Meta> {
        self.by_ref.get(&r).and(self.meta.get(&r))
    }

    pub fn lookup(&self, r: u64) -> Lookup<'_> {
        match self.by_ref.get(&r) {
            Some(k) => Lookup::Live(k),
            None if r >= 1 && r <= self.last => Lookup::Retired,
            None => Lookup::Unknown,
        }
    }
}

/// Lines of a read paired with their refs, in the form the diff compares.
pub fn ref_lines(lines: &[Line], refs: &[u64]) -> Vec<RefLine> {
    lines
        .iter()
        .zip(refs)
        .map(|(l, &r)| RefLine {
            r,
            parent: l.parent.map(|p| refs[p]),
            body: l.body.clone(),
        })
        .collect()
}

/// A window is the same window only while hwnd, pid and process start time all still match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WinId {
    pub hwnd: Hwnd,
    pub pid: u32,
    pub started: u64,
}

impl WinId {
    pub fn of(hwnd: Hwnd) -> WinId {
        let pid = win32::window_pid(hwnd);
        WinId {
            hwnd,
            pid,
            started: win32::process_start(pid),
        }
    }
    pub fn alive(&self) -> bool {
        win32::is_window(self.hwnd) && WinId::of(self.hwnd) == *self
    }
}

pub struct Win {
    pub n: u32,
    pub id: WinId,
    pub refs: RefTable,
    pub rev: u64,
    /// The read the agent last saw (snapshot or act result).
    pub last: Option<Vec<RefLine>>,
    /// Set after an act timed out: refs must be re-validated by a snapshot before the next act.
    pub revalidate: bool,
}

#[derive(Default)]
pub struct Session {
    wins: Vec<Win>,
}

impl Session {
    /// The `wN` number for this window, registering it if new.
    pub fn register(&mut self, id: WinId) -> u32 {
        if let Some(w) = self.wins.iter().find(|w| w.id == id) {
            return w.n;
        }
        let n = self.wins.len() as u32 + 1;
        self.wins.push(Win {
            n,
            id,
            refs: RefTable::default(),
            rev: 0,
            last: None,
            revalidate: false,
        });
        n
    }

    /// The window registered for this handle, if any.
    pub fn by_hwnd(&mut self, h: Hwnd) -> Option<&mut Win> {
        self.wins.iter_mut().find(|w| w.id.hwnd == h)
    }

    pub fn win(&mut self, name: &str) -> Result<&mut Win, String> {
        let n: u32 = name
            .trim()
            .strip_prefix('w')
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("bad window ref {name:?}: expected wN"))?;
        let w = self
            .wins
            .get_mut((n as usize).wrapping_sub(1))
            .ok_or_else(|| format!("unknown window w{n}: call windows"))?;
        // The fence: skyclimb's own windows are never read or acted on, however they got a number.
        if crate::sys::win32::is_own_ui_window(w.id.hwnd) {
            return Err(format!("refused: w{n} is skyclimb's own window"));
        }
        Ok(w)
    }
}

pub fn parse_ref(s: &str) -> Result<u64, String> {
    s.trim()
        .strip_prefix('e')
        .and_then(|x| x.parse().ok())
        .ok_or_else(|| format!("bad element ref {s:?}: expected eN"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(rid: &[i32], ct: i32, body: &str) -> Line {
        Line {
            key: (rid.to_vec(), ct),
            depth: 0,
            parent: None,
            body: body.into(),
            shown: body.into(),
            rect: [0, 0, 10, 10],
            label: body.into(),
            node: 0,
        }
    }

    #[test]
    fn stable_across_reads() {
        let mut t = RefTable::default();
        let a = vec![line(&[1], 1, "a"), line(&[2], 1, "b"), line(&[3], 1, "c")];
        let (r1, _) = t.assign(&a, true);
        assert_eq!(r1, vec![1, 2, 3]);
        // Reordered, renamed, one new element: matched lines keep refs.
        let b = vec![line(&[3], 1, "c2"), line(&[1], 1, "a"), line(&[4], 1, "d"), line(&[2], 1, "b")];
        let (r2, _) = t.assign(&b, true);
        assert_eq!(r2, vec![3, 1, 4, 2]);
    }

    #[test]
    fn control_type_is_part_of_identity() {
        let mut t = RefTable::default();
        let (r1, _) = t.assign(&[line(&[1], 1, "a")], true);
        let (r2, _) = t.assign(&[line(&[1], 2, "a")], true);
        assert_ne!(r1, r2);
    }

    #[test]
    fn no_reuse_after_removal() {
        let mut t = RefTable::default();
        t.assign(&[line(&[1], 1, "a"), line(&[2], 1, "b")], true);
        t.assign(&[line(&[1], 1, "a")], true);
        assert_eq!(t.lookup(2), Lookup::Retired);
        // The same RuntimeId coming back is a new ref, never 2 again.
        let (r, _) = t.assign(&[line(&[1], 1, "a"), line(&[2], 1, "b")], true);
        assert_eq!(r, vec![1, 3]);
        assert_eq!(t.lookup(9), Lookup::Unknown);
    }

    #[test]
    fn partial_read_does_not_retire() {
        let mut t = RefTable::default();
        t.assign(&[line(&[1], 1, "a"), line(&[2], 1, "b")], true);
        t.assign(&[line(&[1], 1, "a")], false);
        assert!(matches!(t.lookup(2), Lookup::Live(_)));
        let (r, _) = t.assign(&[line(&[1], 1, "a"), line(&[2], 1, "b")], true);
        assert_eq!(r, vec![1, 2]);
    }

    #[test]
    fn duplicate_and_missing_ids_are_unmatched() {
        let mut t = RefTable::default();
        let a = vec![line(&[], 1, "x"), line(&[5], 1, "d"), line(&[5], 1, "d")];
        let (r1, s) = t.assign(&a, true);
        assert_eq!(s, AssignStats { unkeyed: 1, duplicate: 2 });
        assert_eq!(r1.len(), 3);
        let (r2, _) = t.assign(&a, true);
        // Every line kept, none matched: all fresh.
        assert!(r2.iter().all(|r| !r1.contains(r)));
        assert_eq!(t.lookup(r1[0]), Lookup::Retired);
    }

    #[test]
    fn keeps_rects_per_ref() {
        let mut t = RefTable::default();
        let mut a = line(&[1], 1, "a");
        a.rect = [5, 6, 7, 8];
        let (r, _) = t.assign(&[a.clone()], true);
        assert_eq!(t.meta(r[0]).map(|m| m.rect), Some([5, 6, 7, 8]));
        a.rect = [15, 16, 17, 18];
        t.assign(&[a], true);
        assert_eq!(t.meta(r[0]).map(|m| m.rect), Some([15, 16, 17, 18]));
        t.assign(&[], true);
        assert_eq!(t.meta(r[0]), None);
    }

    #[test]
    fn parse_refs() {
        assert_eq!(parse_ref("e12"), Ok(12));
        assert!(parse_ref("12").is_err());
    }
}
