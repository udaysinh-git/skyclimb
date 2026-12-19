//! The analysis pipeline: frames and their changes in, store updates out.
//!
//! - First look at a display: OCR of the whole frame (minus masks), classical boxes, sprites in
//!   canvases, and the icon detector when it is loaded.
//! - Later frames: moves shift elements (a scroll costs nothing but the newly exposed strip); each
//!   dirty rect outside UIA-described areas grows to its line or field, is skipped when its pixels
//!   hash the same as last time, and is read again; dirty rects in canvases go to the sprite
//!   tracker, and changed HUD text to OCR.
//! - Watches are evaluated after every frame against what that frame touched.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use crate::classic::{self, Kind};
use crate::feed::FeedEvent;
use crate::frame::{Frame, Update};
use crate::geom::{Rect, merge, subtract_all};
use crate::grow::grow;
use crate::ocr::{TextReader, phrases};
use crate::query::{Watch, WatchSpec, Watches};
use crate::scene::{Id, st};
use crate::sprites::Tracker;
use crate::store::{Found, Src, Store};

/// Finds icon and widget boxes in a frame region (the ONNX detector, or a fake in tests).
pub trait IconDetector {
    /// Boxes in frame pixels.
    fn detect(&mut self, f: &Frame, r: Rect) -> Result<Vec<Rect>, String>;
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub frames: u64,
    pub regions: u64,
    pub ocr_calls: u64,
    pub ocr_us: u64,
    pub classic_us: u64,
    pub sprite_us: u64,
    pub det_runs: u64,
    pub det_us: u64,
    pub skipped_same: u64,
    pub skipped_uia: u64,
    pub last_us: u64,
}

#[derive(Default)]
struct Disp {
    hashes: HashMap<Rect, u64>,
    /// Canvas trackers by window.
    trackers: BTreeMap<u32, Tracker>,
}

pub struct Perceiver {
    pub store: Store,
    ocr: Option<Box<dyn TextReader + Send>>,
    det: Option<Box<dyn IconDetector + Send>>,
    disp: BTreeMap<u32, Disp>,
    pub watches: Watches,
    scratch: classic::Scratch,
    pub stats: Stats,
    /// Share of a window that must change at once for it to be read whole (and detected again).
    pub big_change: f32,
}

fn to_frame(r: &Rect, o: (i32, i32)) -> Rect {
    r.translate(-o.0, -o.1)
}

fn to_screen(r: &Rect, o: (i32, i32)) -> Rect {
    r.translate(o.0, o.1)
}

impl Perceiver {
    pub fn new(store: Store) -> Perceiver {
        Perceiver {
            store,
            ocr: None,
            det: None,
            disp: BTreeMap::new(),
            watches: Watches::default(),
            scratch: classic::Scratch::default(),
            stats: Stats::default(),
            big_change: 0.35,
        }
    }

    pub fn set_ocr(&mut self, r: Option<Box<dyn TextReader + Send>>) {
        self.ocr = r;
    }

    pub fn set_detector(&mut self, d: Option<Box<dyn IconDetector + Send>>) {
        self.det = d;
    }

    pub fn has_detector(&self) -> bool {
        self.det.is_some()
    }

    pub fn feed(&mut self, ev: FeedEvent) {
        self.store.feed(ev);
        let changed = self.store.take_touched();
        if !changed.is_empty() {
            let rects: Vec<Rect> = changed.iter().filter_map(|id| self.store.get(id).map(|e| e.rect)).collect();
            self.watches.eval(&self.store, None, &rects, &changed);
        }
    }

    pub fn watch(&mut self, spec: WatchSpec) -> Watch {
        self.watches.arm(spec, &self.store, None)
    }

    fn masks_frame(&self, o: (i32, i32)) -> Vec<Rect> {
        self.store.masks().iter().map(|m| to_frame(m, o)).collect()
    }

    fn canvases_frame(&self, o: (i32, i32), f: &Frame) -> Vec<(u32, Rect)> {
        self.store
            .canvases()
            .into_iter()
            .filter_map(|(w, c)| to_frame(&c, o).intersect(&f.bounds()).map(|r| (w, r)))
            .collect()
    }

