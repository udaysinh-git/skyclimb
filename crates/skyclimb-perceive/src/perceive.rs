//! The analysis pipeline: frames and their changes in, store updates out.
//!
//! - First look at a display: OCR of the whole frame (minus masks), classical boxes, sprites in
//!   canvases, and the icon detector when it is loaded.
//! - Later frames: moves shift elements (a scroll costs nothing but the newly exposed strip); each
//!   dirty rect outside UIA-described areas grows to its line or field, is skipped when its pixels
//!   hash the same as last time, and is read again; dirty rects in canvases go to the sprite
//!   tracker, and changed HUD text to OCR.
//! - Watches are evaluated after every frame against what that frame touched.
//!
//! Each frame runs in this order, so frame-rate consumers never wait for OCR:
//!
//! 1. [`Live::on_frame`]: watched regions (colour, blobs, hashes, pixels), then a wake.
//! 2. [`Perceiver::fast`]: sprites, published to [`Live`] with mean RGB and pixels per second.
//! 3. [`Perceiver::plan`] (under the lock, short), [`SlowPlan::read`] (OCR, classical detection
//!    and the detector; needs no lock) and [`Perceiver::apply`] (under the lock, short). The
//!    service runs step 3 on its own thread with its own copy of the frame; `look` and `update`
//!    run all of it in line.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;

use crate::classic::{self, Kind};
use crate::feed::FeedEvent;
use crate::frame::{Frame, Update};
use crate::geom::{Rect, merge, subtract_all};
use crate::grow::grow;
use crate::live::{Live, LiveElement, LiveSprite, LiveWindow, SpriteSnap, UiaSnap};
use crate::ocr::{TextReader, Word, phrases};
use crate::query::{Watch, WatchSpec, Watches};
use crate::scene::{Id, st};
use crate::sprites::Tracker;
use crate::store::{Found, Motion, Src, Store};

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
    live: Arc<Live>,
    texts_seq: u64,
}

fn to_frame(r: &Rect, o: (i32, i32)) -> Rect {
    r.translate(-o.0, -o.1)
}

fn to_screen(r: &Rect, o: (i32, i32)) -> Rect {
    r.translate(o.0, o.1)
}

/// What the fast pass of one frame found that the slow pass needs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FastOut {
    /// This frame is the display's first look: the slow pass reads all of it.
    pub look: bool,
    /// Nothing to do (store off, or an empty update).
    pub skip: bool,
    /// Text-like areas that changed in canvases (HUD), frame pixels.
    pub text_regions: Vec<Rect>,
}

struct Read {
    region: Rect,
    masks: Vec<Rect>,
    no_boxes: Vec<Rect>,
    words: Vec<Word>,
    dets: Vec<classic::Det>,
    area: Rect,
}

/// The slow pass of one frame: planned under the lock, read without it, applied under it.
pub struct SlowPlan {
    o: (i32, i32),
    skip: bool,
    reads: Vec<Read>,
    det_regions: Vec<(Rect, Vec<Rect>)>,
    touched: Vec<Rect>,
    ocr_on: bool,
    ocr: Option<Box<dyn TextReader + Send>>,
    det: Option<Box<dyn IconDetector + Send>>,
    scratch: classic::Scratch,
    ocr_calls: u64,
    ocr_us: u64,
    classic_us: u64,
    det_runs: u64,
    det_us: u64,
    t0: Instant,
}

