//! What each mark is bound to, and what a window event means for it. Pure, so every case is unit
//! tested; `marks` feeds it the events from `sys::winevent` and carries out the decisions.
//!
//! A mark drawn on an element follows the element: a scroll, a layout change or a window move asks for
//! a fresh read of the element (`Check`), and the read moves the mark, hides it while the element is
//! out of view or covered, or removes it when the element is gone. A mark drawn by picture or window
//! pixels is bound to the window under it and to that window's page (its title, the address bar, the
//! selected tab): it moves with the window, and goes when the page changes, the window scrolls under
//! it, is resized, minimised, closed or covered at that point, or the pixels under it change a lot.
//!
//! Window events come in bursts (a drag sends one per frame), so they are coalesced per window: a burst
//! is handled QUIET after its last event, and never later than MAX_WAIT after its first. Element reads
//! for one window are at least CHECK_GAP apart.

use std::collections::HashMap;
use std::time::{Duration, Instant};

pub type Hwnd = isize;
/// left, top, right, bottom.
pub type R = [i32; 4];

/// A burst is handled this long after its last event...
pub const QUIET: Duration = Duration::from_millis(6);
/// ...and never later than this after its first (one frame at 60 Hz).
pub const MAX_WAIT: Duration = Duration::from_millis(16);
/// Element reads of one window at most this often (two frames).
pub const CHECK_GAP: Duration = Duration::from_millis(33);
/// A window whose size changes by more than this has reflowed: picture marks on it go.
const RESIZE_SLACK: i32 = 2;

// WinEvent ids and object ids (winuser.h), used by `classify`.
pub const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
pub const EVENT_SYSTEM_MOVESIZEEND: u32 = 0x000B;
pub const EVENT_SYSTEM_SCROLLINGSTART: u32 = 0x0012;
pub const EVENT_SYSTEM_SCROLLINGEND: u32 = 0x0013;
pub const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
pub const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
pub const EVENT_OBJECT_DESTROY: u32 = 0x8001;
pub const EVENT_OBJECT_SHOW: u32 = 0x8002;
pub const EVENT_OBJECT_HIDE: u32 = 0x8003;
pub const EVENT_OBJECT_REORDER: u32 = 0x8004;
pub const EVENT_OBJECT_FOCUS: u32 = 0x8005;
pub const EVENT_OBJECT_SELECTION: u32 = 0x8006;
pub const EVENT_OBJECT_STATECHANGE: u32 = 0x800A;
pub const EVENT_OBJECT_LOCATIONCHANGE: u32 = 0x800B;
pub const EVENT_OBJECT_NAMECHANGE: u32 = 0x800C;
pub const EVENT_OBJECT_VALUECHANGE: u32 = 0x800E;
pub const OBJID_WINDOW: i32 = 0;
pub const OBJID_CLIENT: i32 = -4;
pub const OBJID_VSCROLL: i32 = -5;
pub const OBJID_HSCROLL: i32 = -6;
pub const OBJID_CARET: i32 = -8;
pub const OBJID_CURSOR: i32 = -9;

pub fn offset(r: R, dx: i32, dy: i32) -> R {
    [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy]
}

pub fn overlaps(a: R, b: R) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// What a mark is drawn on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// A UI element (a ref): it follows the element.
    Element,
    /// Picture or window pixels: bound to the window and its page.
    Picture,
}

/// One mark's binding.
#[derive(Debug, Clone, PartialEq)]
pub struct Binding {
    pub anchor: Anchor,
    /// The top-level window.
    pub hwnd: Hwnd,
    /// The window's frame when last seen.
    pub frame: R,
    /// The mark relative to the frame's top left.
    pub rel: R,
    /// The window's title when drawn (the page or document).
    pub title: String,
    pub hidden: Option<&'static str>,
}

impl Binding {
    pub fn screen(&self) -> R {
        offset(self.rel, self.frame[0], self.frame[1])
    }
}