    /// OCR and classical detection of one region (frame pixels); replaces the pixel elements
    /// centred in it.
    fn analyse(&mut self, f: &Frame, o: (i32, i32), region: Rect, masks: &[Rect], no_boxes: &[Rect]) {
        self.stats.regions += 1;
        let region = region.clip_to(&f.bounds());
        if region.is_empty() {
            return;
        }
        let mut found: Vec<Found> = Vec::new();
        let mut words = Vec::new();
        if self.store.settings.ocr
            && let Some(ocr) = self.ocr.as_mut()
        {
            let t = Instant::now();
            match ocr.read(f, region, masks) {
                Ok(w) => words = w,
                Err(_) => words.clear(),
            }
            self.stats.ocr_calls += 1;
            self.stats.ocr_us += t.elapsed().as_micros() as u64;
        }
        let mut ph = phrases(&words);
        ph.retain(|p| !self.store.uia_covers(&to_screen(&p.rect, o)));
        let t = Instant::now();
        let area = region.inflate(4, 4).clip_to(&f.bounds());
        let dets: Vec<classic::Det> = classic::detect(f, area, &mut self.scratch)
            .into_iter()
            .filter(|d| d.kind != Kind::Separator)
            .filter(|d| {
                let (cx, cy) = d.rect.center();
                !no_boxes.iter().any(|c| c.contains_pt(cx, cy))
            })
            .collect();
        self.stats.classic_us += t.elapsed().as_micros() as u64;
        if area.area() > 400_000 {
            // Full-frame label buffers are not kept between looks.
            self.scratch = classic::Scratch::default();
        }
        let mut used = vec![false; ph.len()];
        for d in &dets {
            if d.kind == Kind::Icon {
                if ph.iter().any(|p| p.rect.inflate(2, 2).overlaps(&d.rect)) || self.store.uia_box(&to_screen(&d.rect, o)) {
                    continue;
                }
                found.push(Found {
                    role: "icon".into(),
                    text: String::new(),
                    ocr: false,
                    state: 0,
                    rect: to_screen(&d.rect, o),
                    src: Src::Px,
                });
                continue;
            }
            let mut text = Vec::new();
            let mut span: Option<Rect> = None;
            for (i, p) in ph.iter().enumerate() {
                let (cx, cy) = p.rect.center();
                if !used[i] && d.rect.contains_pt(cx, cy) && d.rect.inflate(4, 4).contains(&p.rect) {
                    used[i] = true;
                    text.push(p.text.clone());
                    span = Some(span.map_or(p.rect, |s| s.union(&p.rect)));
                }
            }
            if d.kind == Kind::Box && text.is_empty() {
                continue;
            }
            // An outlined box with short centred text is a button, not a field.
            let mut kind = d.kind;
            if kind == Kind::Field
                && let Some(s) = span
            {
                let off = (s.center().0 - d.rect.center().0).abs();
                if off * 8 < d.rect.w && s.w * 10 < d.rect.w * 8 && d.rect.w < 260 {
                    kind = Kind::Button;
                }
            }
            // UI Automation already has this box.
            if self.store.uia_box(&to_screen(&d.rect, o)) {
                continue;
            }
            let joined = text.join(" ");
            found.push(Found {
                role: kind.role().into(),
                ocr: !joined.is_empty(),
                text: joined,
                state: if d.checked { st::CHECKED } else { 0 },
                rect: to_screen(&d.rect, o),
                src: Src::Px,
            });
        }
        for (i, p) in ph.into_iter().enumerate() {
            if !used[i] {
                found.push(Found {
                    role: "text".into(),
                    text: p.text,
                    ocr: true,
                    state: 0,
                    rect: to_screen(&p.rect, o),
                    src: Src::Ocr,
                });
            }
        }
        // Pixels inside a canvas belong to the sprite tracker, except HUD text.
        found.retain(|x| x.src == Src::Ocr || !no_boxes.iter().any(|c| to_screen(c, o).overlaps(&x.rect)));
        self.store.replace_region(to_screen(&area, o), found, &[Src::Ocr, Src::Px]);
    }

