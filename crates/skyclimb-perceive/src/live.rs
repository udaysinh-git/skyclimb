//! The live layer: what a frame-rate consumer (the reflex runtime) reads without taking the
//! `Perceiver` lock, and how it learns that something changed.
//!
//! - Watched regions ([`Live::watch_region`]): a screen rect or a window-relative rect. On every
//!   frame that touches one, before any OCR or scene work, the capture thread computes its
//!   features from the frame in place (no frame copy): colour presence and count, blobs of a
//!   colour with box, centroid, mean colour and velocity in pixels per second, mean colour, a
//!   change flag, an exact hash and a 64-bit perceptual hash, and the pixels themselves when
//!   asked for.
//! - Text in a region: hashed every frame, read by OCR on a worker thread only when the hash
//!   changed, at most once per `min_interval_ms`, with the capture time of the pixels it read.
//! - Sprites with mean RGB and velocity in pixels per second, published after the sprite pass.
//! - UI Automation: a snapshot of windows and elements with a focus bit, a ring of change events
//!   (value, name, state, focus), and an engine callback that reads one element's value on demand.
//! - Wake-ups: a generation counter with a condvar and callbacks, each carrying the capture time,
//!   so a consumer sleeps until something changed and can measure screen-to-input latency.
//!
//! Times are microseconds on the store clock ([`Live::now_us`]).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::feed::UiaWindow;
use crate::frame::{Frame, luma, rgb};
use crate::geom::Rect;
use crate::ocr::{TextReader, Word, phrases};
use crate::sprites::{predict_rect, smooth};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

// ------------------------------------------------------------------------------------------------
// Region specs and features

/// Where a watched region is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Physical screen pixels.
    Screen(Rect),
    /// Pixels relative to the top left of window `wN` (follows the window when it moves).
    Window { win: u32, rect: Rect },
}

/// Pixels whose every channel is within `tol` of `rgb` (0xRRGGBB). Blobs smaller than `min_px`
/// are left out of the blob list (they still count in `count`). With `bg`, the opposite against
/// the region's own background: pixels with some channel more than `tol` from the region's most
/// common colour in that frame (`rgb` unused), so dark-on-light and light-on-dark both match.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColourQuery {
    pub rgb: u32,
    pub tol: u8,
    pub min_px: u32,
    pub bg: bool,
}

impl ColourQuery {
    pub fn new(rgb: u32, tol: u8) -> ColourQuery {
        ColourQuery {
            rgb: rgb & 0x00ff_ffff,
            tol,
            min_px: 1,
            bg: false,
        }
    }

    /// Anything that stands out from the region's background by more than `tol`.
    pub fn background(tol: u8) -> ColourQuery {
        ColourQuery {
            rgb: 0,
            tol,
            min_px: 1,
            bg: true,
        }
    }

    pub fn min(mut self, px: u32) -> ColourQuery {
        self.min_px = px;
        self
    }

    /// `#535353` or `535353`, with an optional `~30` tolerance; `bg~40` for the background mode.
    pub fn parse(s: &str) -> Option<ColourQuery> {
        let s = s.trim();
        if let Some(rest) = s.strip_prefix("bg") {
            let tol = match rest.strip_prefix('~') {
                Some(t) => t.trim().parse().ok()?,
                None if rest.is_empty() => 40,
                None => return None,
            };
            return Some(ColourQuery::background(tol));
        }
        let s = s.trim_start_matches('#');
        let (hex, tol) = match s.split_once('~') {
            Some((h, t)) => (h, t.trim().parse().ok()?),
            None => (s, 0),
        };
        if hex.len() != 6 {
            return None;
        }
        Some(ColourQuery::new(u32::from_str_radix(hex, 16).ok()?, tol))
    }

    #[inline]
    pub fn matches(&self, p: u32) -> bool {
        let (r, g, b) = rgb(p);
        let (wr, wg, wb) = rgb(self.rgb);
        let t = self.tol as i32;
        let near = (r - wr).abs() <= t && (g - wg).abs() <= t && (b - wb).abs() <= t;
        // In background mode `rgb` holds the frame's background (set per evaluation).
        near != self.bg
    }
}

/// OCR for a region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextOpts {
    /// At most one read per this many milliseconds (the newest pixels win).
    pub min_interval_ms: u32,
}