/// Something that happened, as it concerns one mark.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The window's frame is now this (moved or resized).
    Frame(Hwnd, R),
    Minimized(Hwnd),
    Closed(Hwnd),
    /// The window's title now.
    Title(Hwnd, String),
    /// The address bar changed or another tab was selected.
    Page(Hwnd),
    /// Content scrolled in this screen area of the window (None: the whole window).
    Scrolled(Hwnd, Option<R>),
    /// The top-level window now at the mark's centre, and whether it is the mark's own app (or
    /// skyclimb's own overlay or pop-up, or nothing).
    Front {
        top: Hwnd,
        ours: bool,
    },
    /// A fresh read of the element: its screen rect and whether it is scrolled out of view.
    Element {
        rect: R,
        offscreen: bool,
    },
    ElementGone,
    /// The pixels under the mark changed a lot (no event told).
    Pixels,
}

/// What to do with the mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Keep,
    /// Redraw at this screen rect.
    Move(R),
    Hide(&'static str),
    /// Draw again, at this screen rect.
    Show(R),
    /// Read the element again.
    Check,
    Remove(&'static str),
}

/// Applies `e` to `b` (updating its frame, rect, title and hidden state) and says what to do.
pub fn apply(b: &mut Binding, e: &Event) -> Decision {
    let pic = b.anchor == Anchor::Picture;
    match e {
        Event::Closed(h) if *h == b.hwnd => Decision::Remove("window closed"),
        Event::Minimized(h) if *h == b.hwnd => Decision::Remove("window minimized"),
        Event::Frame(h, f) if *h == b.hwnd => {
            if *f == b.frame {
                return Decision::Keep;
            }
            let (w0, h0) = (b.frame[2] - b.frame[0], b.frame[3] - b.frame[1]);
            let (w1, h1) = (f[2] - f[0], f[3] - f[1]);
            if pic && ((w1 - w0).abs() > RESIZE_SLACK || (h1 - h0).abs() > RESIZE_SLACK) {
                return Decision::Remove("window resized");
            }
            b.frame = *f;
            if b.hidden.is_some() {
                Decision::Keep
            } else {
                Decision::Move(b.screen())
            }
        }
        Event::Title(h, t) if *h == b.hwnd => {
            if *t == b.title {
                Decision::Keep
            } else if pic {
                Decision::Remove("page changed")
            } else {
                // An element's own window may retitle itself (an edited document): the read decides.
                b.title = t.clone();
                Decision::Check
            }
        }
        Event::Page(h) if *h == b.hwnd => Decision::Remove("page changed"),
        Event::Scrolled(h, area) if *h == b.hwnd => {
            if !pic {
                Decision::Check
            } else if area.is_none_or(|a| overlaps(a, b.screen())) {
                Decision::Remove("scrolled")
            } else {
                Decision::Keep
            }
        }
        Event::Front { ours: true, .. } => {
            if b.hidden == Some("covered") {
                b.hidden = None;
                Decision::Show(b.screen())
            } else {
                Decision::Keep
            }
        }
        Event::Front { ours: false, .. } => {
            if pic {
                Decision::Remove("covered")
            } else if b.hidden.is_none() {
                b.hidden = Some("covered");
                Decision::Hide("covered")
            } else {
                Decision::Keep
            }
        }
        Event::Element { rect, offscreen } if !pic => {
            let off = *offscreen || rect[2] <= rect[0] || rect[3] <= rect[1];
            if off {
                // Scrolled away wins over covered: the chevron says where it went.
                if b.hidden == Some("offscreen") {
                    return Decision::Keep;
                }
                b.hidden = Some("offscreen");
                return Decision::Hide("offscreen");
            }
            let rel = offset(*rect, -b.frame[0], -b.frame[1]);
            if b.hidden == Some("offscreen") {
                b.rel = rel;
                b.hidden = None;
                Decision::Show(b.screen())
            } else if rel != b.rel {
                b.rel = rel;
                if b.hidden.is_none() {
                    Decision::Move(b.screen())
                } else {
                    Decision::Keep
                }
            } else {
                Decision::Keep
            }
        }
        Event::ElementGone if !pic => Decision::Remove("gone"),
        Event::Pixels if pic => Decision::Remove("content changed"),
        _ => Decision::Keep,
    }
}

/// What a burst of events asks for, per window.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Flags {
    /// The window moved or was resized.
    pub frame: bool,
    /// Something inside changed: read the elements again.
    pub check: bool,
    /// Focus moved (the step watch reads where it went).
    pub focus: bool,
    pub title: bool,
    pub page: bool,
    pub scroll: bool,
    pub closed: bool,
    pub min: bool,
    /// What is in front may have changed.
    pub front: bool,
}

