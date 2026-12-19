//! Queries without a model: `find` by text or kind near a point, and `watch` handles that a reflex
//! loop can poll at frame rate (a few atomic loads per poll).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::frame::{Frame, dist, pack};
use crate::geom::Rect;
use crate::scene::Id;
use crate::store::{El, Src, Store};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Find {
    /// Case-insensitive text to match against name, value and OCR text.
    pub text: Option<String>,
    /// A role (`button`, `edit`, `icon`, `text`, a sprite colour) or `sprite`.
    pub kind: Option<String>,
    /// Screen point: nearer hits rank higher.
    pub near: Option<(i32, i32)>,
    pub win: Option<u32>,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub id: Id,
    pub win: u32,
    pub role: String,
    pub text: String,
    pub rect: Rect,
    pub ocr: bool,
    pub score: f32,
}

fn text_score(e: &El, q: &str) -> f32 {
    let q = q.to_lowercase();
    let mut best: f32 = 0.0;
    for t in [Some(e.text.as_str()), e.value.as_deref()].into_iter().flatten() {
        let t = t.to_lowercase();
        let s = if t == q {
            1.0
        } else if t.starts_with(&q) {
            0.8
        } else if t.contains(&q) {
            0.6
        } else {
            0.0
        };
        best = best.max(s);
    }
    best
}

pub fn find(store: &Store, q: &Find) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();
    for e in store.elements() {
        if q.win.is_some_and(|w| w != e.win) {
            continue;
        }
        let mut score = 1.0;
        if let Some(t) = &q.text {
            let s = text_score(e, t);
            if s == 0.0 {
                continue;
            }
            score *= s;
        }
        if let Some(k) = &q.kind {
            let ok = e.role == *k || (k == "sprite" && e.src == Src::Sprite) || (k == "text" && e.ocr);
            if !ok {
                continue;
            }
        }
        if let Some((x, y)) = q.near {
            let (cx, cy) = e.rect.center();
            let d = (((cx - x).pow(2) + (cy - y).pow(2)) as f32).sqrt();
            score *= 1.0 / (1.0 + d / 200.0);
        }
        if e.ocr {
            score *= 0.9;
        }
        hits.push(Hit {
            id: e.id,
            win: e.win,
            role: e.role.clone(),
            text: e.text.clone(),
            rect: e.rect,
            ocr: e.ocr,
            score,
        });
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
    hits.truncate(if q.limit == 0 { 10 } else { q.limit });
    hits
}

/// What a watch looks at.
#[derive(Clone, Debug, PartialEq)]
pub enum Region {
    /// Screen pixels.
    Rect(Rect),
    /// An element's current box (follows it as it moves).
    Element(Id),
}

