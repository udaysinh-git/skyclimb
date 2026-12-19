//! The element store: windows, elements from UI Automation and from pixels, a sequence number
//! that moves on every change, and the snapshots that deltas are computed from. Memory only.

use std::collections::{BTreeMap, VecDeque};

use crate::feed::{FeedEvent, UiaElement, UiaWindow};
use crate::geom::{Rect, subtract_all};
use crate::privacy::Settings;
use crate::scene::{self, Id, Rendered, Scroll, Snap, View, WinView, st};

/// Where an element came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Src {
    Uia,
    /// Text read by Windows.Media.Ocr (alone or inside a detected box).
    Ocr,
    /// Classical pixel detection (boxes, fields, checkboxes, small icons).
    Px,
    /// The icon detector.
    Det,
    Sprite,
}

#[derive(Clone, Debug, PartialEq)]
pub struct El {
    pub id: Id,
    pub win: u32,
    pub role: String,
    pub text: String,
    pub ocr: bool,
    pub value: Option<String>,
    pub state: u16,
    /// Physical screen pixels.
    pub rect: Rect,
    pub src: Src,
    /// UIA tree order.
    pub order: u32,
    /// Sprites: pixels per frame.
    pub vel: (f32, f32),
    /// Seq of the last change.
    pub changed: u64,
}

impl El {
    pub fn is_visual(&self) -> bool {
        matches!(self.src, Src::Ocr | Src::Px | Src::Det)
    }
}

/// An element found in pixels, before it has an id.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub role: String,
    pub text: String,
    pub ocr: bool,
    pub state: u16,
    pub rect: Rect,
    pub src: Src,
}

/// What the sprite tracker knows about a sprite beyond its box and colour name.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Motion {
    /// Mean colour, 0xRRGGBB.
    pub rgb: u32,
    /// Pixels per second, smoothed over frames.
    pub vel: (f32, f32),
    /// Capture time of the frame it was last seen in (store clock, microseconds).
    pub seen_us: u64,
}

#[derive(Clone, Debug, Default)]
struct Win {
    info: UiaWindow,
    excluded: bool,
    canvas: Option<Rect>,
    focus: Option<u64>,
}

/// Which windows a scene shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Foreground,
    Window(u32),
    /// Every window whose centre is on this display rect, top first.
    Display(Rect),
    All,
}

const KEEP_SNAPS: usize = 16;

#[derive(Default)]
pub struct Store {
    pub settings: Settings,
    seq: u64,
    dirty: bool,
    wins: BTreeMap<u32, Win>,
    fg: Option<u32>,
    els: BTreeMap<Id, El>,
    next_v: u32,
    next_s: u32,
    snaps: VecDeque<(u64, Snap)>,
    scrolls: Vec<(u64, Scroll)>,
    /// Ids changed since the last `take_touched`.
    touched: Vec<Id>,
    motion: std::collections::HashMap<Id, Motion>,
    /// Windows fed with a number another window already had: never described, always masked.
    extra: Vec<UiaWindow>,
    /// Allow-list mode: only the visible parts of these windows are analysed.
    allow: Option<Vec<u32>>,
    /// Window masks for the current windows (see `window_masks`).
    win_masks: Vec<Rect>,
}

/// A window for mask building: rect, z, masked, allowed.
type WinMask = (Rect, u32, bool, bool);

/// Far beyond any desktop: the area an allow list subtracts its windows from.
const EVERYWHERE: Rect = Rect::new(-100_000, -100_000, 200_000, 200_000);

fn uia_state(e: &UiaElement) -> u16 {
    let mut s = 0;
    if !e.enabled {
        s |= st::DISABLED;
    }
    match e.toggle {
        Some(1) => s |= st::CHECKED,
        Some(2) => s |= st::MIXED,
        _ => {}
    }
    if e.selected {
        s |= st::SELECTED;
    }
    match e.expanded {
        Some(true) => s |= st::EXPANDED,
        Some(false) => s |= st::COLLAPSED,
        None => {}
    }
    if e.password {
        s |= st::PASSWORD;
    }
    s
}

/// Roles whose UIA name or value already says what pixels there show.
const TEXTY: &[&str] = &[
    "edit",
    "text",
    "button",
    "checkbox",
    "radio",
    "listitem",
    "menuitem",
    "tabitem",
    "hyperlink",
    "combobox",
    "treeitem",
    "dataitem",
    "header",
    "headeritem",
    "title",
    "document",
    "spinner",
    "splitbutton",
    "menu",
    "statusbar",
    "tooltip",
];