impl Flags {
    pub fn any(&self) -> bool {
        self.frame || self.check || self.focus || self.title || self.page || self.scroll || self.closed || self.min || self.front
    }
    fn or(&mut self, o: Flags) {
        self.frame |= o.frame;
        self.check |= o.check;
        self.focus |= o.focus;
        self.title |= o.title;
        self.page |= o.page;
        self.scroll |= o.scroll;
        self.closed |= o.closed;
        self.min |= o.min;
        self.front |= o.front;
    }
    /// Handled at once, not after the burst settles.
    fn urgent(&self) -> bool {
        self.closed || self.min || self.page || self.front
    }
    fn without_check(mut self) -> Flags {
        self.check = false;
        self.focus = false;
        self
    }
}

/// What one WinEvent asks for. `top`: the event is about the top-level window itself; `page`: the
/// hook found the object is an address bar or a page tab.
pub fn classify(event: u32, obj: i32, top: bool, page: bool) -> Flags {
    let mut f = Flags::default();
    let scrollbar = obj == OBJID_VSCROLL || obj == OBJID_HSCROLL;
    match event {
        _ if obj == OBJID_CARET || obj == OBJID_CURSOR => {}
        EVENT_SYSTEM_FOREGROUND => f.front = true,
        EVENT_SYSTEM_MOVESIZEEND => {
            f.frame = true;
            f.check = true;
        }
        EVENT_SYSTEM_SCROLLINGSTART | EVENT_SYSTEM_SCROLLINGEND => {
            f.scroll = true;
            f.check = true;
        }
        EVENT_SYSTEM_MINIMIZESTART => f.min = top,
        EVENT_SYSTEM_MINIMIZEEND => {
            f.front = true;
            f.frame = true;
        }
        EVENT_OBJECT_DESTROY | EVENT_OBJECT_HIDE if top && obj == OBJID_WINDOW => f.closed = true,
        EVENT_OBJECT_SHOW if top && obj == OBJID_WINDOW => f.front = true,
        EVENT_OBJECT_DESTROY | EVENT_OBJECT_HIDE | EVENT_OBJECT_SHOW | EVENT_OBJECT_REORDER | EVENT_OBJECT_STATECHANGE => f.check = true,
        EVENT_OBJECT_FOCUS => {
            f.focus = true;
            f.check = true;
        }
        EVENT_OBJECT_SELECTION if page => f.page = true,
        EVENT_OBJECT_SELECTION => f.check = true,
        EVENT_OBJECT_LOCATIONCHANGE if top && obj == OBJID_WINDOW => f.frame = true,
        EVENT_OBJECT_NAMECHANGE if top && obj == OBJID_WINDOW => f.title = true,
        EVENT_OBJECT_LOCATIONCHANGE | EVENT_OBJECT_VALUECHANGE if scrollbar => {
            f.scroll = true;
            f.check = true;
        }
        EVENT_OBJECT_VALUECHANGE if page => f.page = true,
        EVENT_OBJECT_LOCATIONCHANGE | EVENT_OBJECT_NAMECHANGE | EVENT_OBJECT_VALUECHANGE => f.check = true,
        _ => {}
    }
    f
}