    fn run_detector(&mut self, f: &Frame, o: (i32, i32), r: Rect) {
        if !self.store.settings.detector {
            return;
        }
        let Some(det) = self.det.as_mut() else { return };
        let t = Instant::now();
        let boxes = det.detect(f, r).unwrap_or_default();
        self.stats.det_runs += 1;
        self.stats.det_us += t.elapsed().as_micros() as u64;
        let sr = to_screen(&r, o);
        let masks = self.store.masks();
        let found: Vec<Found> = boxes
            .into_iter()
            .map(|b| to_screen(&b, o))
            .filter(|b| !masks.iter().any(|m| m.overlaps(b)))
            .filter(|b| {
                // Only what nothing else describes: no text, box or UIA element there.
                let (cx, cy) = b.center();
                !self.store.elements().any(|e| {
                    e.src != Src::Det
                        && e.src != Src::Sprite
                        && (e.rect.iou(b) > 0.3 || (e.rect.contains_pt(cx, cy) && e.rect.area() < b.area() * 4))
                })
            })
            .map(|b| Found {
                role: "icon".into(),
                text: String::new(),
                ocr: false,
                state: 0,
                rect: b,
                src: Src::Det,
            })
            .collect();
        self.store.replace_region(sr, found, &[Src::Det]);
    }

    fn sprite_changes(&mut self, d: u32, win: u32, f: &Frame, o: (i32, i32), dirty: Option<&[Rect]>, canvas: Rect) -> Vec<Rect> {
        if !self.store.settings.sprites {
            return Vec::new();
        }
        let t = Instant::now();
        let Perceiver { store, disp, .. } = self;
        let ds = disp.entry(d).or_default();
        let mut next = || match store.new_sprite_id() {
            Id::S(n) => n,
            _ => 0,
        };
        let (ch, fresh) = match (ds.trackers.get_mut(&win), dirty) {
            (Some(tr), Some(dirty)) if tr.canvas == canvas => (tr.update(f, dirty, &mut next), false),
            _ => {
                let mut tr = Tracker::new(f, canvas);
                let ch = tr.first(f, &mut next);
                ds.trackers.insert(win, tr);
                (ch, true)
            }
        };
        if fresh {
            // Sprites from an earlier tracker of this canvas go.
            let canvas_s = to_screen(&canvas, o);
            let old: Vec<Id> = store
                .elements()
                .filter(|e| e.src == Src::Sprite && canvas_s.overlaps(&e.rect))
                .map(|e| e.id)
                .collect();
            let keep: Vec<u32> = ch.put.iter().map(|t| t.n).collect();
            for id in old {
                if !matches!(id, Id::S(n) if keep.contains(&n)) {
                    store.remove(id);
                }
            }
        }
        for n in &ch.gone {
            store.remove(Id::S(*n));
        }
        for tr in &ch.put {
            store.put_sprite(Id::S(tr.n), tr.colour, to_screen(&tr.rect, o), tr.vel);
        }
        // Velocities of unchanged tracks still update the store (not a change).
        if let Some(tr) = ds.trackers.get(&win) {
            for t in &tr.tracks {
                store.put_sprite(Id::S(t.n), t.colour, to_screen(&t.rect, o), t.vel);
            }
        }
        self.stats.sprite_us += t.elapsed().as_micros() as u64;
        ch.text
    }

    /// First look at display `d` whose top-left is at screen `o`.
    pub fn look(&mut self, d: u32, o: (i32, i32), f: &Frame) {
        let t0 = Instant::now();
        self.stats.frames += 1;
        self.disp.insert(d, Disp::default());
        if !self.store.settings.enabled {
            return;
        }
        let masks = self.masks_frame(o);
        let canvases = self.canvases_frame(o, f);
        for (w, c) in &canvases {
            self.sprite_changes(d, *w, f, o, None, *c);
        }
        let no_boxes: Vec<Rect> = canvases.iter().map(|c| c.1).collect();
        self.analyse(f, o, f.bounds(), &masks, &no_boxes);
        let wins: Vec<Rect> = self.windows_on(f, o);
        if self.det.is_some() {
            for w in wins {
                self.run_detector(f, o, w);
            }
        }
        self.finish(f, o, &[f.bounds()], t0);
    }

    /// Visible window rects on this display in frame pixels, top first.
    fn windows_on(&self, f: &Frame, o: (i32, i32)) -> Vec<Rect> {
        let snap = self.store.snap();
        snap.wins
            .iter()
            .filter(|(_, w)| !w.excluded)
            .filter_map(|(n, _)| self.store.window_rect(*n))
            .filter_map(|r| to_frame(&r, o).intersect(&f.bounds()))
            .filter(|r| r.w >= 64 && r.h >= 64)
            .collect()
    }