/// When a watch is true.
#[derive(Clone, Debug, PartialEq)]
pub enum Pred {
    /// Some element in the region has text containing this (case-insensitive).
    TextAppears(String),
    /// The element (or some element in the region) has exactly this text or value.
    TextEquals(String),
    /// A sprite (of this colour, if given) overlaps the region.
    SpriteEnters(Option<String>),
    /// At least `min_px` pixels in the region within `tol` of the colour.
    ColourPresent { rgb: (u8, u8, u8), tol: i32, min_px: u32 },
    /// Anything in the region changed since the watch was armed (counts changes).
    Changed,
    /// A sprite whose mean colour is within `tol` (each channel) of `rgb` overlaps the region.
    SpriteRgb { rgb: (u8, u8, u8), tol: i32 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct WatchSpec {
    pub region: Region,
    pub pred: Pred,
}

/// The state a handle polls. Written by the analysis thread after each frame.
#[derive(Debug, Default)]
pub struct WatchCell {
    /// Predicate true now.
    pub on: AtomicBool,
    /// Times it went from false to true (or changes counted, for `Changed`).
    pub fired: AtomicU64,
    /// Frame counter of the last evaluation.
    pub frame: AtomicU64,
    /// Store seq when it last turned true.
    pub seq: AtomicU64,
    /// The text or element that made it true.
    pub value: Mutex<String>,
}

/// A cheap handle: clone it, poll it, drop it to disarm.
#[derive(Clone, Debug)]
pub struct Watch {
    cell: Arc<WatchCell>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchState {
    pub on: bool,
    pub fired: u64,
    pub frame: u64,
    pub seq: u64,
}

impl Watch {
    /// Three atomic loads.
    pub fn state(&self) -> WatchState {
        WatchState {
            on: self.cell.on.load(Ordering::Acquire),
            fired: self.cell.fired.load(Ordering::Acquire),
            frame: self.cell.frame.load(Ordering::Acquire),
            seq: self.cell.seq.load(Ordering::Acquire),
        }
    }
    pub fn on(&self) -> bool {
        self.cell.on.load(Ordering::Acquire)
    }
    pub fn value(&self) -> String {
        self.cell.value.lock().map(|v| v.clone()).unwrap_or_default()
    }
}

struct Armed {
    spec: WatchSpec,
    cell: Weak<WatchCell>,
}

#[derive(Default)]
pub struct Watches {
    armed: Vec<Armed>,
    frame: u64,
}

impl Watches {
    pub fn arm(&mut self, spec: WatchSpec, store: &Store, frame: Option<(&Frame, (i32, i32))>) -> Watch {
        let cell = Arc::new(WatchCell::default());
        self.armed.push(Armed {
            spec,
            cell: Arc::downgrade(&cell),
        });
        // Evaluate once so the handle starts with the current truth.
        let i = self.armed.len() - 1;
        eval_one(&self.armed[i], store, frame, &[], self.frame, true);
        Watch { cell }
    }

    pub fn len(&self) -> usize {
        self.armed.len()
    }

    pub fn is_empty(&self) -> bool {
        self.armed.is_empty()
    }

    /// After a frame: `touched` are the screen areas it changed; `changed` the element ids.
    pub fn eval(&mut self, store: &Store, frame: Option<(&Frame, (i32, i32))>, touched: &[Rect], changed: &[Id]) {
        self.frame += 1;
        self.armed.retain(|a| a.cell.strong_count() > 0);
        for a in &self.armed {
            let region = match &a.spec.region {
                Region::Rect(r) => Some(*r),
                Region::Element(id) => store.get(id).map(|e| e.rect),
            };
            let hit = match (&a.spec.region, region) {
                (Region::Element(id), _) if changed.contains(id) => true,
                (_, Some(r)) => touched.iter().any(|t| t.overlaps(&r)),
                (_, None) => true,
            };
            if hit {
                eval_one(a, store, frame, touched, self.frame, false);
            } else if let Some(c) = a.cell.upgrade() {
                c.frame.store(self.frame, Ordering::Release);
            }
        }
    }
}

fn els_in<'a>(store: &'a Store, region: &Region) -> Vec<&'a El> {
    match region {
        Region::Element(id) => store.get(id).into_iter().collect(),
        Region::Rect(r) => store.elements().filter(|e| e.rect.overlaps(r)).collect(),
    }
}

fn eval_one(a: &Armed, store: &Store, frame: Option<(&Frame, (i32, i32))>, touched: &[Rect], n: u64, first: bool) {
    let Some(cell) = a.cell.upgrade() else { return };
    let region_rect = match &a.spec.region {
        Region::Rect(r) => Some(*r),
        Region::Element(id) => store.get(id).map(|e| e.rect),
    };
    let (on, value) = match &a.spec.pred {
        Pred::TextAppears(t) => {
            let t = t.to_lowercase();
            let hit = els_in(store, &a.spec.region)
                .into_iter()
                .find(|e| e.text.to_lowercase().contains(&t) || e.value.as_deref().is_some_and(|v| v.to_lowercase().contains(&t)));
            (hit.is_some(), hit.map(|e| e.id.label()).unwrap_or_default())
        }
        Pred::TextEquals(t) => {
            let hit = els_in(store, &a.spec.region)
                .into_iter()
                .find(|e| e.text == *t || e.value.as_deref() == Some(t.as_str()));
            (hit.is_some(), hit.map(|e| e.id.label()).unwrap_or_default())
        }
        Pred::SpriteEnters(colour) => {
            let hit = region_rect.and_then(|r| {
                store
                    .elements()
                    .filter(|e| e.src == Src::Sprite && e.rect.overlaps(&r))
                    .find(|e| colour.as_deref().is_none_or(|c| e.role == c))
            });
            (hit.is_some(), hit.map(|e| e.id.label()).unwrap_or_default())
        }
        Pred::SpriteRgb { rgb, tol } => {
            let want = pack(rgb.0, rgb.1, rgb.2);
            let hit = region_rect.and_then(|r| {
                store
                    .elements()
                    .filter(|e| e.src == Src::Sprite && e.rect.overlaps(&r))
                    .find(|e| store.motion(&e.id).is_some_and(|m| dist(m.rgb, want) <= *tol))
            });
            (hit.is_some(), hit.map(|e| e.id.label()).unwrap_or_default())
        }
        Pred::ColourPresent { rgb, tol, min_px } => match (frame, region_rect) {
            (Some((f, origin)), Some(r)) => {
                let want = pack(rgb.0, rgb.1, rgb.2);
                let fr = r.translate(-origin.0, -origin.1).clip_to(&f.bounds());
                let mut count = 0u32;
                'outer: for y in fr.y..fr.bottom() {
                    for &p in f.row(y, fr.x, fr.right()) {
                        if dist(p, want) <= *tol {
                            count += 1;
                            if count >= *min_px {
                                break 'outer;
                            }
                        }
                    }
                }
                (count >= *min_px, format!("{count}px"))
            }
            _ => (cell.on.load(Ordering::Acquire), String::new()),
        },
        Pred::Changed => {
            if first {
                (false, String::new())
            } else {
                let hit = region_rect.is_none_or(|r| touched.iter().any(|t| t.overlaps(&r)));
                if hit {
                    cell.fired.fetch_add(1, Ordering::AcqRel);
                    cell.seq.store(store.seq(), Ordering::Release);
                }
                cell.on.store(hit, Ordering::Release);
                cell.frame.store(n, Ordering::Release);
                return;
            }
        }
    };
    let was = cell.on.swap(on, Ordering::AcqRel);
    if on && !was {
        cell.fired.fetch_add(1, Ordering::AcqRel);
        cell.seq.store(store.seq(), Ordering::Release);
        if let Ok(mut v) = cell.value.lock() {
            *v = value;
        }
    }
    cell.frame.store(n, Ordering::Release);
}