/// A window's pending burst.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub flags: Flags,
    /// Scrolled areas (screen); `whole`: a scroll of the whole window.
    pub areas: Vec<R>,
    pub whole: bool,
    first: Instant,
    last: Instant,
}

impl Pending {
    fn base_due(&self) -> Instant {
        if self.flags.without_check().urgent() {
            self.first
        } else {
            (self.last + QUIET).min(self.first + MAX_WAIT)
        }
    }
}

/// Events coalesced per window.
#[derive(Debug, Default)]
pub struct Coalesce {
    pend: HashMap<Hwnd, Pending>,
    checked: HashMap<Hwnd, Instant>,
}

impl Coalesce {
    /// Adds one event for window `h`; `area`: where it scrolled, when known.
    pub fn push(&mut self, h: Hwnd, f: Flags, area: Option<R>, now: Instant) {
        if !f.any() {
            return;
        }
        let p = self.pend.entry(h).or_insert(Pending {
            flags: Flags::default(),
            areas: Vec::new(),
            whole: false,
            first: now,
            last: now,
        });
        p.flags.or(f);
        p.last = now;
        if f.scroll {
            match area {
                Some(a) if !p.areas.contains(&a) => p.areas.push(a),
                Some(_) => {}
                None => p.whole = true,
            }
        }
    }

    fn check_due(&self, h: Hwnd, p: &Pending) -> Instant {
        let base = p.base_due();
        match self.checked.get(&h) {
            Some(t) => base.max(*t + CHECK_GAP),
            None => base,
        }
    }

    fn due(&self, h: Hwnd, p: &Pending) -> Instant {
        if p.flags.without_check().any() {
            p.base_due()
        } else {
            self.check_due(h, p)
        }
    }

    /// When the next burst is due.
    pub fn due_at(&self) -> Option<Instant> {
        self.pend.iter().map(|(h, p)| self.due(*h, p)).min()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.pend.is_empty()
    }

    /// The bursts due at `now`. An element read that came too soon after the last one stays pending.
    pub fn take(&mut self, now: Instant) -> Vec<(Hwnd, Pending)> {
        let mut out = Vec::new();
        let hs: Vec<Hwnd> = self.pend.keys().copied().collect();
        for h in hs {
            let Some(p) = self.pend.get(&h) else { continue };
            if now < p.base_due() {
                continue;
            }
            let check_ok = now >= self.check_due(h, p);
            let Some(mut p) = self.pend.remove(&h) else { continue };
            if p.flags.check && !check_ok {
                // The rest now, the read later.
                let rest = Pending {
                    flags: Flags {
                        check: true,
                        focus: p.flags.focus,
                        ..Flags::default()
                    },
                    areas: Vec::new(),
                    whole: false,
                    first: p.first,
                    last: p.last,
                };
                self.pend.insert(h, rest);
                p.flags = p.flags.without_check();
            } else if p.flags.check {
                self.checked.insert(h, now);
            }
            if p.flags.any() {
                out.push((h, p));
            }
        }
        out
    }

    /// Forgets windows that no longer have marks.
    pub fn retain(&mut self, keep: impl Fn(Hwnd) -> bool) {
        self.pend.retain(|h, _| keep(*h));
        self.checked.retain(|h, _| keep(*h));
    }
}