impl Default for TextOpts {
    fn default() -> Self {
        TextOpts { min_interval_ms: 250 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RegionSpec {
    pub place: Place,
    pub colours: Vec<ColourQuery>,
    /// Keep a copy of the region's pixels with each evaluation.
    pub pixels: bool,
    pub text: Option<TextOpts>,
}

impl RegionSpec {
    pub fn screen(r: Rect) -> RegionSpec {
        RegionSpec {
            place: Place::Screen(r),
            colours: Vec::new(),
            pixels: false,
            text: None,
        }
    }

    pub fn window(win: u32, r: Rect) -> RegionSpec {
        RegionSpec {
            place: Place::Window { win, rect: r },
            ..RegionSpec::screen(r)
        }
    }

    pub fn colour(mut self, q: ColourQuery) -> RegionSpec {
        if !self.colours.contains(&q) {
            self.colours.push(q);
        }
        self
    }

    pub fn with_pixels(mut self) -> RegionSpec {
        self.pixels = true;
        self
    }

    pub fn with_text(mut self, opts: TextOpts) -> RegionSpec {
        self.text = Some(opts);
        self
    }
}

/// One connected blob of a colour (4-neighbour), in screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlobF {
    pub rect: Rect,
    pub count: u32,
    pub centroid: (f32, f32),
    /// Mean colour of its pixels, 0xRRGGBB.
    pub rgb: u32,
    /// Pixels per second, smoothed over frames (0 until it was seen twice).
    pub vel: (f32, f32),
    /// Frames it has been followed for (0: new).
    pub age: u32,
    /// Capture time of the frame it was measured in.
    pub at_us: u64,
}

impl BlobF {
    /// Where the box will be at `t_us` (store clock) if it keeps its velocity.
    pub fn predict(&self, t_us: u64) -> Rect {
        predict_rect(self.rect, self.vel, self.at_us, t_us)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColourHits {
    pub query: ColourQuery,
    /// Matching pixels in the region.
    pub count: u32,
    /// Blobs of at least `min_px` pixels, largest first.
    pub blobs: Vec<BlobF>,
}

impl ColourHits {
    pub fn present(&self) -> bool {
        self.count >= self.query.min_px
    }
    pub fn leftmost(&self) -> Option<&BlobF> {
        self.blobs.iter().min_by_key(|b| b.rect.x)
    }
    pub fn rightmost(&self) -> Option<&BlobF> {
        self.blobs.iter().max_by_key(|b| b.rect.right())
    }
    pub fn top(&self) -> Option<&BlobF> {
        self.blobs.iter().min_by_key(|b| b.rect.y)
    }
    pub fn bottom(&self) -> Option<&BlobF> {
        self.blobs.iter().max_by_key(|b| b.rect.bottom())
    }
    pub fn largest(&self) -> Option<&BlobF> {
        self.blobs.iter().max_by_key(|b| b.count)
    }
    pub fn nearest(&self, x: i32, y: i32) -> Option<&BlobF> {
        let d = |b: &&BlobF| {
            let (dx, dy) = (b.centroid.0 - x as f32, b.centroid.1 - y as f32);
            dx * dx + dy * dy
        };
        self.blobs.iter().min_by(|a, b| d(a).total_cmp(&d(b)))
    }
}

/// A region's features after one frame.
#[derive(Clone, Debug)]
pub struct Features {
    /// Evaluations so far (1 for the first).
    pub evals: u64,
    /// When the frame showed on screen (store clock).
    pub capture_us: u64,
    /// When these features were ready.
    pub ready_us: u64,
    /// Screen pixels evaluated (the region clipped to its display).
    pub rect: Rect,
    /// Pixels differ from the previous evaluation.
    pub changed: bool,
    /// Evaluations whose pixels differed from the one before.
    pub changes: u64,
    /// FNV-1a of the pixels: equal pixels, equal hash.
    pub hash: u64,
    /// Difference hash over a 9x8 grid of mean brightness: near-equal pictures differ in few
    /// bits (see [`phash_distance`]).
    pub phash: u64,
    /// Mean colour, 0xRRGGBB.
    pub mean: u32,
    /// One entry per colour query, in the spec's order.
    pub colours: Vec<ColourHits>,
    /// Row by row, `rect.w * rect.h`, 0xAARRGGBB; masked pixels are 0. Only when asked for.
    pub pixels: Option<Arc<Vec<u32>>>,
}

impl Features {
    pub fn colour(&self, q: &ColourQuery) -> Option<&ColourHits> {
        self.colours.iter().find(|c| c.query == *q)
    }

    /// Capture to ready, microseconds.
    pub fn latency_us(&self) -> u64 {
        self.ready_us.saturating_sub(self.capture_us)
    }
}

/// Bits that differ between two perceptual hashes (0 to 64; under about 6 is the same picture).
pub fn phash_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// The text read in a region.
#[derive(Clone, Debug, PartialEq)]
pub struct TextRead {
    /// Phrases top to bottom, left to right, joined with spaces.
    pub text: String,
    /// Phrases with their screen boxes.
    pub phrases: Vec<(Rect, String)>,
    /// Capture time of the pixels that were read.
    pub capture_us: u64,
    /// When the read finished.
    pub read_us: u64,
    /// Reads whose text differed from the read before.
    pub changes: u64,
}

impl TextRead {
    /// How old the pixels behind this text are at `now_us`.
    pub fn age_us(&self, now_us: u64) -> u64 {
        now_us.saturating_sub(self.capture_us)
    }
}

// ------------------------------------------------------------------------------------------------
// Region cells

#[derive(Default)]
struct Track {
    done_first: bool,
    last_rect: Rect,
    hash: u64,
    changes: u64,
    prev: HashMap<ColourQuery, Vec<BlobF>>,
    text_hash: Option<u64>,
    buf: Vec<u32>,
    masked: Vec<bool>,
    mark: Vec<u8>,
    stack: Vec<u32>,
}

struct RegionCell {
    spec: Mutex<RegionSpec>,
    track: Mutex<Track>,
    feats: Mutex<Option<Arc<Features>>>,
    text: Mutex<Option<Arc<TextRead>>>,
    evals: AtomicU64,
    text_changes: AtomicU64,
    /// Evaluate on the next chance even if no frame touched it.
    force: AtomicBool,
}

/// A watched region. Clone it freely; dropping the last clone disarms it.
#[derive(Clone)]
pub struct RegionWatch {
    cell: Arc<RegionCell>,
}

impl std::fmt::Debug for RegionWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RegionWatch({:?})", lock(&self.cell.spec).place)
    }
}

impl RegionWatch {
    /// The newest features (None until the first frame was evaluated).
    pub fn features(&self) -> Option<Arc<Features>> {
        lock(&self.cell.feats).clone()
    }

    /// Evaluations so far: poll this to see whether there is anything new (one atomic load).
    pub fn evals(&self) -> u64 {
        self.cell.evals.load(Ordering::Acquire)
    }

    /// The newest OCR result (text regions only).
    pub fn text(&self) -> Option<Arc<TextRead>> {
        lock(&self.cell.text).clone()
    }

    /// Times the read text changed (one atomic load).
    pub fn text_changes(&self) -> u64 {
        self.cell.text_changes.load(Ordering::Acquire)
    }

    pub fn spec(&self) -> RegionSpec {
        lock(&self.cell.spec).clone()
    }

    /// Replaces the spec; the region is evaluated again on the next frame or idle check.
    pub fn set_spec(&self, spec: RegionSpec) {
        *lock(&self.cell.spec) = spec;
        self.cell.force.store(true, Ordering::Release);
    }

    /// Adds a colour query (false when it was there already).
    pub fn add_colour(&self, q: ColourQuery) -> bool {
        let mut s = lock(&self.cell.spec);
        if s.colours.contains(&q) {
            return false;
        }
        s.colours.push(q);
        self.cell.force.store(true, Ordering::Release);
        true
    }

    /// Turns pixel copies or text reading on for this region.
    pub fn want(&self, pixels: bool, text: Option<TextOpts>) {
        let mut s = lock(&self.cell.spec);
        let mut changed = false;
        if pixels && !s.pixels {
            s.pixels = true;
            changed = true;
        }
        if text.is_some() && s.text.is_none() {
            s.text = text;
            changed = true;
        }
        if changed {
            self.cell.force.store(true, Ordering::Release);
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Sprites, UIA, wake

/// A sprite as the fast path published it.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveSprite {
    /// `sN`.
    pub n: u32,
    pub win: u32,
    /// Screen pixels.
    pub rect: Rect,
    pub colour: String,
    /// Mean colour, 0xRRGGBB.
    pub rgb: u32,
    /// Pixels per frame (as scenes print it).
    pub vel_frame: (f32, f32),
    /// Pixels per second, smoothed.
    pub vel: (f32, f32),
    /// Capture time of the frame it was last seen in.
    pub seen_us: u64,
}

impl LiveSprite {
    pub fn predict(&self, t_us: u64) -> Rect {
        predict_rect(self.rect, self.vel, self.seen_us, t_us)
    }
}

#[derive(Clone, Debug, Default)]
pub struct SpriteSnap {
    pub capture_us: u64,
    pub sprites: Vec<LiveSprite>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveWindow {
    pub info: UiaWindow,
    pub excluded: bool,
    /// The element with keyboard focus (`eN`), when known.
    pub focus: Option<u64>,
    pub front: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveElement {
    pub win: u32,
    pub r: u64,
    pub role: String,
    pub name: String,
    /// Never set for password fields.
    pub value: Option<String>,
    pub rect: Rect,
    pub enabled: bool,
    pub focused: bool,
    pub checked: bool,
    pub password: bool,
    /// When the value was last set by a read, an event or a value read on demand.
    pub value_us: u64,
}

#[derive(Clone, Debug, Default)]
pub struct UiaSnap {
    /// Store seq it was built at.
    pub seq: u64,
    pub fg: Option<u32>,
    pub windows: Vec<LiveWindow>,
    pub elements: Vec<LiveElement>,
}

impl UiaSnap {
    pub fn element(&self, win: u32, r: u64) -> Option<&LiveElement> {
        self.elements.iter().find(|e| e.win == win && e.r == r)
    }
    pub fn window(&self, n: u32) -> Option<&LiveWindow> {
        self.windows.iter().find(|w| w.info.n == n)
    }
    pub fn window_by_hwnd(&self, hwnd: isize) -> Option<&LiveWindow> {
        self.windows.iter().find(|w| w.info.hwnd == hwnd)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Removed,
    Value,
    Name,
    /// Enabled, checked, password or another state bit.
    State,
    Rect,
    /// Gained keyboard focus.
    Focus,
}

/// One UI Automation change, as watchers see it.
#[derive(Clone, Debug, PartialEq)]
pub struct UiaChange {
    /// Increases by one per change.
    pub n: u64,
    pub win: u32,
    pub r: u64,
    pub kind: ChangeKind,
    /// When the engine saw it (the time it passed to `feed_at`), store clock.
    pub at_us: u64,
}

/// What the engine's on-demand value read returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ValueRead {
    pub value: Option<String>,
    /// IsPassword true, or unreadable: the value is dropped.
    pub password: bool,
    pub focused: bool,
}

/// Reads element `r` of window `wN` through UI Automation now (the engine provides it).
pub type ValueReader = dyn Fn(u32, u64) -> Option<ValueRead> + Send + Sync;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WakeKind {
    #[default]
    None,
    /// Watched regions were evaluated on a new frame.
    Regions,
    Sprites,
    Uia,
    Text,
}

/// One wake-up: what changed and when the change was on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wake {
    /// Increases by one per wake.
    pub seq: u64,
    pub kind: WakeKind,
    /// When the change showed (frame capture, UIA event or OCR'd pixels), store clock.
    pub capture_us: u64,
    /// When the store had it ready.
    pub ready_us: u64,
}

type Sub = Arc<dyn Fn(&Wake) + Send + Sync>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatStats {
    pub n: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    /// CPU time of the region evaluation itself (median), microseconds.
    pub eval_p50_us: u64,
}

#[derive(Default)]
struct LatLog {
    lat: VecDeque<u32>,
    cost: VecDeque<u32>,
    n: u64,
}

const LAT_KEEP: usize = 4096;
const EVENTS_KEEP: usize = 512;

fn pct(v: &mut [u32], p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p).round() as usize] as u64
}

// ------------------------------------------------------------------------------------------------
// Live

pub struct Live {
    epoch: Instant,
    regions: Mutex<Vec<Weak<RegionCell>>>,
    sprites: Mutex<Arc<SpriteSnap>>,
    uia: Mutex<Arc<UiaSnap>>,
    texts: Mutex<Arc<Vec<(Rect, String)>>>,
    masks: Mutex<Arc<Vec<Rect>>>,
    events: Mutex<VecDeque<UiaChange>>,
    next_event: AtomicU64,
    wake: Mutex<Wake>,
    cv: Condvar,
    subs: Mutex<Vec<(u64, Sub)>>,
    next_sub: AtomicU64,
    value_reader: Mutex<Option<Arc<ValueReader>>>,
    /// Values read on demand, for the store to take on its next step.
    pending_values: Mutex<Vec<(u32, u64, Option<String>)>>,
    ocr: Mutex<Option<OcrWorker>>,
    lat: Mutex<LatLog>,
}

impl Default for Live {
    fn default() -> Self {
        Live {
            epoch: Instant::now(),
            regions: Mutex::new(Vec::new()),
            sprites: Mutex::default(),
            uia: Mutex::default(),
            texts: Mutex::default(),
            masks: Mutex::default(),
            events: Mutex::new(VecDeque::new()),
            next_event: AtomicU64::new(1),
            wake: Mutex::new(Wake::default()),
            cv: Condvar::new(),
            subs: Mutex::new(Vec::new()),
            next_sub: AtomicU64::new(1),
            value_reader: Mutex::new(None),
            pending_values: Mutex::new(Vec::new()),
            ocr: Mutex::new(None),
            lat: Mutex::default(),
        }
    }
}

impl Live {
    pub fn new() -> Arc<Live> {
        Arc::new(Live::default())
    }

    /// Microseconds since the store started.
    pub fn now_us(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }

    /// An instant on the store clock (0 for instants before the store started).
    pub fn us_at(&self, t: Instant) -> u64 {
        t.saturating_duration_since(self.epoch).as_micros() as u64
    }

    pub fn epoch(&self) -> Instant {
        self.epoch
    }

    // --- wake ---------------------------------------------------------------------------------

    /// Wakes waiters and calls subscribers (outside any lock).
    pub fn wake(&self, kind: WakeKind, capture_us: u64) -> Wake {
        let w = {
            let mut g = lock(&self.wake);
            g.seq += 1;
            g.kind = kind;
            g.capture_us = capture_us;
            g.ready_us = self.now_us();
            *g
        };
        self.cv.notify_all();
        let subs: Vec<Sub> = lock(&self.subs).iter().map(|(_, s)| s.clone()).collect();
        for s in subs {
            s(&w);
        }
        w
    }

    /// The newest wake.
    pub fn last_wake(&self) -> Wake {
        *lock(&self.wake)
    }

    /// Blocks until a wake newer than `after` (a `seq`) or the timeout.
    pub fn wait(&self, after: u64, timeout: Duration) -> Option<Wake> {
        let until = Instant::now() + timeout;
        let mut g = lock(&self.wake);
        loop {
            if g.seq > after {
                return Some(*g);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            g = self.cv.wait_timeout(g, left).map(|(g, _)| g).unwrap_or_else(|p| p.into_inner().0);
        }
    }

    /// Calls `f` on every wake, on the thread that woke (keep it short: set a flag, poke a
    /// condvar). Returns an id for [`Live::unsubscribe`].
    pub fn subscribe(&self, f: impl Fn(&Wake) + Send + Sync + 'static) -> u64 {
        let id = self.next_sub.fetch_add(1, Ordering::Relaxed);
        lock(&self.subs).push((id, Arc::new(f)));
        id
    }

    pub fn unsubscribe(&self, id: u64) {
        lock(&self.subs).retain(|(i, _)| *i != id);
    }

    // --- regions ------------------------------------------------------------------------------

    /// Arms a watched region. It is evaluated on the next frame that touches it, and on the next
    /// idle check of its display even if nothing changes.
    pub fn watch_region(&self, spec: RegionSpec) -> RegionWatch {
        let cell = Arc::new(RegionCell {
            spec: Mutex::new(spec),
            track: Mutex::default(),
            feats: Mutex::new(None),
            text: Mutex::new(None),
            evals: AtomicU64::new(0),
            text_changes: AtomicU64::new(0),
            force: AtomicBool::new(true),
        });
        let mut v = lock(&self.regions);
        v.retain(|w| w.strong_count() > 0);
        v.push(Arc::downgrade(&cell));
        RegionWatch { cell }
    }

    /// Reads the text in `place` once, off the capture thread: the returned handle's `text()`
    /// fills in when the read is done (keep the handle to keep reading it as it changes).
    pub fn read_text(&self, place: Place, opts: TextOpts) -> RegionWatch {
        self.watch_region(RegionSpec {
            place,
            colours: Vec::new(),
            pixels: false,
            text: Some(opts),
        })
    }

    pub fn regions(&self) -> usize {
        let mut v = lock(&self.regions);
        v.retain(|w| w.strong_count() > 0);
        v.len()
    }

    fn cells(&self) -> Vec<Arc<RegionCell>> {
        let mut v = lock(&self.regions);
        v.retain(|w| w.strong_count() > 0);
        v.iter().filter_map(|w| w.upgrade()).collect()
    }

    fn resolve(&self, place: &Place, uia: &UiaSnap) -> Option<Rect> {
        match place {
            Place::Screen(r) => Some(*r),
            Place::Window { win, rect } => {
                let w = uia.window(*win)?;
                Some(rect.translate(w.info.rect.x, w.info.rect.y))
            }
        }
    }

    /// True when a region on this display (screen rect) waits for its first evaluation, a spec
    /// change or its window moved: the capture loop should call [`Live::on_frame`] soon even
    /// without a new frame.
    pub fn needs_eval(&self, display: Rect) -> bool {
        let uia = self.uia();
        self.cells().iter().any(|c| {
            let place = lock(&c.spec).place;
            let Some(r) = self.resolve(&place, &uia).filter(|r| r.overlaps(&display)) else {
                return false;
            };
            c.force.load(Ordering::Acquire) || (matches!(place, Place::Window { .. }) && r.clip_to(&display) != lock(&c.track).last_rect)
        })
    }

    /// Evaluates the watched regions on display frame `f` (top left at screen `origin`) that
    /// `touched` (frame pixels) reached, plus those waiting for an evaluation. Call it first on
    /// every frame, before sprite and OCR work. Returns how many regions were evaluated.
    pub fn on_frame(&self, origin: (i32, i32), f: &Frame, touched: &[Rect], capture_us: u64) -> usize {
        let cells = self.cells();
        if cells.is_empty() {
            return 0;
        }
        let display = Rect::new(origin.0, origin.1, f.w, f.h);
        let uia = self.uia();
        let masks = self.masks();
        let touched: Vec<Rect> = touched.iter().map(|t| t.translate(origin.0, origin.1)).collect();
        let mut n = 0;
        for c in cells {
            let spec = lock(&c.spec).clone();
            let Some(r) = self.resolve(&spec.place, &uia) else { continue };
            let Some(r) = r.intersect(&display) else { continue };
            let forced = c.force.load(Ordering::Acquire);
            let moved = lock(&c.track).last_rect != r;
            if !(forced || moved || touched.iter().any(|t| t.overlaps(&r))) {
                continue;
            }
            c.force.store(false, Ordering::Release);
            let t0 = Instant::now();
            self.eval(&c, &spec, f, origin, r, &masks, capture_us);
            let cost = t0.elapsed().as_micros() as u32;
            let feats = lock(&c.feats).clone();
            if let Some(fe) = feats {
                let mut l = lock(&self.lat);
                l.n += 1;
                l.lat.push_back(fe.latency_us().min(u32::MAX as u64) as u32);
                l.cost.push_back(cost);
                while l.lat.len() > LAT_KEEP {
                    l.lat.pop_front();
                    l.cost.pop_front();
                }
            }
            n += 1;
        }
        if n > 0 {
            self.wake(WakeKind::Regions, capture_us);
        }
        n
    }

    #[allow(clippy::too_many_arguments)]
    fn eval(&self, c: &Arc<RegionCell>, spec: &RegionSpec, f: &Frame, origin: (i32, i32), r: Rect, masks: &[Rect], capture_us: u64) {
        let mut tr = lock(&c.track);
        let tr = &mut *tr;
        let fr = r.translate(-origin.0, -origin.1);
        let (w, h) = (fr.w as usize, fr.h as usize);
        let n = w * h;
        // One copy of the region (tens of microseconds for a strip), masked areas blanked.
        tr.buf.clear();
        tr.buf.reserve(n);
        for y in fr.y..fr.bottom() {
            tr.buf.extend_from_slice(f.row(y, fr.x, fr.right()));
        }
        let hits: Vec<Rect> = masks.iter().filter_map(|m| m.intersect(&r)).collect();
        tr.masked.clear();
        if !hits.is_empty() {
            tr.masked.resize(n, false);
            for m in &hits {
                let m = m.translate(-r.x, -r.y);
                for y in m.y..m.bottom() {
                    for x in m.x..m.right() {
                        let i = y as usize * w + x as usize;
                        tr.masked[i] = true;
                        tr.buf[i] = 0;
                    }
                }
            }
        }
        // Hash, mean and the 9x8 brightness grid in one pass.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325 ^ ((w as u64) << 32 | h as u64);
        let (mut sr, mut sg, mut sb, mut cnt) = (0u64, 0u64, 0u64, 0u64);
        let mut grid = [(0u32, 0u32); 72];
        let any_mask = !tr.masked.is_empty();
        for y in 0..h {
            let gy = y * 8 / h.max(1);
            let row = &tr.buf[y * w..(y + 1) * w];
            for (x, &p) in row.iter().enumerate() {
                hash ^= (p & 0x00ff_ffff) as u64;
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                if any_mask && tr.masked[y * w + x] {
                    continue;
                }
                let (pr, pg, pb) = rgb(p);
                sr += pr as u64;
                sg += pg as u64;
                sb += pb as u64;
                cnt += 1;
                let g = &mut grid[gy * 9 + x * 9 / w.max(1)];
                g.0 += luma(p) as u32;
                g.1 += 1;
            }
        }
        let mut phash = 0u64;
        for gy in 0..8 {
            for gx in 0..8 {
                let a = grid[gy * 9 + gx];
                let b = grid[gy * 9 + gx + 1];
                let ma = a.0.checked_div(a.1).unwrap_or(0);
                let mb = b.0.checked_div(b.1).unwrap_or(0);
                if ma < mb {
                    phash |= 1 << (gy * 8 + gx);
                }
            }
        }
        let mean = match (sr.checked_div(cnt), sg.checked_div(cnt), sb.checked_div(cnt)) {
            (Some(r), Some(g), Some(b)) => (r as u32) << 16 | (g as u32) << 8 | b as u32,
            _ => 0,
        };
        let changed = tr.done_first && hash != tr.hash;
        if changed {
            tr.changes += 1;
        }
        tr.hash = hash;
        tr.done_first = true;
        tr.last_rect = r;
        let mut colours = Vec::with_capacity(spec.colours.len());
        let mut prev_all = std::mem::take(&mut tr.prev);
        for q in &spec.colours {
            let (count, mut blobs) = blobs_of(tr, q, r, capture_us);
            let prev = prev_all.remove(q).unwrap_or_default();
            follow(&mut blobs, &prev, r, capture_us);
            blobs.sort_by(|a, b| b.count.cmp(&a.count).then(a.rect.x.cmp(&b.rect.x)));
            tr.prev.insert(*q, blobs.clone());
            colours.push(ColourHits { query: *q, count, blobs });
        }
        let pixels = spec.pixels.then(|| Arc::new(tr.buf.clone()));
        if let Some(opts) = spec.text
            && tr.text_hash != Some(hash)
        {
            tr.text_hash = Some(hash);
            let mut crop = Frame {
                w: fr.w,
                h: fr.h,
                px: tr.buf.clone(),
            };
            if any_mask {
                // Masked pixels become the region's background, never text.
                let bg = crop.border_mode(crop.bounds());
                for (i, m) in tr.masked.iter().enumerate() {
                    if *m {
                        crop.px[i] = bg;
                    }
                }
            }
            if let Some(w) = lock(&self.ocr).as_ref() {
                w.submit(OcrJob {
                    cell: Arc::downgrade(c),
                    crop,
                    origin: (r.x, r.y),
                    capture_us,
                    every: Duration::from_millis(opts.min_interval_ms as u64),
                });
            }
        }
        let evals = c.evals.load(Ordering::Acquire) + 1;
        let fe = Features {
            evals,
            capture_us,
            ready_us: self.now_us(),
            rect: r,
            changed,
            changes: tr.changes,
            hash,
            phash,
            mean,
            colours,
            pixels,
        };
        *lock(&c.feats) = Some(Arc::new(fe));
        c.evals.store(evals, Ordering::Release);
    }

    /// Capture-to-features latency and evaluation cost over the last few thousand evaluations.
    pub fn latency(&self) -> LatStats {
        let l = lock(&self.lat);
        let mut v: Vec<u32> = l.lat.iter().copied().collect();
        let mut c: Vec<u32> = l.cost.iter().copied().collect();
        LatStats {
            n: l.n,
            p50_us: pct(&mut v, 0.5),
            p90_us: pct(&mut v, 0.9),
            p99_us: pct(&mut v, 0.99),
            max_us: v.last().copied().unwrap_or(0) as u64,
            eval_p50_us: pct(&mut c, 0.5),
        }
    }

    // --- OCR ----------------------------------------------------------------------------------

    /// Starts the worker that reads text regions. `make` runs on the worker thread (Windows OCR
    /// wants its own apartment there); None from it leaves text regions unread.
    pub fn set_text_reader(self: &Arc<Self>, make: impl FnOnce() -> Option<Box<dyn TextReader>> + Send + 'static) {
        let w = OcrWorker::start(Arc::downgrade(self), make);
        *lock(&self.ocr) = Some(w);
    }

    pub fn has_text_reader(&self) -> bool {
        lock(&self.ocr).as_ref().is_some_and(|w| w.ok.load(Ordering::Acquire))
    }

    /// OCR calls made by the worker.
    pub fn text_reads(&self) -> u64 {
        lock(&self.ocr).as_ref().map(|w| w.calls.load(Ordering::Acquire)).unwrap_or(0)
    }

    // --- snapshots ----------------------------------------------------------------------------

    pub fn sprites(&self) -> Arc<SpriteSnap> {
        lock(&self.sprites).clone()
    }

    pub fn set_sprites(&self, s: SpriteSnap) {
        let cap = s.capture_us;
        *lock(&self.sprites) = Arc::new(s);
        self.wake(WakeKind::Sprites, cap);
    }

    pub fn uia(&self) -> Arc<UiaSnap> {
        lock(&self.uia).clone()
    }

    /// Text the scene pass read (OCR and pixel elements with text), screen boxes.
    pub fn texts(&self) -> Arc<Vec<(Rect, String)>> {
        lock(&self.texts).clone()
    }

    pub fn set_texts(&self, t: Vec<(Rect, String)>) {
        *lock(&self.texts) = Arc::new(t);
    }

    /// Screen areas never analysed: skyclimb's own windows, excluded apps, password fields.
    pub fn masks(&self) -> Arc<Vec<Rect>> {
        lock(&self.masks).clone()
    }

    pub fn set_masks(&self, m: Vec<Rect>) {
        *lock(&self.masks) = Arc::new(m);
    }

    /// The element with keyboard focus in window `wN`.
    pub fn focused(&self, win: u32) -> Option<u64> {
        self.uia().window(win).and_then(|w| w.focus)
    }

    /// Replaces the UIA snapshot, records what changed and wakes (`at_us`: when the engine saw
    /// the change). Called by the `Perceiver` after each feed.
    pub fn set_uia(&self, snap: UiaSnap, at_us: u64) {
        let old = self.uia();
        let mut changes: Vec<(u32, u64, ChangeKind)> = Vec::new();
        let before: HashMap<(u32, u64), &LiveElement> = old.elements.iter().map(|e| ((e.win, e.r), e)).collect();
        let mut seen: HashMap<(u32, u64), ()> = HashMap::with_capacity(snap.elements.len());
        for e in &snap.elements {
            seen.insert((e.win, e.r), ());
            match before.get(&(e.win, e.r)) {
                None => changes.push((e.win, e.r, ChangeKind::Added)),
                Some(o) => {
                    if o.value != e.value {
                        changes.push((e.win, e.r, ChangeKind::Value));
                    }
                    if o.name != e.name {
                        changes.push((e.win, e.r, ChangeKind::Name));
                    }
                    if o.enabled != e.enabled || o.checked != e.checked || o.password != e.password || o.role != e.role {
                        changes.push((e.win, e.r, ChangeKind::State));
                    }
                    if o.rect != e.rect {
                        changes.push((e.win, e.r, ChangeKind::Rect));
                    }
                    if e.focused && !o.focused {
                        changes.push((e.win, e.r, ChangeKind::Focus));
                    }
                }
            }
        }
        for e in &old.elements {
            if !seen.contains_key(&(e.win, e.r)) {
                changes.push((e.win, e.r, ChangeKind::Removed));
            }
        }
        let fg_changed = old.fg != snap.fg || old.windows != snap.windows;
        *lock(&self.uia) = Arc::new(snap);
        if changes.is_empty() && !fg_changed {
            return;
        }
        {
            let mut ev = lock(&self.events);
            for (win, r, kind) in changes {
                let n = self.next_event.fetch_add(1, Ordering::AcqRel);
                ev.push_back(UiaChange { n, win, r, kind, at_us });
            }
            while ev.len() > EVENTS_KEEP {
                ev.pop_front();
            }
        }
        // A window that moved re-evaluates its window-relative regions.
        if fg_changed {
            for c in self.cells() {
                if matches!(lock(&c.spec).place, Place::Window { .. }) {
                    c.force.store(true, Ordering::Release);
                }
            }
        }
        self.wake(WakeKind::Uia, at_us);
    }

    /// Changes numbered above `after` (the ring keeps the last 512).
    pub fn events_since(&self, after: u64) -> Vec<UiaChange> {
        lock(&self.events).iter().filter(|e| e.n > after).cloned().collect()
    }

    /// The number the next change will get, minus one.
    pub fn last_event(&self) -> u64 {
        self.next_event.load(Ordering::Acquire) - 1
    }

    // --- on-demand value reads ----------------------------------------------------------------

    pub fn set_value_reader(&self, f: Option<Arc<ValueReader>>) {
        *lock(&self.value_reader) = f;
    }

    pub fn has_value_reader(&self) -> bool {
        lock(&self.value_reader).is_some()
    }

    /// Reads element `r` of window `wN` now through the engine's callback (no store lock is
    /// held while it runs). The snapshot and, on its next step, the store take the new value; a
    /// changed value is recorded as a `Value` change and wakes. None for password fields, an
    /// unreadable element, or no callback.
    pub fn read_value(&self, win: u32, r: u64) -> Option<String> {
        let f = lock(&self.value_reader).clone()?;
        let t = self.now_us();
        let got = f(win, r)?;
        if got.password {
            return None;
        }
        let old = self.uia();
        let mut snap = (*old).clone();
        let mut changed = false;
        if let Some(e) = snap.elements.iter_mut().find(|e| e.win == win && e.r == r) {
            if e.password {
                return None;
            }
            changed = e.value != got.value;
            e.value = got.value.clone();
            e.value_us = t;
        }
        if changed {
            lock(&self.pending_values).push((win, r, got.value.clone()));
            self.set_uia(snap, t);
        } else {
            *lock(&self.uia) = Arc::new(snap);
        }
        got.value
    }

    /// Values read on demand since the last call (the `Perceiver` applies them to the store).
    pub fn take_pending_values(&self) -> Vec<(u32, u64, Option<String>)> {
        std::mem::take(&mut *lock(&self.pending_values))
    }
}

/// The most common colour of `px` (every third pixel, masked ones left out), as 0xRRGGBB.
pub fn dominant(px: &[u32], masked: Option<&[bool]>) -> u32 {
    let mut counts: HashMap<u32, u32> = HashMap::new();
    for (i, p) in px.iter().enumerate().step_by(3) {
        if masked.is_some_and(|m| m.get(i).copied().unwrap_or(false)) {
            continue;
        }
        *counts.entry(p & 0x00ff_ffff).or_insert(0) += 1;
    }
    counts.into_iter().max_by_key(|&(c, n)| (n, c)).map(|(c, _)| c).unwrap_or(0)
}

/// Connected blobs of `q` in the track's buffer (region `r`, screen pixels).
fn blobs_of(tr: &mut Track, q: &ColourQuery, r: Rect, at_us: u64) -> (u32, Vec<BlobF>) {
    let (w, h) = (r.w as usize, r.h as usize);
    let n = w * h;
    tr.mark.clear();
    tr.mark.resize(n, 0);
    let any_mask = !tr.masked.is_empty();
    // Background mode: this frame's most common colour in the region (sampled), so the query
    // follows a page that inverts (night mode) or fades.
    let q = &if q.bg {
        ColourQuery {
            rgb: dominant(&tr.buf[..n], if any_mask { Some(&tr.masked[..]) } else { None }),
            ..*q
        }
    } else {
        *q
    };
    let mut count = 0u32;
    for i in 0..n {
        if (!any_mask || !tr.masked[i]) && q.matches(tr.buf[i]) {
            tr.mark[i] = 1;
            count += 1;
        }
    }
    let mut out = Vec::new();
    if count < q.min_px {
        return (count, out);
    }
    for start in 0..n {
        if tr.mark[start] != 1 {
            continue;
        }
        tr.mark[start] = 2;
        tr.stack.clear();
        tr.stack.push(start as u32);
        let (mut l, mut t, mut rr, mut b) = (usize::MAX, usize::MAX, 0usize, 0usize);
        let (mut sx, mut sy, mut c) = (0u64, 0u64, 0u32);
        let (mut pr, mut pg, mut pb) = (0u64, 0u64, 0u64);
        while let Some(k) = tr.stack.pop() {
            let k = k as usize;
            let (x, y) = (k % w, k / w);
            l = l.min(x);
            t = t.min(y);
            rr = rr.max(x);
            b = b.max(y);
            sx += x as u64;
            sy += y as u64;
            c += 1;
            let (cr, cg, cb) = rgb(tr.buf[k]);
            pr += cr as u64;
            pg += cg as u64;
            pb += cb as u64;
            if x > 0 && tr.mark[k - 1] == 1 {
                tr.mark[k - 1] = 2;
                tr.stack.push((k - 1) as u32);
            }
            if x + 1 < w && tr.mark[k + 1] == 1 {
                tr.mark[k + 1] = 2;
                tr.stack.push((k + 1) as u32);
            }
            if y > 0 && tr.mark[k - w] == 1 {
                tr.mark[k - w] = 2;
                tr.stack.push((k - w) as u32);
            }
            if y + 1 < h && tr.mark[k + w] == 1 {
                tr.mark[k + w] = 2;
                tr.stack.push((k + w) as u32);
            }
        }
        if c < q.min_px {
            continue;
        }
        let k = c as u64;
        out.push(BlobF {
            rect: Rect::new(r.x + l as i32, r.y + t as i32, (rr - l + 1) as i32, (b - t + 1) as i32),
            count: c,
            centroid: (r.x as f32 + sx as f32 / c as f32 + 0.5, r.y as f32 + sy as f32 / c as f32 + 0.5),
            rgb: ((pr / k) as u32) << 16 | ((pg / k) as u32) << 8 | (pb / k) as u32,
            vel: (0.0, 0.0),
            age: 0,
            at_us,
        });
    }
    (count, out)
}

/// Gives each blob the velocity of the blob it continues from the previous evaluation. Along an
/// axis where a blob is cut by the region's edge, the edge that is not cut is followed, so an
/// obstacle sliding into view does not look slow.
fn follow(blobs: &mut [BlobF], prev: &[BlobF], region: Rect, now_us: u64) {
    if prev.is_empty() {
        return;
    }
    let mut used = vec![false; prev.len()];
    let mut order: Vec<usize> = (0..blobs.len()).collect();
    order.sort_by(|a, b| blobs[*b].count.cmp(&blobs[*a].count));
    for i in order {
        let b = blobs[i];
        let mut best: Option<(f32, usize)> = None;
        for (j, p) in prev.iter().enumerate() {
            if used[j] {
                continue;
            }
            let cut = |r: &Rect| r.x <= region.x || r.right() >= region.right() || r.y <= region.y || r.bottom() >= region.bottom();
            let similar = cut(&b.rect)
                || cut(&p.rect)
                || ((b.rect.w - p.rect.w).abs() <= (p.rect.w / 2).max(8) && (b.rect.h - p.rect.h).abs() <= (p.rect.h / 2).max(8));
            if !similar {
                continue;
            }
            let dt = now_us.saturating_sub(p.at_us) as f32 / 1e6;
            let (ex, ey) = (p.centroid.0 + p.vel.0 * dt, p.centroid.1 + p.vel.1 * dt);
            let d = ((b.centroid.0 - ex).powi(2) + (b.centroid.1 - ey).powi(2)).sqrt();
            let reach = (p.rect.w.max(p.rect.h) as f32 * 1.5).max(48.0) + (p.vel.0.abs() + p.vel.1.abs()) * dt * 0.5;
            if d <= reach && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, j));
            }
        }
        let Some((_, j)) = best else { continue };
        used[j] = true;
        let p = prev[j];
        let dt_us = now_us.saturating_sub(p.at_us);
        let out = &mut blobs[i];
        out.age = p.age + 1;
        if dt_us == 0 {
            out.vel = p.vel;
            continue;
        }
        let dt = dt_us as f32 / 1e6;
        let axis = |a0: i32, a1: i32, b0: i32, b1: i32, lo: i32, hi: i32, c_new: f32, c_old: f32| -> Option<f32> {
            let cut_lo = a0 <= lo || b0 <= lo;
            let cut_hi = a1 >= hi || b1 >= hi;
            match (cut_lo, cut_hi) {
                (false, false) => Some(c_new - c_old),
                (false, true) => Some((a0 - b0) as f32),
                (true, false) => Some((a1 - b1) as f32),
                (true, true) => None,
            }
        };
        let dx = axis(
            b.rect.x,
            b.rect.right(),
            p.rect.x,
            p.rect.right(),
            region.x,
            region.right(),
            b.centroid.0,
            p.centroid.0,
        );
        let dy = axis(
            b.rect.y,
            b.rect.bottom(),
            p.rect.y,
            p.rect.bottom(),
            region.y,
            region.bottom(),
            b.centroid.1,
            p.centroid.1,
        );
        let raw = (dx.map(|d| d / dt).unwrap_or(p.vel.0), dy.map(|d| d / dt).unwrap_or(p.vel.1));
        out.vel = smooth(p.vel, raw, dt, p.age == 0);
    }
}

// ------------------------------------------------------------------------------------------------
// The OCR worker

struct OcrJob {
    cell: Weak<RegionCell>,
    crop: Frame,
    origin: (i32, i32),
    capture_us: u64,
    every: Duration,
}

#[derive(Default)]
struct OcrQ {
    jobs: Vec<OcrJob>,
    last: HashMap<usize, Instant>,
    quit: bool,
}

struct OcrShared {
    q: Mutex<OcrQ>,
    cv: Condvar,
}

struct OcrWorker {
    sh: Arc<OcrShared>,
    th: Option<JoinHandle<()>>,
    ok: Arc<AtomicBool>,
    calls: Arc<AtomicU64>,
}

impl OcrWorker {
    fn start(live: Weak<Live>, make: impl FnOnce() -> Option<Box<dyn TextReader>> + Send + 'static) -> OcrWorker {
        let sh = Arc::new(OcrShared {
            q: Mutex::default(),
            cv: Condvar::new(),
        });
        let ok = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicU64::new(0));
        let (sh2, ok2, calls2) = (sh.clone(), ok.clone(), calls.clone());
        let th = std::thread::Builder::new()
            .name("perceive-ocr".into())
            .spawn(move || {
                crate::ocr::init_thread();
                let Some(mut reader) = make() else { return };
                ok2.store(true, Ordering::Release);
                ocr_loop(&sh2, &live, reader.as_mut(), &calls2);
            })
            .ok();
        // Wait briefly for the reader to come up so `has_text_reader` is right after start.
        let until = Instant::now() + Duration::from_millis(500);
        while !ok.load(Ordering::Acquire) && Instant::now() < until && th.as_ref().is_some_and(|t| !t.is_finished()) {
            std::thread::sleep(Duration::from_millis(1));
        }
        OcrWorker { sh, th, ok, calls }
    }