impl SlowPlan {
    /// OCR, classical detection and the detector on `f` (the frame the plan was made for).
    /// Takes no lock: the service runs it while the capture thread goes on.
    pub fn read(&mut self, f: &Frame) {
        if self.skip {
            return;
        }
        for r in &mut self.reads {
            r.region = r.region.clip_to(&f.bounds());
            if r.region.is_empty() {
                continue;
            }
            if self.ocr_on
                && let Some(ocr) = self.ocr.as_mut()
            {
                let t = Instant::now();
                r.words = ocr.read(f, r.region, &r.masks).unwrap_or_default();
                self.ocr_calls += 1;
                self.ocr_us += t.elapsed().as_micros() as u64;
            }
            let t = Instant::now();
            r.area = r.region.inflate(4, 4).clip_to(&f.bounds());
            r.dets = classic::detect(f, r.area, &mut self.scratch)
                .into_iter()
                .filter(|d| d.kind != Kind::Separator)
                .collect();
            self.classic_us += t.elapsed().as_micros() as u64;
            if r.area.area() > 400_000 {
                // Full-frame label buffers are not kept between looks.
                self.scratch = classic::Scratch::default();
            }
        }
        if let Some(det) = self.det.as_mut() {
            for (w, boxes) in &mut self.det_regions {
                let t = Instant::now();
                *boxes = det.detect(f, *w).unwrap_or_default();
                self.det_runs += 1;
                self.det_us += t.elapsed().as_micros() as u64;
            }
        }
    }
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
            live: Live::new(),
            texts_seq: u64::MAX,
        }
    }

    /// The live layer: watched regions, sprites, UIA snapshot and wake-ups, readable without
    /// this `Perceiver`'s lock. Take it once and keep it.
    pub fn live(&self) -> Arc<Live> {
        self.live.clone()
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

    /// Allow-list mode (test runs): only the visible parts of windows `wN` in `wins` are read;
    /// every other window, the desktop and anything the engine did not list stay masked even
    /// where they overlap an allowed window. None returns to normal mode.
    pub fn set_allow(&mut self, wins: Option<Vec<u32>>) {
        self.store.set_allow(wins);
        let changed = self.store.take_touched();
        if !changed.is_empty() {
            let rects: Vec<Rect> = changed.iter().filter_map(|id| self.store.get(id).map(|e| e.rect)).collect();
            self.watches.eval(&self.store, None, &rects, &changed);
        }
        let at = self.live.now_us();
        self.publish_uia(at);
    }

    pub fn feed(&mut self, ev: FeedEvent) {
        let at = self.live.now_us();
        self.feed_at(ev, at);
    }

    /// `feed` with the time the engine saw the event (store clock: `live().us_at(instant)`), so
    /// watchers can measure from the event to their reaction.
    pub fn feed_at(&mut self, ev: FeedEvent, at_us: u64) {
        self.take_pending_values();
        self.store.feed(ev);
        self.after_uia(at_us);
    }

    /// A UIA value-changed event (`UIA_ValueValuePropertyId`, or a text change the engine
    /// re-read): element `eN` of `wN` now holds `value`. Cheaper than a `Changed` with the whole
    /// element; password fields keep no value.
    pub fn value_changed(&mut self, win: u32, r: u64, value: Option<String>, at_us: u64) {
        self.take_pending_values();
        self.store.set_value(win, r, value);
        self.store.commit();
        self.after_uia(at_us);
    }

    fn take_pending_values(&mut self) {
        for (win, r, v) in self.live.take_pending_values() {
            self.store.set_value(win, r, v);
        }
    }

    fn after_uia(&mut self, at_us: u64) {
        self.store.commit();
        let changed = self.store.take_touched();
        if !changed.is_empty() {
            let rects: Vec<Rect> = changed.iter().filter_map(|id| self.store.get(id).map(|e| e.rect)).collect();
            self.watches.eval(&self.store, None, &rects, &changed);
        }
        self.publish_uia(at_us);
    }

    /// Hands the live layer the current windows, UIA elements (with focus) and masks.
    fn publish_uia(&mut self, at_us: u64) {
        let old = self.live.uia();
        let prev: HashMap<(u32, u64), (&Option<String>, u64)> =
            old.elements.iter().map(|e| ((e.win, e.r), (&e.value, e.value_us))).collect();
        let fg = self.store.foreground();
        let mut snap = UiaSnap {
            seq: self.store.seq(),
            fg,
            ..UiaSnap::default()
        };
        for (info, excluded, focus) in self.store.window_list() {
            let n = info.n;
            snap.windows.push(LiveWindow {
                info,
                excluded,
                focus: focus.filter(|r| self.store.get(&Id::E { win: n, r: *r }).is_some()),
                front: fg == Some(n),
            });
        }
        for e in self.store.elements() {
            let (Src::Uia, Id::E { win, r }) = (e.src, e.id) else { continue };
            let value_us = match prev.get(&(win, r)) {
                Some((v, t)) if **v == e.value => *t,
                _ => at_us,
            };
            snap.elements.push(LiveElement {
                win,
                r,
                role: e.role.clone(),
                name: e.text.clone(),
                value: if e.state & st::PASSWORD != 0 { None } else { e.value.clone() },
                rect: e.rect,
                enabled: e.state & st::DISABLED == 0,
                focused: self.store.is_focused(&e.id),
                checked: e.state & st::CHECKED != 0,
                password: e.state & st::PASSWORD != 0,
                value_us,
            });
        }
        drop(prev);
        self.live.set_masks(self.store.masks());
        self.live.set_uia(snap, at_us);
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

    /// Turns one region's OCR words and boxes into store elements (replaces the pixel elements
    /// centred in it).
    fn apply_read(&mut self, o: (i32, i32), r: Read) {
        self.stats.regions += 1;
        if r.region.is_empty() {
            return;
        }
        let Read {
            words,
            dets,
            area,
            no_boxes,
            ..
        } = r;
        let mut found: Vec<Found> = Vec::new();
        let mut ph = phrases(&words);
        ph.retain(|p| !self.store.uia_covers(&to_screen(&p.rect, o)));
        let dets: Vec<classic::Det> = dets
            .into_iter()
            .filter(|d| {
                let (cx, cy) = d.rect.center();
                !no_boxes.iter().any(|c| c.contains_pt(cx, cy))
            })
            .collect();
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

    fn apply_detector(&mut self, o: (i32, i32), r: Rect, boxes: Vec<Rect>) {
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

    #[allow(clippy::too_many_arguments)]
    fn sprite_changes(&mut self, d: u32, win: u32, f: &Frame, o: (i32, i32), dirty: Option<&[Rect]>, canvas: Rect, t_us: u64) -> Vec<Rect> {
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
            (Some(tr), Some(dirty)) if tr.canvas == canvas => (tr.update_at(f, dirty, t_us, &mut next), false),
            _ => {
                let mut tr = Tracker::new(f, canvas);
                let ch = tr.first_at(f, t_us, &mut next);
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
                store.set_motion(
                    Id::S(t.n),
                    Motion {
                        rgb: t.rgb,
                        vel: t.vel_s,
                        seen_us: t.seen_us,
                    },
                );
            }
        }
        self.stats.sprite_us += t.elapsed().as_micros() as u64;
        ch.text
    }

    fn publish_sprites(&self, capture_us: u64) {
        let sprites: Vec<LiveSprite> = self
            .store
            .elements()
            .filter(|e| e.src == Src::Sprite)
            .filter_map(|e| {
                let Id::S(n) = e.id else { return None };
                let m = self.store.motion(&e.id).unwrap_or_default();
                Some(LiveSprite {
                    n,
                    win: e.win,
                    rect: e.rect,
                    colour: e.role.clone(),
                    rgb: m.rgb,
                    vel_frame: e.vel,
                    vel: m.vel,
                    seen_us: m.seen_us,
                })
            })
            .collect();
        self.live.set_sprites(SpriteSnap { capture_us, sprites });
    }

    /// Step 2 of a frame: sprites in canvases (and the display's state on a first look).
    /// `u` None is a first look. Short; publishes sprites to the live layer.
    pub fn fast(&mut self, d: u32, o: (i32, i32), f: &Frame, u: Option<&Update>, capture_us: u64) -> FastOut {
        self.stats.frames += 1;
        self.take_pending_values();
        if !self.store.settings.enabled {
            return FastOut {
                skip: true,
                ..FastOut::default()
            };
        }
        let canvases = self.canvases_frame(o, f);
        let first = u.is_none() || !self.disp.contains_key(&d);
        let mut out = FastOut::default();
        if first {
            self.disp.insert(d, Disp::default());
            for (w, c) in &canvases {
                self.sprite_changes(d, *w, f, o, None, *c, capture_us);
            }
            out.look = true;
        } else if let Some(u) = u {
            if u.is_empty() {
                out.skip = true;
                return out;
            }
            let masks = self.masks_frame(o);
            let dirty = subtract_all(&u.dirty, &masks);
            let mut per_canvas: BTreeMap<u32, Vec<Rect>> = BTreeMap::new();
            for r in &dirty {
                for (w, c) in &canvases {
                    if let Some(i) = r.intersect(c) {
                        per_canvas.entry(*w).or_default().push(i);
                    }
                }
            }
            for (w, c) in &canvases {
                if let Some(rs) = per_canvas.get(w) {
                    let rs = rs.clone();
                    out.text_regions.extend(self.sprite_changes(d, *w, f, o, Some(&rs), *c, capture_us));
                }
            }
        }
        if !canvases.is_empty() {
            self.publish_sprites(capture_us);
        }
        out
    }

    /// Step 3a: what the slow pass will read for this frame (`u` None on a first look). Applies
    /// moves to the store and takes the OCR reader, detector and scratch buffers out until
    /// [`Perceiver::apply`] puts them back.
    pub fn plan(&mut self, d: u32, o: (i32, i32), f: &Frame, u: Option<&Update>, fo: &FastOut) -> SlowPlan {
        let mut plan = SlowPlan {
            o,
            skip: fo.skip,
            reads: Vec::new(),
            det_regions: Vec::new(),
            touched: Vec::new(),
            ocr_on: self.store.settings.ocr,
            ocr: None,
            det: None,
            scratch: classic::Scratch::default(),
            ocr_calls: 0,
            ocr_us: 0,
            classic_us: 0,
            det_runs: 0,
            det_us: 0,
            t0: Instant::now(),
        };
        if plan.skip {
            return plan;
        }
        let read = |region: Rect, masks: &[Rect], no_boxes: Vec<Rect>| Read {
            region,
            masks: masks.to_vec(),
            no_boxes,
            words: Vec::new(),
            dets: Vec::new(),
            area: Rect::default(),
        };
        let det_on = self.det.is_some() && self.store.settings.detector;
        let masks = self.masks_frame(o);
        let canvases = self.canvases_frame(o, f);
        let no_boxes: Vec<Rect> = canvases.iter().map(|c| c.1).collect();
        match (fo.look, u) {
            (true, _) | (false, None) => {
                plan.reads.push(read(f.bounds(), &masks, no_boxes));
                if det_on {
                    plan.det_regions = self.windows_on(f, o).into_iter().map(|w| (w, Vec::new())).collect();
                }
                plan.touched = vec![f.bounds()];
            }
            (false, Some(u)) => {
                for m in &u.moves {
                    let src = to_screen(&m.src, o);
                    let dst = to_screen(&m.dst(), o);
                    self.store.apply_scroll(src, m.dx, m.dy, dst);
                    if let Some(ds) = self.disp.get_mut(&d) {
                        ds.hashes.retain(|r, _| !r.overlaps(&m.dst()));
                    }
                }
                let dirty = subtract_all(&u.dirty, &masks);
                let mut plain: Vec<Rect> = Vec::new();
                for r in &dirty {
                    let mut rest = vec![*r];
                    for (_, c) in &canvases {
                        if r.overlaps(c) {
                            rest = subtract_all(&rest, &[*c]);
                        }
                    }
                    plain.extend(rest);
                }
                // Windows that changed a lot are read whole.
                let mut whole: Vec<Rect> = Vec::new();
                for w in self.windows_on(f, o) {
                    let changed: i64 = plain.iter().filter_map(|r| r.intersect(&w)).map(|r| r.area()).sum();
                    if changed as f32 > w.area() as f32 * self.big_change && !canvases.iter().any(|c| c.1.overlaps(&w)) {
                        whole.push(w);
                    }
                }
                for w in &whole {
                    plan.reads.push(read(*w, &masks, no_boxes.clone()));
                    if det_on {
                        plan.det_regions.push((*w, Vec::new()));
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
                for r in &fo.text_regions {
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
                    plan.reads.push(read(g, &masks, in_canvas));
                }
                plan.touched = u.touched();
            }
        }
        if !plan.reads.is_empty() {
            plan.ocr = self.ocr.take();
            plan.scratch = std::mem::take(&mut self.scratch);
        }
        if !plan.det_regions.is_empty() {
            plan.det = self.det.take();
        }
        plan
    }

    /// Step 3c: the read results into the store, then watches. Puts the readers back (unless
    /// new ones were set meanwhile).
    pub fn apply(&mut self, f: &Frame, mut plan: SlowPlan) {
        if self.ocr.is_none() {
            self.ocr = plan.ocr.take();
        }
        if self.det.is_none() {
            self.det = plan.det.take();
        }
        if !plan.reads.is_empty() {
            self.scratch = std::mem::take(&mut plan.scratch);
        }
        if plan.skip {
            return;
        }
        self.stats.ocr_calls += plan.ocr_calls;
        self.stats.ocr_us += plan.ocr_us;
        self.stats.classic_us += plan.classic_us;
        self.stats.det_runs += plan.det_runs;
        self.stats.det_us += plan.det_us;
        let o = plan.o;
        for r in std::mem::take(&mut plan.reads) {
            self.apply_read(o, r);
        }
        if self.store.settings.detector {
            for (w, boxes) in std::mem::take(&mut plan.det_regions) {
                if plan.det_runs > 0 {
                    self.apply_detector(o, w, boxes);
                }
            }
        }
        self.finish(f, o, &plan.touched, plan.t0);
    }

    /// First look at display `d` whose top-left is at screen `o`.
    pub fn look(&mut self, d: u32, o: (i32, i32), f: &Frame) {
        let t = self.live.now_us();
        self.look_at(d, o, f, t);
    }

    /// `look` for a frame captured at `capture_us` (store clock).
    pub fn look_at(&mut self, d: u32, o: (i32, i32), f: &Frame, capture_us: u64) {
        self.live.on_frame(o, f, &[f.bounds()], capture_us);
        let fo = self.fast(d, o, f, None, capture_us);
        let mut plan = self.plan(d, o, f, None, &fo);
        plan.read(f);
        self.apply(f, plan);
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
        let t = self.live.now_us();
        self.update_at(d, o, f, u, t);
    }

    /// `update` for a frame captured at `capture_us` (store clock).
    pub fn update_at(&mut self, d: u32, o: (i32, i32), f: &Frame, u: &Update, capture_us: u64) {
        if !self.store.settings.enabled || u.is_empty() {
            self.stats.frames += 1;
            return;
        }
        self.live.on_frame(o, f, &u.touched(), capture_us);
        let fo = self.fast(d, o, f, Some(u), capture_us);
        let mut plan = self.plan(d, o, f, Some(u), &fo);
        plan.read(f);
        self.apply(f, plan);
    }

    fn finish(&mut self, f: &Frame, o: (i32, i32), touched_frame: &[Rect], t0: Instant) {
        self.store.commit();
        let changed = self.store.take_touched();
        let touched: Vec<Rect> = touched_frame.iter().map(|r| to_screen(r, o)).collect();
        if !self.watches.is_empty() {
            self.watches.eval(&self.store, Some((f, o)), &touched, &changed);
        }
        if self.store.seq() != self.texts_seq {
            self.texts_seq = self.store.seq();
            let texts: Vec<(Rect, String)> = self
                .store
                .elements()
                .filter(|e| e.is_visual() && !e.text.is_empty())
                .map(|e| (e.rect, e.text.clone()))
                .collect();
            self.live.set_texts(texts);
        }
        self.stats.last_us = t0.elapsed().as_micros() as u64;
    }
}