/// The processes to hook: those of windows that have marks, sorted, without 0.
pub fn wanted(pids: impl IntoIterator<Item = u32>) -> Vec<u32> {
    let mut v: Vec<u32> = pids.into_iter().filter(|&p| p != 0).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Hooks to add and to remove to go from `have` to `want`.
pub fn diff(have: &[u32], want: &[u32]) -> (Vec<u32>, Vec<u32>) {
    let add = want.iter().copied().filter(|p| !have.contains(p)).collect();
    let drop = have.iter().copied().filter(|p| !want.contains(p)).collect();
    (add, drop)
}

/// The earliest of some deadlines.
pub fn earliest(ds: impl IntoIterator<Item = Option<Instant>>) -> Option<Instant> {
    ds.into_iter().flatten().min()
}

/// Past its deadline.
pub fn expired(until: Option<Instant>, now: Instant) -> bool {
    until.is_some_and(|u| now >= u)
}

/// Cells per side of a pixel signature.
pub const SIG: usize = 8;
pub type Sig = [u8; SIG * SIG];
/// A cell changed when its mean brightness moved this much...
const CELL_DELTA: i32 = 32;
/// ...and the content changed when this share of cells (percent) did.
const CHANGED_PCT: usize = 60;

/// The area sampled for a picture mark: the mark with a margin, so a hover on the marked control
/// alone does not count as a page change.
pub fn sig_area(r: R) -> R {
    let m = ((r[2] - r[0]).max(r[3] - r[1]) / 2).clamp(24, 160);
    [r[0] - m, r[1] - m, r[2] + m, r[3] + m]
}

/// Mean brightness of an 8x8 grid over 32-bit BGRA pixels. None when the picture is empty or short.
pub fn signature(px: &[u8], w: usize, h: usize) -> Option<Sig> {
    if w == 0 || h == 0 || px.len() < w * h * 4 {
        return None;
    }
    let mut sum = [0u64; SIG * SIG];
    let mut n = [0u64; SIG * SIG];
    // Every pixel of small areas, a sparse grid of large ones.
    let step = ((w * h) / 16384).max(1).isqrt().max(1);
    for y in (0..h).step_by(step) {
        let cy = y * SIG / h;
        for x in (0..w).step_by(step) {
            let i = (y * w + x) * 4;
            let l = (px[i] as u64 * 29 + px[i + 1] as u64 * 150 + px[i + 2] as u64 * 77) >> 8;
            let c = cy * SIG + x * SIG / w;
            sum[c] += l;
            n[c] += 1;
        }
    }
    let mut out = [0u8; SIG * SIG];
    for ((o, s), k) in out.iter_mut().zip(sum).zip(n) {
        *o = s.checked_div(k).unwrap_or(0) as u8;
    }
    Some(out)
}

/// The content under a mark changed materially.
pub fn differs(a: &Sig, b: &Sig) -> bool {
    let n = a
        .iter()
        .zip(b)
        .filter(|(x, y)| (**x as i32 - **y as i32).abs() > CELL_DELTA)
        .count();
    n * 100 >= CHANGED_PCT * SIG * SIG
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el() -> Binding {
        Binding {
            anchor: Anchor::Element,
            hwnd: 7,
            frame: [100, 100, 900, 700],
            rel: [50, 60, 150, 90],
            title: "Inbox - Mail".into(),
            hidden: None,
        }
    }

    fn pic() -> Binding {
        Binding {
            anchor: Anchor::Picture,
            ..el()
        }
    }

    #[test]
    fn scroll_moves_an_element_mark() {
        let mut b = el();
        // A scroll asks for a read; the read moves the mark.
        assert_eq!(apply(&mut b, &Event::Scrolled(7, None)), Decision::Check);
        assert_eq!(
            apply(
                &mut b,
                &Event::Element {
                    rect: [150, 120, 250, 150],
                    offscreen: false
                }
            ),
            Decision::Move([150, 120, 250, 150])
        );
        assert_eq!(b.rel, [50, 20, 150, 50]);
        // The same place again: nothing to do.
        assert_eq!(
            apply(
                &mut b,
                &Event::Element {
                    rect: [150, 120, 250, 150],
                    offscreen: false
                }
            ),
            Decision::Keep
        );
        // Scrolled out of view: hidden; back: shown where it is now.
        assert_eq!(
            apply(
                &mut b,
                &Event::Element {
                    rect: [150, 20, 250, 50],
                    offscreen: true
                }
            ),
            Decision::Hide("offscreen")
        );
        assert_eq!(
            apply(
                &mut b,
                &Event::Element {
                    rect: [150, 20, 250, 50],
                    offscreen: true
                }
            ),
            Decision::Keep
        );
        assert_eq!(
            apply(
                &mut b,
                &Event::Element {
                    rect: [150, 300, 250, 330],
                    offscreen: false
                }
            ),
            Decision::Show([150, 300, 250, 330])
        );
        assert_eq!(b.hidden, None);
    }

    #[test]
    fn element_destroyed_removes() {
        let mut b = el();
        assert_eq!(apply(&mut b, &Event::ElementGone), Decision::Remove("gone"));
        // A picture mark has no element.
        assert_eq!(apply(&mut pic(), &Event::ElementGone), Decision::Keep);
    }

    #[test]
    fn navigation_removes_picture_marks() {
        let mut b = pic();
        assert_eq!(apply(&mut b, &Event::Title(7, "Inbox - Mail".into())), Decision::Keep);
        assert_eq!(
            apply(&mut b, &Event::Title(7, "Sent - Mail".into())),
            Decision::Remove("page changed")
        );
        // The address bar or the selected tab changed.
        assert_eq!(apply(&mut pic(), &Event::Page(7)), Decision::Remove("page changed"));
        // An element mark checks its element instead, then goes with the page too.
        let mut e = el();
        assert_eq!(apply(&mut e, &Event::Title(7, "*Inbox - Mail".into())), Decision::Check);
        assert_eq!(e.title, "*Inbox - Mail");
        assert_eq!(apply(&mut e, &Event::Page(7)), Decision::Remove("page changed"));
    }

    #[test]
    fn window_move_translates_picture_marks() {
        let mut b = pic();
        assert_eq!(
            apply(&mut b, &Event::Frame(7, [130, 90, 930, 690])),
            Decision::Move([180, 150, 280, 180])
        );
        assert_eq!(b.screen(), [180, 150, 280, 180]);
        // Resized: the content reflowed, so the picture mark goes; an element mark moves and is read.
        assert_eq!(
            apply(&mut b, &Event::Frame(7, [130, 90, 1030, 690])),
            Decision::Remove("window resized")
        );
        let mut e = el();
        assert_eq!(
            apply(&mut e, &Event::Frame(7, [100, 100, 1000, 700])),
            Decision::Move([150, 160, 250, 190])
        );
    }

    #[test]
    fn minimise_and_close_remove() {
        for mut b in [el(), pic()] {
            assert_eq!(apply(&mut b, &Event::Minimized(7)), Decision::Remove("window minimized"));
            assert_eq!(apply(&mut b, &Event::Closed(7)), Decision::Remove("window closed"));
        }
    }

    #[test]
    fn cover_hides_element_marks_and_removes_picture_marks() {
        let mut b = el();
        assert_eq!(apply(&mut b, &Event::Front { top: 9, ours: false }), Decision::Hide("covered"));
        assert_eq!(apply(&mut b, &Event::Front { top: 9, ours: false }), Decision::Keep);
        // Moving while covered keeps it hidden; uncovered, it shows where the window is now.
        assert_eq!(apply(&mut b, &Event::Frame(7, [110, 100, 910, 700])), Decision::Keep);
        assert_eq!(
            apply(&mut b, &Event::Front { top: 7, ours: true }),
            Decision::Show([160, 160, 260, 190])
        );
        assert_eq!(
            apply(&mut pic(), &Event::Front { top: 9, ours: false }),
            Decision::Remove("covered")
        );
        // Offscreen stays offscreen when uncovered.
        let mut o = el();
        o.hidden = Some("offscreen");
        assert_eq!(apply(&mut o, &Event::Front { top: 7, ours: true }), Decision::Keep);
    }

    #[test]
    fn scroll_removes_picture_marks_only_where_it_scrolled() {
        let mut b = pic();
        // A list elsewhere in the window scrolled: the mark stays.
        assert_eq!(apply(&mut b, &Event::Scrolled(7, Some([600, 400, 800, 600]))), Decision::Keep);
        assert_eq!(
            apply(&mut b, &Event::Scrolled(7, Some([100, 100, 400, 400]))),
            Decision::Remove("scrolled")
        );
        assert_eq!(apply(&mut pic(), &Event::Scrolled(7, None)), Decision::Remove("scrolled"));
    }

    #[test]
    fn unrelated_window_events_do_nothing() {
        for mut b in [el(), pic()] {
            let before = b.clone();
            for e in [
                Event::Frame(8, [0, 0, 10, 10]),
                Event::Minimized(8),
                Event::Closed(8),
                Event::Title(8, "Other".into()),
                Event::Page(8),
                Event::Scrolled(8, None),
            ] {
                assert_eq!(apply(&mut b, &e), Decision::Keep, "{e:?}");
            }
            assert_eq!(b, before);
        }
        // Pixels matter only where there is no element to read.
        assert_eq!(apply(&mut el(), &Event::Pixels), Decision::Keep);
        assert_eq!(apply(&mut pic(), &Event::Pixels), Decision::Remove("content changed"));
    }

    #[test]
    fn events_are_classified() {
        let f = classify(EVENT_OBJECT_LOCATIONCHANGE, OBJID_WINDOW, true, false);
        assert!(f.frame && !f.check);
        assert!(classify(EVENT_OBJECT_LOCATIONCHANGE, OBJID_CLIENT, false, false).check);
        assert!(!classify(EVENT_OBJECT_LOCATIONCHANGE, OBJID_CARET, false, false).any());
        assert!(!classify(EVENT_OBJECT_LOCATIONCHANGE, OBJID_CURSOR, true, false).any());
        let s = classify(EVENT_OBJECT_VALUECHANGE, OBJID_VSCROLL, false, false);
        assert!(s.scroll && s.check);
        assert!(classify(EVENT_SYSTEM_SCROLLINGEND, OBJID_CLIENT, true, false).scroll);
        assert!(classify(EVENT_OBJECT_NAMECHANGE, OBJID_WINDOW, true, false).title);
        assert!(!classify(EVENT_OBJECT_NAMECHANGE, OBJID_CLIENT, false, false).title);
        assert!(classify(EVENT_OBJECT_VALUECHANGE, OBJID_CLIENT, false, true).page);
        assert!(classify(EVENT_OBJECT_SELECTION, OBJID_CLIENT, false, true).page);
        assert!(!classify(EVENT_OBJECT_SELECTION, OBJID_CLIENT, false, false).page);
        assert!(classify(EVENT_OBJECT_DESTROY, OBJID_WINDOW, true, false).closed);
        assert!(!classify(EVENT_OBJECT_DESTROY, OBJID_CLIENT, false, false).closed);
        assert!(classify(EVENT_SYSTEM_MINIMIZESTART, OBJID_WINDOW, true, false).min);
        assert!(classify(EVENT_SYSTEM_FOREGROUND, OBJID_WINDOW, true, false).front);
        assert!(classify(EVENT_OBJECT_FOCUS, OBJID_CLIENT, false, false).focus);
    }

    #[test]
    fn bursts_coalesce() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut c = Coalesce::default();
        let frame = Flags {
            frame: true,
            ..Flags::default()
        };
        // A drag: one event every 4 ms. Handled no later than MAX_WAIT after the first.
        for i in 0..5 {
            c.push(7, frame, None, ms(i * 4));
        }
        assert_eq!(c.due_at(), Some(ms(16)));
        assert!(c.take(ms(15)).is_empty());
        let got = c.take(ms(16));
        assert_eq!(got.len(), 1);
        assert!(got[0].1.flags.frame);
        assert!(c.is_empty());
        // A lone event: QUIET after it.
        c.push(7, frame, None, ms(100));
        assert_eq!(c.due_at(), Some(ms(100) + QUIET));
        // Closing is handled at once.
        let closed = Flags {
            closed: true,
            ..Flags::default()
        };
        c.push(8, closed, None, ms(101));
        assert_eq!(c.due_at(), Some(ms(101)));
        // Empty flags are ignored; scrolled areas are kept.
        c.push(9, Flags::default(), None, ms(101));
        let scroll = Flags {
            scroll: true,
            ..Flags::default()
        };
        c.push(9, scroll, Some([1, 2, 3, 4]), ms(102));
        c.push(9, scroll, Some([1, 2, 3, 4]), ms(103));
        let got = c.take(ms(200));
        let nine = got.iter().find(|(h, _)| *h == 9).unwrap();
        assert_eq!((nine.1.areas.clone(), nine.1.whole), (vec![[1, 2, 3, 4]], false));
        assert_eq!(got.len(), 3);
    }

    #[test]
    fn element_reads_are_spaced() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut c = Coalesce::default();
        let both = Flags {
            check: true,
            frame: true,
            ..Flags::default()
        };
        c.push(7, both, None, ms(0));
        let got = c.take(ms(10));
        assert!(got[0].1.flags.check);
        // Another burst 10 ms later: the frame now, the read when CHECK_GAP is up.
        c.push(7, both, None, ms(12));
        let got = c.take(ms(30));
        assert!(got[0].1.flags.frame && !got[0].1.flags.check);
        assert_eq!(c.due_at(), Some(ms(10) + CHECK_GAP));
        assert!(c.take(ms(40)).is_empty());
        let got = c.take(ms(43));
        assert!(got[0].1.flags.check && !got[0].1.flags.frame);
        assert!(c.is_empty());
        // Windows without marks are forgotten.
        c.push(7, both, None, ms(50));
        c.retain(|h| h != 7);
        assert!(c.is_empty() && c.due_at().is_none());
    }

    #[test]
    fn no_subscriptions_after_the_last_mark() {
        let have = wanted([40, 12, 40, 0]);
        assert_eq!(have, vec![12, 40]);
        let (add, drop) = diff(&[], &have);
        assert_eq!((add, drop), (vec![12, 40], vec![]));
        let (add, drop) = diff(&have, &wanted([40]));
        assert_eq!((add, drop), (vec![], vec![12]));
        // The last mark went: nothing wanted, every hook dropped.
        let none = wanted(std::iter::empty());
        assert!(none.is_empty());
        let (add, drop) = diff(&have, &none);
        assert!(add.is_empty());
        assert_eq!(drop, have);
    }

    #[test]
    fn expiry() {
        let now = Instant::now();
        assert!(!expired(None, now));
        assert!(expired(Some(now), now));
        assert!(!expired(Some(now + Duration::from_millis(1)), now));
        assert_eq!(
            earliest([None, Some(now + Duration::from_secs(2)), Some(now + Duration::from_secs(1))]),
            Some(now + Duration::from_secs(1))
        );
        assert_eq!(earliest([None, None]), None);
    }

    #[test]
    fn pixel_signatures() {
        let (w, h) = (64usize, 48usize);
        let fill = |f: &dyn Fn(usize, usize) -> u8| {
            let mut v = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let i = (y * w + x) * 4;
                    let l = f(x, y);
                    v[i..i + 4].copy_from_slice(&[l, l, l, 255]);
                }
            }
            v
        };
        let page = fill(&|x, y| if (x / 8 + y / 6) % 2 == 0 { 230 } else { 40 });
        let a = signature(&page, w, h).unwrap();
        // A hover: one control in the middle lights up.
        let hover = fill(&|x, y| {
            if (24..40).contains(&x) && (18..30).contains(&y) {
                255
            } else if (x / 8 + y / 6) % 2 == 0 {
                230
            } else {
                40
            }
        });
        assert!(!differs(&a, &signature(&hover, w, h).unwrap()));
        // Another page.
        let other = fill(&|x, y| if (x / 8 + y / 6) % 2 == 0 { 40 } else { 230 });
        assert!(differs(&a, &signature(&other, w, h).unwrap()));
        assert!(signature(&page, 0, 0).is_none() && signature(&page[..10], w, h).is_none());
        assert_eq!(sig_area([100, 100, 110, 110]), [76, 76, 134, 134]);
    }
}