    /// One changed frame of display `d`.
    pub fn update(&mut self, d: u32, o: (i32, i32), f: &Frame, u: &Update) {
        let t0 = Instant::now();
        self.stats.frames += 1;
        if !self.store.settings.enabled || u.is_empty() {
            return;
        }
        if !self.disp.contains_key(&d) {
            self.look(d, o, f);
            return;
        }
        for m in &u.moves {
            let src = to_screen(&m.src, o);
            let dst = to_screen(&m.dst(), o);
            self.store.apply_scroll(src, m.dx, m.dy, dst);
            if let Some(ds) = self.disp.get_mut(&d) {
                ds.hashes.retain(|r, _| !r.overlaps(&m.dst()));
            }
        }
        let masks = self.masks_frame(o);
        let dirty = subtract_all(&u.dirty, &masks);
        let canvases = self.canvases_frame(o, f);
        let mut plain: Vec<Rect> = Vec::new();
        let mut per_canvas: BTreeMap<u32, Vec<Rect>> = BTreeMap::new();
        for r in &dirty {
            let mut rest = vec![*r];
            for (w, c) in &canvases {
                if let Some(i) = r.intersect(c) {
                    per_canvas.entry(*w).or_default().push(i);
                    rest = subtract_all(&rest, &[*c]);
                }
            }
            plain.extend(rest);
        }
        // Canvases: sprites, and OCR for text-like changes (HUD).
        let mut text_regions: Vec<Rect> = Vec::new();
        for (w, c) in &canvases {
            if let Some(rs) = per_canvas.get(w) {
                text_regions.extend(self.sprite_changes(d, *w, f, o, Some(rs), *c));
            }
        }
        // Windows that changed a lot are read whole.
        let mut whole: Vec<Rect> = Vec::new();
        for w in self.windows_on(f, o) {
            let changed: i64 = plain.iter().filter_map(|r| r.intersect(&w)).map(|r| r.area()).sum();
            if changed as f32 > w.area() as f32 * self.big_change && !canvases.iter().any(|c| c.1.overlaps(&w)) {
                whole.push(w);
            }
        }
        let no_boxes: Vec<Rect> = canvases.iter().map(|c| c.1).collect();
        for w in &whole {
            self.analyse(f, o, *w, &masks, &no_boxes);
            if self.det.is_some() {
                self.run_detector(f, o, *w);
            }
        }
        plain.retain(|r| !whole.iter().any(|w| w.contains(r)));
        // The rest: grow, skip what UIA describes or what did not really change, read.
        let known: Vec<Rect> = self
            .store
            .elements()
            .filter(|e| e.src == Src::Px && matches!(e.role.as_str(), "field" | "button" | "checkbox"))
            .map(|e| to_frame(&e.rect, o))
            .collect();
        let mut grown: Vec<Rect> = Vec::new();
        for r in plain {
            if self.store.uia_covers(&to_screen(&r, o)) {
                self.stats.skipped_uia += 1;
                continue;
            }
            grown.push(grow(f, r, &known));
        }
        for r in text_regions {
            grown.push(r.inflate(4, 4).clip_to(&f.bounds()));
        }
        let grown = merge(grown, 1);
        for g in grown {
            let h = f.region_hash(g);
            let same = self.disp.get(&d).and_then(|ds| ds.hashes.get(&g)).is_some_and(|old| *old == h);
            if same {
                self.stats.skipped_same += 1;
                continue;
            }
            if let Some(ds) = self.disp.get_mut(&d) {
                if ds.hashes.len() > 4096 {
                    ds.hashes.clear();
                }
                ds.hashes.insert(g, h);
            }
            let in_canvas: Vec<Rect> = no_boxes.iter().filter(|c| c.overlaps(&g)).copied().collect();
            self.analyse(f, o, g, &masks, &in_canvas);
        }
        let touched: Vec<Rect> = u.touched();
        self.finish(f, o, &touched, t0);
    }

    fn finish(&mut self, f: &Frame, o: (i32, i32), touched_frame: &[Rect], t0: Instant) {
        self.store.commit();
        let changed = self.store.take_touched();
        let touched: Vec<Rect> = touched_frame.iter().map(|r| to_screen(r, o)).collect();
        if !self.watches.is_empty() {
            self.watches.eval(&self.store, Some((f, o)), &touched, &changed);
        }
        self.stats.last_us = t0.elapsed().as_micros() as u64;
    }
}