impl Store {
    pub fn new(settings: Settings) -> Store {
        Store {
            settings,
            ..Store::default()
        }
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn elements(&self) -> impl Iterator<Item = &El> {
        self.els.values()
    }

    pub fn get(&self, id: &Id) -> Option<&El> {
        self.els.get(id)
    }

    pub fn foreground(&self) -> Option<u32> {
        self.fg
    }

    pub fn canvases(&self) -> Vec<(u32, Rect)> {
        self.wins.iter().filter_map(|(n, w)| w.canvas.map(|c| (*n, c))).collect()
    }

    pub fn window_rect(&self, n: u32) -> Option<Rect> {
        self.wins.get(&n).map(|w| w.info.rect)
    }

    fn touch(&mut self, id: Id) {
        self.dirty = true;
        self.touched.push(id);
    }

    pub fn take_touched(&mut self) -> Vec<Id> {
        std::mem::take(&mut self.touched)
    }

    /// Ends one step: the seq moves when something changed. Returns the seq now.
    pub fn commit(&mut self) -> u64 {
        if self.dirty {
            self.seq += 1;
            self.dirty = false;
            let seq = self.seq;
            for id in &self.touched {
                if let Some(e) = self.els.get_mut(id) {
                    e.changed = seq;
                }
            }
        }
        self.seq
    }

    /// Top window (not minimized, not own) containing the point, or 0 for the desktop.
    pub fn window_at(&self, x: i32, y: i32) -> u32 {
        let mut best: Option<(u32, u32)> = None;
        for (n, w) in &self.wins {
            if w.info.minimized || !w.info.rect.contains_pt(x, y) {
                continue;
            }
            if best.is_none_or(|(z, _)| w.info.z < z) {
                best = Some((w.info.z, *n));
            }
        }
        best.map(|b| b.1).unwrap_or(0)
    }

    /// Screen areas whose pixels are never analysed and never described: skyclimb's own windows,
    /// excluded apps, password fields.
    ///
    /// Window masks follow the z order (`UiaWindow::z`, 0 on top):
    /// - normal mode: a masked window (own, excluded, or fed with a number already taken) is
    ///   masked where it is visible, that is minus the parts of unmasked windows above it;
    /// - allow-list mode ([`Store::set_allow`]): everything is masked except the parts of allowed
    ///   windows that no other window covers. Windows the engine did not list, the desktop and
    ///   every other app are never read.
    pub fn masks(&self) -> Vec<Rect> {
        let mut m = self.win_masks.clone();
        m.extend(self.els.values().filter(|e| e.state & st::PASSWORD != 0).map(|e| e.rect));
        m
    }

    /// Allow-list mode: only the visible parts of windows `wN` in `wins` are analysed (test runs).
    /// None returns to normal mode.
    pub fn set_allow(&mut self, wins: Option<Vec<u32>>) {
        if self.allow != wins {
            self.allow = wins;
            self.dirty = true;
            self.window_masks();
            self.drop_masked();
            self.commit();
        }
    }

    pub fn allow(&self) -> Option<&[u32]> {
        self.allow.as_deref()
    }

    /// Recomputes the window masks from the windows, their z order and the allow list.
    fn window_masks(&mut self) {
        // (rect, z, masked, allowed)
        let mut all: Vec<WinMask> = Vec::new();
        for (n, w) in &self.wins {
            if w.info.minimized {
                continue;
            }
            let masked = w.info.own || w.excluded;
            let allowed = !masked && self.allow.as_ref().is_none_or(|a| a.contains(n));
            all.push((w.info.rect, w.info.z, masked, allowed));
        }
        for w in &self.extra {
            if !w.minimized {
                all.push((w.rect, w.z, true, false));
            }
        }
        let above =
            |z: u32, keep: &dyn Fn(&WinMask) -> bool| -> Vec<Rect> { all.iter().filter(|o| o.1 < z && keep(o)).map(|o| o.0).collect() };
        let mut out = Vec::new();
        match &self.allow {
            None => {
                for w in all.iter().filter(|w| w.2) {
                    // Unmasked windows on top of it show their own pixels.
                    out.extend(subtract_all(&[w.0], &above(w.1, &|o| !o.2)));
                }
            }
            Some(_) => {
                let mut visible = Vec::new();
                for w in all.iter().filter(|w| w.3) {
                    visible.extend(subtract_all(&[w.0], &above(w.1, &|o| !o.3)));
                }
                out = subtract_all(&[EVERYWHERE], &visible);
            }
        }
        self.win_masks = out;
    }

    /// Pixel elements under a mask go.
    fn drop_masked(&mut self) {
        let masks = self.masks();
        let hit: Vec<Id> = self
            .els
            .values()
            .filter(|e| e.src != Src::Uia && masks.iter().any(|m| m.overlaps(&e.rect)))
            .map(|e| e.id)
            .collect();
        for id in hit {
            self.els.remove(&id);
            self.touch(id);
        }
    }

    /// True when UIA already describes the text in `r`: it lies inside an element of a text-bearing
    /// role that has a name or value, in a window that is not a canvas there.
    pub fn uia_covers(&self, r: &Rect) -> bool {
        let (cx, cy) = r.center();
        let w = self.window_at(cx, cy);
        if let Some(c) = self.wins.get(&w).and_then(|w| w.canvas)
            && c.overlaps(r)
        {
            return false;
        }
        self.els.values().any(|e| {
            e.src == Src::Uia
                && e.win == w
                && TEXTY.contains(&e.role.as_str())
                && (!e.text.is_empty() || e.value.is_some())
                && e.rect.inflate(2, 2).contains(r)
        })
    }

    /// True when a UIA element of the window there has about this box.
    pub fn uia_box(&self, r: &Rect) -> bool {
        let (cx, cy) = r.center();
        let w = self.window_at(cx, cy);
        self.els.values().any(|e| e.src == Src::Uia && e.win == w && e.rect.iou(r) > 0.5)
    }

    pub fn feed(&mut self, ev: FeedEvent) {
        match ev {
            FeedEvent::Windows(list) => self.set_windows(list),
            FeedEvent::Foreground(n) => {
                if self.fg != Some(n) {
                    self.fg = Some(n);
                    self.dirty = true;
                }
            }
            FeedEvent::Elements { win, elements, complete } => self.set_elements(win, elements, complete),
            FeedEvent::Changed { win, element } => self.set_elements(win, vec![element], false),
            FeedEvent::Removed { win, refs } => {
                for r in refs {
                    let id = Id::E { win, r };
                    if self.els.remove(&id).is_some() {
                        self.touch(id);
                    }
                }
            }
            FeedEvent::Focus { win, r } => {
                if let Some(w) = self.wins.get_mut(&win)
                    && w.focus != Some(r)
                {
                    w.focus = Some(r);
                    self.dirty = true;
                }
            }
            FeedEvent::Canvas { win, rect } => {
                if let Some(w) = self.wins.get_mut(&win)
                    && w.canvas != rect
                {
                    w.canvas = rect;
                    self.dirty = true;
                }
            }
        }
        self.commit();
    }

    fn set_windows(&mut self, list: Vec<UiaWindow>) {
        let mut next: BTreeMap<u32, Win> = BTreeMap::new();
        let mut extra: Vec<UiaWindow> = Vec::new();
        for info in list {
            if next.contains_key(&info.n) {
                // A number already taken (two own windows fed as w0, say): keep it as a mask
                // instead of letting it replace the first.
                extra.push(info);
                continue;
            }
            let excluded = self.settings.excluded(&info.app);
            let old = self.wins.remove(&info.n);
            let w = match old {
                Some(mut w) => {
                    if w.info != info || w.excluded != excluded {
                        self.dirty = true;
                    }
                    w.info = info;
                    w.excluded = excluded;
                    w
                }
                None => {
                    self.dirty = true;
                    Win {
                        info,
                        excluded,
                        ..Win::default()
                    }
                }
            };
            next.insert(w.info.n, w);
        }
        if !self.wins.is_empty() {
            self.dirty = true;
        }
        self.wins = next;
        if self.extra != extra {
            self.extra = extra;
            self.dirty = true;
        }
        self.window_masks();
        if self.fg.is_some_and(|f| !self.wins.contains_key(&f)) {
            self.fg = None;
        }
        // Elements of windows that left, are own or excluded go; pixel elements are re-homed.
        let gone: Vec<Id> = self
            .els
            .values()
            .filter(|e| match self.wins.get(&e.win) {
                None => e.win != 0 || e.src == Src::Uia,
                Some(w) => w.info.own || w.excluded,
            })
            .map(|e| e.id)
            .collect();
        for id in gone {
            self.els.remove(&id);
            self.touch(id);
        }
        let masks = self.masks();
        let moves: Vec<(Id, u32, bool)> = self
            .els
            .values()
            .filter(|e| e.src != Src::Uia)
            .map(|e| {
                let (cx, cy) = e.rect.center();
                (e.id, self.window_at(cx, cy), masks.iter().any(|m| m.overlaps(&e.rect)))
            })
            .collect();
        for (id, w, masked) in moves {
            if masked {
                self.els.remove(&id);
                self.touch(id);
            } else if let Some(e) = self.els.get_mut(&id)
                && e.win != w
            {
                e.win = w;
                self.touch(id);
            }
        }
    }

    fn set_elements(&mut self, win: u32, list: Vec<UiaElement>, complete: bool) {
        let Some(w) = self.wins.get(&win) else { return };
        if w.info.own || w.excluded {
            return;
        }
        let mut live = std::collections::HashSet::new();
        for (i, e) in list.into_iter().enumerate() {
            let id = Id::E { win, r: e.r };
            live.insert(e.r);
            if e.focused
                && let Some(w) = self.wins.get_mut(&win)
                && w.focus != Some(e.r)
            {
                w.focus = Some(e.r);
                self.dirty = true;
            }
            if e.offscreen {
                if self.els.remove(&id).is_some() {
                    self.touch(id);
                }
                continue;
            }
            let state = uia_state(&e);
            let value = if e.password { None } else { e.value.filter(|v| !v.is_empty()) };
            let order = self.els.get(&id).map(|o| o.order).filter(|_| !complete).unwrap_or(i as u32);
            let el = El {
                id,
                win,
                role: e.role,
                text: e.name,
                ocr: false,
                value,
                state,
                rect: e.rect,
                src: Src::Uia,
                order,
                vel: (0.0, 0.0),
                changed: self.seq,
            };
            match self.els.get_mut(&id) {
                Some(o) => {
                    let same = o.role == el.role && o.text == el.text && o.value == el.value && o.state == el.state && o.rect == el.rect;
                    if !same || o.order != el.order {
                        let changed = o.changed;
                        *o = el;
                        o.changed = changed;
                        if !same {
                            self.touch(id);
                        }
                    }
                }
                None => {
                    self.els.insert(id, el);
                    self.touch(id);
                }
            }
        }
        if complete {
            let gone: Vec<Id> = self
                .els
                .keys()
                .filter(|id| matches!(id, Id::E { win: w, r } if *w == win && !live.contains(r)))
                .copied()
                .collect();
            for id in gone {
                self.els.remove(&id);
                self.touch(id);
            }
        }
        // Pixel elements inside password fields go at once.
        let masks = self.masks();
        let hit: Vec<Id> = self
            .els
            .values()
            .filter(|e| e.src != Src::Uia && masks.iter().any(|m| m.overlaps(&e.rect)))
            .map(|e| e.id)
            .collect();
        for id in hit {
            self.els.remove(&id);
            self.touch(id);
        }
    }

    /// Pixel elements of the given sources whose centre lies in `region`.
    pub fn visual_in(&self, region: &Rect, srcs: &[Src]) -> Vec<Id> {
        self.els
            .values()
            .filter(|e| srcs.contains(&e.src))
            .filter(|e| {
                let (cx, cy) = e.rect.center();
                region.contains_pt(cx, cy)
            })
            .map(|e| e.id)
            .collect()
    }

    /// Replaces the pixel elements of sources `srcs` centred in `region` with `found`, keeping ids
    /// of elements that are still there (same place, or same text on the same row).
    pub fn replace_region(&mut self, region: Rect, found: Vec<Found>, srcs: &[Src]) {
        let masks = self.masks();
        let found: Vec<Found> = found.into_iter().filter(|f| !masks.iter().any(|m| m.overlaps(&f.rect))).collect();
        let old = self.visual_in(&region, srcs);
        let mut used = vec![false; old.len()];
        let mut assign: Vec<Option<usize>> = vec![None; found.len()];
        // Best pairs first: score every (found, old) pair, take greedily.
        let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
        for (fi, f) in found.iter().enumerate() {
            for (oi, id) in old.iter().enumerate() {
                let o = &self.els[id];
                if kind(&o.role) != kind(&f.role) {
                    continue;
                }
                let iou = o.rect.iou(&f.rect);
                let same_text = !f.text.is_empty() && o.text == f.text;
                let row = o.rect.row_overlap(&f.rect);
                let xo = {
                    let l = o.rect.x.max(f.rect.x);
                    let r = o.rect.right().min(f.rect.right());
                    (r - l).max(0) as f32 / o.rect.w.min(f.rect.w).max(1) as f32
                };
                let (ocx, ocy) = o.rect.center();
                let (fcx, fcy) = f.rect.center();
                let d = (((ocx - fcx).pow(2) + (ocy - fcy).pow(2)) as f32).sqrt();
                let score = if iou > 0.3 {
                    1.0 + iou
                } else if row > 0.6 && xo > 0.5 {
                    0.8 + xo * 0.1
                } else if same_text && d < 60.0 {
                    0.5
                } else {
                    continue;
                };
                pairs.push((score + if same_text { 0.5 } else { 0.0 }, fi, oi));
            }
        }
        pairs.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        for (_, fi, oi) in pairs {
            if assign[fi].is_none() && !used[oi] {
                assign[fi] = Some(oi);
                used[oi] = true;
            }
        }
        for (oi, id) in old.iter().enumerate() {
            if !used[oi] {
                self.els.remove(id);
                self.touch(*id);
            }
        }
        for (fi, f) in found.into_iter().enumerate() {
            let (cx, cy) = f.rect.center();
            let win = self.window_at(cx, cy);
            match assign[fi] {
                Some(oi) => {
                    let id = old[oi];
                    let o = self.els.get_mut(&id).expect("matched element");
                    if o.text != f.text || o.state != f.state || o.rect != f.rect || o.role != f.role || o.ocr != f.ocr || o.win != win {
                        o.text = f.text;
                        o.state = f.state;
                        o.rect = f.rect;
                        o.role = f.role;
                        o.ocr = f.ocr;
                        o.src = f.src;
                        o.win = win;
                        self.touch(id);
                    }
                }
                None => {
                    self.next_v += 1;
                    let id = Id::V(self.next_v);
                    self.els.insert(
                        id,
                        El {
                            id,
                            win,
                            role: f.role,
                            text: f.text,
                            ocr: f.ocr,
                            value: None,
                            state: f.state,
                            rect: f.rect,
                            src: f.src,
                            order: 0,
                            vel: (0.0, 0.0),
                            changed: self.seq,
                        },
                    );
                    self.touch(id);
                }
            }
        }
    }

    /// A new sprite id.
    pub fn new_sprite_id(&mut self) -> Id {
        self.next_s += 1;
        Id::S(self.next_s)
    }

    /// Sets a sprite (insert or update). Velocity alone does not count as a change.
    pub fn put_sprite(&mut self, id: Id, colour: &str, rect: Rect, vel: (f32, f32)) {
        let (cx, cy) = rect.center();
        let win = self.window_at(cx, cy);
        match self.els.get_mut(&id) {
            Some(e) => {
                let moved = e.rect != rect || e.role != colour || e.win != win;
                e.vel = vel;
                if moved {
                    e.rect = rect;
                    e.role = colour.to_string();
                    e.win = win;
                    self.touch(id);
                }
            }
            None => {
                self.els.insert(
                    id,
                    El {
                        id,
                        win,
                        role: colour.to_string(),
                        text: String::new(),
                        ocr: false,
                        value: None,
                        state: 0,
                        rect,
                        src: Src::Sprite,
                        order: 0,
                        vel,
                        changed: self.seq,
                    },
                );
                self.touch(id);
            }
        }
    }

    pub fn remove(&mut self, id: Id) {
        self.motion.remove(&id);
        if self.els.remove(&id).is_some() {
            self.touch(id);
        }
    }

    /// Records a sprite's mean colour and velocity in pixels per second (not a change).
    pub fn set_motion(&mut self, id: Id, m: Motion) {
        self.motion.insert(id, m);
    }

    /// Mean colour and velocity of sprite `sN`, while it exists.
    pub fn motion(&self, id: &Id) -> Option<Motion> {
        if !self.els.contains_key(id) {
            return None;
        }
        self.motion.get(id).copied()
    }

    /// The element with keyboard focus in window `wN` (from `Focus` events and `focused` in reads).
    pub fn focus_of(&self, win: u32) -> Option<u64> {
        self.wins.get(&win).and_then(|w| w.focus)
    }

    /// True for the UIA element that has keyboard focus in its window.
    pub fn is_focused(&self, id: &Id) -> bool {
        match id {
            Id::E { win, r } => self.focus_of(*win) == Some(*r),
            _ => false,
        }
    }

    /// A value-changed event: sets element `eN`'s value without a full read. Password fields keep
    /// no value. Returns true when it changed.
    pub fn set_value(&mut self, win: u32, r: u64, value: Option<String>) -> bool {
        let id = Id::E { win, r };
        let Some(e) = self.els.get_mut(&id) else { return false };
        let value = if e.state & st::PASSWORD != 0 {
            None
        } else {
            value.filter(|v| !v.is_empty())
        };
        if e.value == value {
            return false;
        }
        e.value = value;
        self.touch(id);
        true
    }

    /// Windows as the engine fed them, with exclusion and focus, top of the z order first.
    pub fn window_list(&self) -> Vec<(UiaWindow, bool, Option<u64>)> {
        let mut v: Vec<(UiaWindow, bool, Option<u64>)> = self.wins.values().map(|w| (w.info.clone(), w.excluded, w.focus)).collect();
        v.sort_by_key(|(w, _, _)| w.z);
        v
    }

    /// A region scrolled or moved: elements centred in `src` shift by dx, dy; pixel elements that
    /// end outside `clip` (what is still visible of the region) are dropped.
    pub fn apply_scroll(&mut self, src: Rect, dx: i32, dy: i32, clip: Rect) {
        let (cx, cy) = src.center();
        let win = self.window_at(cx, cy);
        // Pixel elements that the moved pixels now cover are gone (a row scrolled out of view).
        let covered: Vec<Id> = self
            .els
            .values()
            .filter(|e| e.win == win && e.is_visual())
            .filter(|e| {
                let (x, y) = e.rect.center();
                clip.contains_pt(x, y) && !src.contains_pt(x, y)
            })
            .map(|e| e.id)
            .collect();
        for id in covered {
            self.els.remove(&id);
            self.touch(id);
        }
        let hit: Vec<Id> = self
            .els
            .values()
            .filter(|e| e.win == win && e.src != Src::Sprite)
            .filter(|e| {
                let (x, y) = e.rect.center();
                src.contains_pt(x, y)
            })
            .map(|e| e.id)
            .collect();
        if hit.is_empty() {
            return;
        }
        for id in hit {
            let e = self.els.get_mut(&id).expect("hit");
            e.rect = e.rect.translate(dx, dy);
            let (x, y) = e.rect.center();
            let visual = e.is_visual();
            if visual && !clip.contains_pt(x, y) {
                self.els.remove(&id);
            }
            self.touch(id);
        }
        self.scrolls.push((self.seq + 1, Scroll { win, region: src, dx, dy }));
        self.dirty = true;
        // Scrolls older than every kept snapshot are not needed.
        if let Some((oldest, _)) = self.snaps.front() {
            let oldest = *oldest;
            self.scrolls.retain(|(s, _)| *s > oldest);
        }
    }

    fn win_view(&self, n: u32, w: &Win) -> WinView {
        let (cx, cy) = w.info.rect.center();
        WinView {
            title: if w.excluded { String::new() } else { scene::clip(&w.info.title) },
            app: if w.excluded { String::new() } else { w.info.app.clone() },
            cx,
            cy,
            w: w.info.rect.w,
            h: w.info.rect.h,
            focus: w
                .focus
                .filter(|r| self.els.contains_key(&Id::E { win: n, r: *r }))
                .map(|r| format!("e{r}")),
            excluded: w.excluded,
            canvas: w.canvas,
        }
    }

    pub fn view(e: &El) -> View {
        let (cx, cy) = e.rect.center();
        let order = match e.id {
            Id::E { .. } => (0u8, e.order as i64, 0i64),
            Id::V(_) => (1, (cy / 8) as i64, cx as i64),
            Id::S(n) => (2, n as i64, 0),
        };
        View {
            role: e.role.clone(),
            text: scene::clip(&e.text),
            ocr: e.ocr,
            value: e.value.as_deref().map(scene::clip),
            state: e.state,
            cx,
            cy,
            w: e.rect.w,
            h: e.rect.h,
            sized: e.role != "text",
            vel: (e.src == Src::Sprite).then(|| (e.vel.0.round() as i32, e.vel.1.round() as i32)),
            order,
        }
    }

    /// The whole current state as a snapshot.
    pub fn snap(&self) -> Snap {
        let mut s = Snap {
            fg: self.fg,
            ..Snap::default()
        };
        for (n, w) in &self.wins {
            if w.info.own || w.info.minimized {
                continue;
            }
            s.wins.insert(*n, self.win_view(*n, w));
        }
        for e in self.els.values() {
            if e.win != 0 && !s.wins.contains_key(&e.win) {
                continue;
            }
            if e.win != 0 && s.wins[&e.win].excluded {
                continue;
            }
            s.els.entry(e.win).or_default().insert(e.id.label(), Store::view(e));
        }
        s
    }

    fn keep_snap(&mut self, snap: Snap) {
        if self.snaps.back().is_some_and(|(s, _)| *s == self.seq) {
            return;
        }
        self.snaps.push_back((self.seq, snap));
        while self.snaps.len() > KEEP_SNAPS {
            self.snaps.pop_front();
        }
    }

    fn windows_for(&self, t: Target, snap: &Snap) -> Vec<u32> {
        let mut by_z: Vec<(u32, u32)> = self
            .wins
            .iter()
            .filter(|(n, _)| snap.wins.contains_key(n))
            .map(|(n, w)| (w.info.z, *n))
            .collect();
        by_z.sort();
        match t {
            Target::Window(n) => vec![n],
            Target::Foreground => match self.fg {
                Some(f) => vec![f],
                None => by_z.first().map(|x| vec![x.1]).unwrap_or_default(),
            },
            Target::Display(d) => {
                let mut v: Vec<u32> = by_z
                    .iter()
                    .filter(|(_, n)| {
                        let r = self.wins[n].info.rect;
                        let (cx, cy) = r.center();
                        d.contains_pt(cx, cy)
                    })
                    .map(|x| x.1)
                    .collect();
                v.push(0);
                v
            }
            Target::All => {
                let mut v: Vec<u32> = by_z.iter().map(|x| x.1).collect();
                v.push(0);
                v
            }
        }
    }

    /// The full scene of `t`; `budget` 0 means the settings' first-look budget, `usize::MAX` none.
    pub fn scene(&mut self, t: Target, budget: usize) -> Rendered {
        if !self.settings.enabled {
            return off(self.seq);
        }
        let snap = self.snap();
        let wins = self.windows_for(t, &snap);
        let b = match budget {
            0 => self.settings.first_look_budget,
            usize::MAX => 0,
            b => b,
        };
        let r = scene::render_full(&snap, &wins, self.seq, b);
        self.keep_snap(snap);
        r
    }

    /// What changed since `since` (a seq from an earlier scene or delta). When that state is no
    /// longer kept, a full scene of the foreground window comes back instead.
    pub fn delta(&mut self, since: u64, budget: usize) -> Rendered {
        if !self.settings.enabled {
            return off(self.seq);
        }
        let Some(old) = self.snaps.iter().find(|(s, _)| *s == since).map(|(_, s)| s.clone()) else {
            return self.scene(Target::Foreground, 0);
        };
        let snap = self.snap();
        let scrolls: Vec<Scroll> = self.scrolls.iter().filter(|(s, _)| *s > since).map(|(_, s)| *s).collect();
        let b = match budget {
            0 => self.settings.delta_budget,
            usize::MAX => 0,
            b => b,
        };
        let r = scene::render_delta(&old, &snap, &scrolls, since, self.seq, b);
        self.keep_snap(snap);
        r
    }
}

fn off(seq: u64) -> Rendered {
    let text = "<screen off>\n</screen>".to_string();
    Rendered {
        tokens: crate::tokens::estimate(&text),
        text,
        seq,
        empty: true,
        truncated: false,
    }
}

/// Matching classes: text never matches a box, and so on.
fn kind(role: &str) -> u8 {
    match role {
        "text" => 0,
        "icon" => 2,
        _ => 1,
    }
}