    fn submit(&self, job: OcrJob) {
        let key = job.cell.as_ptr() as usize;
        let mut q = lock(&self.sh.q);
        q.jobs.retain(|j| j.cell.as_ptr() as usize != key);
        q.jobs.push(job);
        drop(q);
        self.sh.cv.notify_one();
    }
}

impl Drop for OcrWorker {
    fn drop(&mut self) {
        lock(&self.sh.q).quit = true;
        self.sh.cv.notify_all();
        if let Some(t) = self.th.take() {
            let _ = t.join();
        }
    }
}

fn ocr_loop(sh: &OcrShared, live: &Weak<Live>, reader: &mut dyn TextReader, calls: &AtomicU64) {
    loop {
        let job = {
            let mut q = lock(&sh.q);
            loop {
                if q.quit {
                    return;
                }
                q.jobs.retain(|j| j.cell.strong_count() > 0);
                let now = Instant::now();
                // The job whose region may be read soonest.
                let pick = q
                    .jobs
                    .iter()
                    .enumerate()
                    .map(|(i, j)| {
                        let key = j.cell.as_ptr() as usize;
                        let ready = q.last.get(&key).map(|t| *t + j.every).unwrap_or(now);
                        (i, ready)
                    })
                    .min_by_key(|(_, t)| *t);
                match pick {
                    None => q = sh.cv.wait(q).unwrap_or_else(|p| p.into_inner()),
                    Some((i, ready)) if ready <= now => {
                        let j = q.jobs.swap_remove(i);
                        q.last.insert(j.cell.as_ptr() as usize, now);
                        if q.last.len() > 256 {
                            q.last.retain(|_, t| now.duration_since(*t) < Duration::from_secs(10));
                        }
                        break j;
                    }
                    Some((_, ready)) => {
                        q = sh
                            .cv
                            .wait_timeout(q, ready - now)
                            .map(|(g, _)| g)
                            .unwrap_or_else(|p| p.into_inner().0);
                    }
                }
            }
        };
        let words: Vec<Word> = reader.read(&job.crop, job.crop.bounds(), &[]).unwrap_or_default();
        calls.fetch_add(1, Ordering::AcqRel);
        let Some(live) = live.upgrade() else { return };
        let Some(cell) = job.cell.upgrade() else { continue };
        let mut ph: Vec<(Rect, String)> = phrases(&words)
            .into_iter()
            .map(|p| (p.rect.translate(job.origin.0, job.origin.1), p.text))
            .collect();
        ph.sort_by_key(|(r, _)| (r.y / 8, r.x));
        let text = ph.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join(" ");
        let changed = {
            let mut g = lock(&cell.text);
            let changed = g.as_ref().is_none_or(|o| o.text != text);
            let changes = cell.text_changes.load(Ordering::Acquire) + changed as u64;
            *g = Some(Arc::new(TextRead {
                text,
                phrases: ph,
                capture_us: job.capture_us,
                read_us: live.now_us(),
                changes,
            }));
            changed
        };
        if changed {
            cell.text_changes.fetch_add(1, Ordering::AcqRel);
        }
        live.wake(WakeKind::Text, job.capture_us);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::pack;
    use crate::ocr::FakeOcr;

    const BG: u32 = pack(247, 247, 247);
    const GREY: u32 = pack(0x53, 0x53, 0x53);

    fn frame_with(boxes: &[(Rect, u32)]) -> Frame {
        let mut f = Frame::new(800, 400, BG);
        for (r, c) in boxes {
            f.fill(*r, *c);
        }
        f
    }

    #[test]
    fn colour_query_parses() {
        let q = ColourQuery::parse("#535353~30").unwrap();
        assert_eq!((q.rgb, q.tol), (0x535353, 30));
        assert!(q.matches(pack(0x60, 0x50, 0x40)));
        assert!(!q.matches(pack(0x80, 0x53, 0x53)));
        assert_eq!(ColourQuery::parse("ffffff").unwrap().tol, 0);
        assert!(ColourQuery::parse("#fff").is_none());
    }

    #[test]
    fn region_features_blobs_and_picks() {
        let live = Live::new();
        let q = ColourQuery::new(0x535353, 30).min(20);
        let w = live.watch_region(RegionSpec::screen(Rect::new(100, 200, 500, 60)).colour(q).with_pixels());
        let f = frame_with(&[
            (Rect::new(150, 220, 20, 40), GREY),
            (Rect::new(400, 230, 30, 30), pack(0x60, 0x60, 0x60)),
            (Rect::new(500, 250, 3, 3), GREY), // 9 px: counted, not a blob
            (Rect::new(0, 0, 50, 50), GREY),   // outside
        ]);
        assert_eq!(live.on_frame((0, 0), &f, &[], 1000), 1);
        let fe = w.features().unwrap();
        assert_eq!(fe.rect, Rect::new(100, 200, 500, 60));
        let h = fe.colour(&q).unwrap();
        assert_eq!(h.count, 800 + 900 + 9);
        assert_eq!(h.blobs.len(), 2);
        assert_eq!(h.largest().unwrap().rect, Rect::new(400, 230, 30, 30));
        assert_eq!(h.leftmost().unwrap().rect, Rect::new(150, 220, 20, 40));
        assert_eq!(h.nearest(420, 240).unwrap().rect.x, 400);
        assert_eq!(h.leftmost().unwrap().rgb, 0x535353);
        let c = h.leftmost().unwrap().centroid;
        assert!((c.0 - 160.0).abs() < 0.6 && (c.1 - 240.0).abs() < 0.6, "{c:?}");
        assert_eq!(fe.pixels.as_ref().unwrap().len(), 500 * 60);
        assert!(!fe.changed);
        // Not touched: not evaluated. Touched with the same pixels: evaluated, not changed.
        assert_eq!(live.on_frame((0, 0), &f, &[Rect::new(700, 0, 10, 10)], 2000), 0);
        assert_eq!(live.on_frame((0, 0), &f, &[Rect::new(120, 210, 10, 10)], 3000), 1);
        let fe2 = w.features().unwrap();
        assert!(!fe2.changed);
        assert_eq!(fe2.hash, fe.hash);
        assert_eq!(w.evals(), 2);
    }

    #[test]
    fn velocity_in_pixels_per_second_and_prediction() {
        let live = Live::new();
        let q = ColourQuery::new(0x535353, 10);
        let w = live.watch_region(RegionSpec::screen(Rect::new(0, 100, 800, 100)).colour(q));
        // 600 px/s leftward, frames 1/60 s apart: 10 px per frame.
        let mut x = 600;
        let mut t = 0u64;
        for _ in 0..12 {
            let f = frame_with(&[(Rect::new(x, 140, 24, 40), GREY)]);
            live.on_frame((0, 0), &f, &[f.bounds()], t);
            x -= 10;
            t += 16_667;
        }
        let fe = w.features().unwrap();
        let b = *fe.colour(&q).unwrap().leftmost().unwrap();
        assert!((b.vel.0 + 600.0).abs() < 15.0, "{:?}", b.vel);
        assert!(b.vel.1.abs() < 1.0);
        assert!(b.age >= 10);
        // In 100 ms it will be 60 px further left.
        let p = b.predict(b.at_us + 100_000);
        assert!((p.x - (b.rect.x - 60)).abs() <= 2, "{p:?} from {:?}", b.rect);
    }

    #[test]
    fn velocity_survives_entering_at_the_edge() {
        let live = Live::new();
        let q = ColourQuery::new(0x535353, 10);
        let region = Rect::new(100, 100, 400, 100);
        let w = live.watch_region(RegionSpec::screen(region).colour(q));
        // A 40 px wide box sliding in from the right edge at 900 px/s (15 px per frame).
        let mut x = 490;
        let mut t = 0;
        for _ in 0..4 {
            let f = frame_with(&[(Rect::new(x, 150, 40, 30), GREY)]);
            live.on_frame((0, 0), &f, &[f.bounds()], t);
            x -= 15;
            t += 16_667;
        }
        let b = *w.features().unwrap().colour(&q).unwrap().leftmost().unwrap();
        assert!((b.vel.0 + 900.0).abs() < 30.0, "{:?}", b.vel);
    }

    #[test]
    fn masks_blank_pixels_and_mean_colour() {
        let live = Live::new();
        live.set_masks(vec![Rect::new(0, 0, 50, 10)]);
        let w = live.watch_region(
            RegionSpec::screen(Rect::new(0, 0, 100, 10))
                .with_pixels()
                .colour(ColourQuery::new(0xff0000, 0)),
        );
        let f = frame_with(&[(Rect::new(0, 0, 100, 10), pack(255, 0, 0))]);
        live.on_frame((0, 0), &f, &[], 0);
        let fe = w.features().unwrap();
        // Only the unmasked half counts; the masked half is 0 in the copy.
        assert_eq!(fe.colours[0].count, 500);
        assert_eq!(fe.mean, 0xff0000);
        let px = fe.pixels.as_ref().unwrap();
        assert_eq!(px[0], 0);
        assert_eq!(px[99], pack(255, 0, 0));
    }

    #[test]
    fn perceptual_hash_is_stable_under_small_change() {
        let live = Live::new();
        let w = live.watch_region(RegionSpec::screen(Rect::new(0, 0, 180, 80)));
        let mut f = frame_with(&[(Rect::new(20, 10, 60, 40), pack(30, 30, 30))]);
        live.on_frame((0, 0), &f, &[], 0);
        let a = w.features().unwrap();
        f.fill(Rect::new(170, 70, 2, 2), pack(200, 200, 200));
        live.on_frame((0, 0), &f, &[f.bounds()], 1);
        let b = w.features().unwrap();
        assert!(b.changed && b.hash != a.hash);
        assert!(phash_distance(a.phash, b.phash) <= 4);
        f.fill(Rect::new(0, 0, 180, 80), pack(30, 30, 30));
        f.fill(Rect::new(100, 10, 60, 60), BG);
        live.on_frame((0, 0), &f, &[f.bounds()], 2);
        let c = w.features().unwrap();
        assert!(phash_distance(a.phash, c.phash) > 8);
    }

    #[test]
    fn window_relative_region_follows_its_window() {
        let live = Live::new();
        let mut snap = UiaSnap::default();
        snap.windows.push(LiveWindow {
            info: UiaWindow {
                n: 3,
                rect: Rect::new(100, 100, 400, 300),
                ..UiaWindow::default()
            },
            ..LiveWindow::default()
        });
        live.set_uia(snap.clone(), 0);
        let q = ColourQuery::new(0xff0000, 0);
        let w = live.watch_region(RegionSpec::window(3, Rect::new(10, 10, 50, 50)).colour(q));
        let f = frame_with(&[(Rect::new(120, 120, 10, 10), pack(255, 0, 0))]);
        assert!(live.needs_eval(Rect::new(0, 0, 800, 400)));
        live.on_frame((0, 0), &f, &[], 0);
        assert!(!live.needs_eval(Rect::new(0, 0, 800, 400)));
        assert_eq!(w.features().unwrap().rect, Rect::new(110, 110, 50, 50));
        assert_eq!(w.features().unwrap().colours[0].count, 100);
        snap.windows[0].info.rect = Rect::new(200, 100, 400, 300);
        live.set_uia(snap, 1);
        assert!(live.needs_eval(Rect::new(0, 0, 800, 400)));
        live.on_frame((0, 0), &f, &[], 2);
        assert_eq!(w.features().unwrap().rect, Rect::new(210, 110, 50, 50));
        assert_eq!(w.features().unwrap().colours[0].count, 0);
    }

    #[test]
    fn wake_carries_capture_time_and_subscribers_run() {
        let live = Live::new();
        let hits = Arc::new(AtomicU64::new(0));
        let h2 = hits.clone();
        let id = live.subscribe(move |w| {
            assert_eq!(w.kind, WakeKind::Regions);
            h2.fetch_add(1, Ordering::AcqRel);
        });
        let _w = live.watch_region(RegionSpec::screen(Rect::new(0, 0, 10, 10)));
        let g0 = live.last_wake().seq;
        let f = frame_with(&[]);
        live.on_frame((0, 0), &f, &[], 777);
        let w = live.wait(g0, Duration::from_millis(10)).unwrap();
        assert_eq!(w.capture_us, 777);
        assert_eq!(w.kind, WakeKind::Regions);
        assert_eq!(hits.load(Ordering::Acquire), 1);
        live.unsubscribe(id);
        live.on_frame((0, 0), &f, &[f.bounds()], 778);
        assert_eq!(hits.load(Ordering::Acquire), 1);
        assert!(live.wait(live.last_wake().seq, Duration::from_millis(5)).is_none());
    }

    #[test]
    fn text_is_read_off_thread_only_when_pixels_change_and_rate_limited() {
        let live = Live::new();
        let fake = FakeOcr::default();
        let f2 = fake.clone();
        live.set_text_reader(move || Some(Box::new(f2) as Box<dyn TextReader>));
        assert!(live.has_text_reader());
        let region = Rect::new(100, 50, 300, 40);
        let w = live.read_text(Place::Screen(region), TextOpts { min_interval_ms: 60 });
        // FakeOcr reports words in crop pixels: the crop's top left is (0, 0).
        let word = |t: &str| Word {
            text: t.into(),
            rect: Rect::new(10, 10, 80, 16),
            line: 0,
        };
        fake.set(vec![
            word("Level"),
            Word {
                text: "15".into(),
                rect: Rect::new(95, 10, 20, 16),
                line: 0,
            },
        ]);
        let mut f = frame_with(&[(Rect::new(110, 60, 5, 5), pack(0, 0, 0))]);
        live.on_frame((0, 0), &f, &[], 10);
        // The read runs on another thread and may finish before or after this line, so wait for
        // its result and not for a wake numbered after "now".
        let until = Instant::now() + Duration::from_secs(5);
        while w.text().is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(live.last_wake().kind, WakeKind::Text);
        let t = w.text().expect("text read");
        assert_eq!(t.text, "Level 15");
        assert_eq!(t.capture_us, 10);
        assert_eq!(t.phrases[0].0.x, 110);
        assert_eq!(w.text_changes(), 1);
        // Same pixels on later frames: no new reads.
        for i in 0..5 {
            live.on_frame((0, 0), &f, &[f.bounds()], 20 + i);
        }
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(live.text_reads(), 1);
        // Pixels change on three frames in a row: reads are rate limited, the last pixels win.
        fake.set(vec![
            word("Level"),
            Word {
                text: "16".into(),
                rect: Rect::new(95, 10, 20, 16),
                line: 0,
            },
        ]);
        for i in 0..3 {
            f.fill(Rect::new(120 + i, 60, 2, 2), pack(0, 0, 0));
            live.on_frame((0, 0), &f, &[f.bounds()], 100 + i as u64);
        }
        let until = Instant::now() + Duration::from_secs(2);
        while w.text_changes() < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        let t = w.text().unwrap();
        assert_eq!(t.text, "Level 16");
        assert_eq!(t.capture_us, 102);
        assert!(live.text_reads() <= 3, "{}", live.text_reads());
        drop(w);
        drop(live);
    }

    #[test]
    fn uia_changes_focus_and_value_reads() {
        let live = Live::new();
        let el = |value: &str, focused: bool| LiveElement {
            win: 1,
            r: 5,
            role: "edit".into(),
            name: "Name".into(),
            value: Some(value.into()),
            enabled: true,
            focused,
            ..LiveElement::default()
        };
        let mut s = UiaSnap::default();
        s.windows.push(LiveWindow {
            info: UiaWindow {
                n: 1,
                ..UiaWindow::default()
            },
            focus: Some(5),
            ..LiveWindow::default()
        });
        s.elements.push(el("a", false));
        live.set_uia(s.clone(), 5);
        assert_eq!(live.events_since(0)[0].kind, ChangeKind::Added);
        let n = live.last_event();
        s.elements[0] = el("ab", true);
        live.set_uia(s.clone(), 9);
        let ev = live.events_since(n);
        let kinds: Vec<ChangeKind> = ev.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec![ChangeKind::Value, ChangeKind::Focus]);
        assert_eq!(ev[0].at_us, 9);
        assert_eq!(live.focused(1), Some(5));
        // On-demand read through the engine's callback.
        live.set_value_reader(Some(Arc::new(|win, r| {
            (win == 1 && r == 5).then(|| ValueRead {
                value: Some("abc".into()),
                password: false,
                focused: true,
            })
        })));
        assert_eq!(live.read_value(1, 5).as_deref(), Some("abc"));
        assert_eq!(live.uia().element(1, 5).unwrap().value.as_deref(), Some("abc"));
        assert_eq!(live.take_pending_values(), vec![(1, 5, Some("abc".into()))]);
        assert_eq!(live.read_value(1, 6), None);
        live.set_value_reader(Some(Arc::new(|_, _| {
            Some(ValueRead {
                value: Some("secret".into()),
                password: true,
                focused: false,
            })
        })));
        assert_eq!(live.read_value(1, 5), None);
    }
}
