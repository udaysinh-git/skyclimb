//! The UIA worker protocol: what `serve` and `skyclimb uia-worker` say to each other over the child's
//! stdin and stdout.
//!
//! Frames are a little-endian u32 length followed by that many bytes. A frame holds one request or
//! one response, encoded by hand (fixed-width integers, length-prefixed UTF-8 strings, a bit set for
//! the boolean fields of a node). One request is in flight per worker at a time, so frames carry no
//! ids: a worker that misses its deadline is killed, and its pipe goes with it.

use std::io::{Read, Write};
use std::time::Duration;

use crate::sys::uia::{Acquired, Dispatch, ElKey, Fresh, Limits, Node, Part, Pattern, Pointed, ScrollDir};
use crate::sys::win32::Hwnd;

/// Frames above this size are refused (a 5,000-node read is well under 2 MB).
pub const MAX_FRAME: usize = 64 << 20;

#[derive(Debug, Clone, PartialEq)]
pub enum Req {
    /// Answered with `Resp::Pong` (the worker's pid). Measures the round trip.
    Ping,
    /// A full read of `main` and its surfaces; remembers every uniquely keyed element.
    ReadWindow {
        main: Hwnd,
        extra: Vec<Hwnd>,
        limits: Limits,
    },
    ReadPart {
        main: Hwnd,
        part: Part,
        limits: Limits,
    },
    /// Re-reads one remembered element.
    Refresh {
        main: Hwnd,
        key: ElKey,
    },
    /// Like `Refresh`, for an act: `Resp::Node(None)` when the element is not remembered or cannot be
    /// re-read on its own (the caller then resolves it with a full read).
    ResolveLive {
        main: Hwnd,
        key: ElKey,
    },
    /// One pattern call on the remembered element with this key.
    Dispatch {
        main: Hwnd,
        key: ElKey,
        pattern: Pattern,
        /// The stop word the operation started at; the call goes out only while the engine's stop
        /// cell holds exactly this word.
        expect: u64,
    },
    /// Queries a window's root and document through UIA, which makes Chromium turn its tree on.
    Poke {
        h: Hwnd,
    },
    /// `n` made-up nodes, for measuring the wire alone.
    Synthetic {
        n: u32,
    },
    /// The element under a physical screen point and its ancestors (`Resp::Point`). Windows of
    /// `skip_pid` (the server's overlay) are looked through; `only_pid` (test points, else 0) limits the
    /// answer to that process's windows.
    FromPoint {
        x: i32,
        y: i32,
        skip_pid: u32,
        only_pid: u32,
    },
    /// A picture of window `h` (PrintWindow), cropped to `crop` (screen pixels), with `masks` painted
    /// over, scaled so the long side is at most `max_side`, as PNG (`Resp::Image`).
    Capture {
        h: Hwnd,
        crop: [i32; 4],
        masks: Vec<[i32; 4]>,
        max_side: u32,
    },
    /// Screen rects of `phrase` in the remembered element's text (`Resp::Rects`).
    TextRects {
        main: Hwnd,
        key: ElKey,
        phrase: String,
    },
    /// The element with keyboard focus (`Resp::Node`), remembered under `main`; None when it is not
    /// in `main` or one of its windows.
    Focused {
        main: Hwnd,
    },
    /// The `n` characters before the caret in a remembered element (`Resp::Caret`).
    BeforeCaret {
        main: Hwnd,
        key: ElKey,
        n: u32,
    },
    /// A remembered element's text with its formatting, rendered (`Resp::Rich`).
    RichText {
        main: Hwnd,
        key: ElKey,
        label: String,
    },
}

/// A picture from `Req::Capture`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shot {
    /// Size sent, after scaling.
    pub w: u32,
    pub h: u32,
    /// Size of the crop before scaling.
    pub src_w: u32,
    pub src_h: u32,
    pub png: Vec<u8>,
    /// Mask rects that fell inside the crop.
    pub masked: u32,
    pub capture_us: u64,
    pub encode_us: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Resp {
    /// First frame from a worker once COM and the UIA client are up.
    Ready {
        pid: u32,
    },
    Pong {
        pid: u32,
    },
    Acq(Result<Acquired, String>),
    Part(Result<Option<Acquired>, String>),
    Fresh(Fresh),
    Node(Option<Node>),
    Dispatch(Dispatch),
    Point(Result<Pointed, String>),
    Image(Result<Shot, String>),
    /// None: the element has no TextPattern.
    Rects(Result<Option<Vec<[i32; 4]>>, String>),
    /// The text before the caret and whether the selection is a bare caret; None: no TextPattern.
    Caret(Result<Option<(String, bool)>, String>),
    /// The rendered formatted text; None: no TextPattern.
    Rich(Result<Option<String>, String>),
    Done,
    /// The worker could not decode a request.
    Bad(String),
}

// ---------------------------------------------------------------------------
// Codec
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct W(pub Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn hwnd(&mut self, v: Hwnd) {
        self.0.extend_from_slice(&(v as i64).to_le_bytes());
    }
    fn bool(&mut self, v: bool) {
        self.u8(v as u8);
    }
    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.0.extend_from_slice(s.as_bytes());
    }
    fn ints(&mut self, v: &[i32]) {
        self.u32(v.len() as u32);
        for x in v {
            self.i32(*x);
        }
    }
    fn hwnds(&mut self, v: &[Hwnd]) {
        self.u32(v.len() as u32);
        for x in v {
            self.hwnd(*x);
        }
    }
    fn key(&mut self, k: &ElKey) {
        self.ints(&k.0);
        self.i32(k.1);
    }
    fn rect(&mut self, r: &[i32; 4]) {
        for x in r {
            self.i32(*x);
        }
    }
    fn rects(&mut self, v: &[[i32; 4]]) {
        self.u32(v.len() as u32);
        for r in v {
            self.rect(r);
        }
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn limits(&mut self, l: &Limits) {
        self.u32(l.node_budget as u32);
        self.u64(l.deadline.as_millis() as u64);
    }
    fn res_str<T>(&mut self, r: &Result<T, String>, ok: impl FnOnce(&mut W, &T)) {
        match r {
            Ok(v) => {
                self.u8(0);
                ok(self, v);
            }
            Err(e) => {
                self.u8(1);
                self.str(e);
            }
        }
    }

    pub fn node(&mut self, n: &Node) {
        let flags = [
            n.enabled,
            n.offscreen,
            n.password,
            n.focused,
            n.selected,
            n.has_invoke,
            n.has_value,
            n.has_toggle,
            n.has_expand,
            n.has_selection_item,
            n.has_text,
            n.has_scroll_item,
            n.has_scroll,
            n.value.is_some(),
            n.toggle.is_some(),
            n.expand.is_some(),
            n.focusable,
            n.read_only.is_some(),
            n.read_only == Some(true),
            n.caps_ok,
            n.props_failed,
        ]
        .iter()
        .enumerate()
        .fold(0u32, |acc, (i, b)| acc | ((*b as u32) << i));
        self.u32(flags);
        self.u16(n.depth);
        self.ints(&n.runtime_id);
        self.i32(n.control_type);
        self.str(&n.name);
        self.str(&n.automation_id);
        for r in n.rect {
            self.i32(r);
        }
        if let Some(v) = &n.value {
            self.str(v);
        }
        if let Some(t) = n.toggle {
            self.i32(t);
        }
        if let Some(e) = n.expand {
            self.i32(e);
        }
    }

    fn acquired(&mut self, a: &Acquired) {
        self.u32(a.nodes.len() as u32);
        for n in &a.nodes {
            self.node(n);
        }
        self.u8(match a.truncated {
            None => 0,
            Some("budget") => 1,
            Some("deadline") => 2,
            Some(_) => 3,
        });
        self.bool(a.partial);
        self.bool(a.dialog);
        self.u32(a.uia_calls);
        self.u32(a.node_errors);
        self.u64(a.call_us);
        self.u64(a.total_us);
    }

    fn pattern(&mut self, p: &Pattern) {
        match p {
            Pattern::Invoke => self.u8(0),
            Pattern::Toggle => self.u8(1),
            Pattern::Select => self.u8(2),
            Pattern::Expand => self.u8(3),
            Pattern::Collapse => self.u8(4),
            Pattern::SetValue(v) => {
                self.u8(5);
                self.str(v);
            }
            Pattern::Focus => self.u8(6),
            Pattern::ScrollIntoView => self.u8(7),
            Pattern::Scroll(d) => {
                self.u8(8);
                self.u8(match d {
                    ScrollDir::Up => 0,
                    ScrollDir::Down => 1,
                    ScrollDir::Left => 2,
                    ScrollDir::Right => 3,
                    ScrollDir::Top => 4,
                    ScrollDir::Bottom => 5,
                });
            }
        }
    }

    pub fn req(&mut self, r: &Req) {
        match r {
            Req::Ping => self.u8(0),
            Req::ReadWindow { main, extra, limits } => {
                self.u8(2);
                self.hwnd(*main);
                self.hwnds(extra);
                self.limits(limits);
            }
            Req::ReadPart { main, part, limits } => {
                self.u8(3);
                self.hwnd(*main);
                match part {
                    Part::Hwnd(h) => {
                        self.u8(0);
                        self.hwnd(*h);
                    }
                    Part::Key(k) => {
                        self.u8(1);
                        self.key(k);
                    }
                    Part::Context(k) => {
                        self.u8(2);
                        self.key(k);
                    }
                    Part::Ancestors(k) => {
                        self.u8(3);
                        self.key(k);
                    }
                    Part::Selected => self.u8(4),
                }
                self.limits(limits);
            }
            Req::Refresh { main, key } => {
                self.u8(4);
                self.hwnd(*main);
                self.key(key);
            }
            Req::ResolveLive { main, key } => {
                self.u8(5);
                self.hwnd(*main);
                self.key(key);
            }
            Req::Dispatch {
                main,
                key,
                pattern,
                expect,
            } => {
                self.u8(6);
                self.hwnd(*main);
                self.key(key);
                self.pattern(pattern);
                self.u64(*expect);
            }
            Req::Poke { h } => {
                self.u8(7);
                self.hwnd(*h);
            }
            Req::Synthetic { n } => {
                self.u8(8);
                self.u32(*n);
            }
            Req::FromPoint { x, y, skip_pid, only_pid } => {
                self.u8(9);
                self.i32(*x);
                self.i32(*y);
                self.u32(*skip_pid);
                self.u32(*only_pid);
            }
            Req::Capture { h, crop, masks, max_side } => {
                self.u8(10);
                self.hwnd(*h);
                self.rect(crop);
                self.rects(masks);
                self.u32(*max_side);
            }
            Req::TextRects { main, key, phrase } => {
                self.u8(11);
                self.hwnd(*main);
                self.key(key);
                self.str(phrase);
            }
            Req::Focused { main } => {
                self.u8(12);
                self.hwnd(*main);
            }
            Req::BeforeCaret { main, key, n } => {
                self.u8(13);
                self.hwnd(*main);
                self.key(key);
                self.u32(*n);
            }
            Req::RichText { main, key, label } => {
                self.u8(14);
                self.hwnd(*main);
                self.key(key);
                self.str(label);
            }
        }
    }

    pub fn resp(&mut self, r: &Resp) {
        match r {
            Resp::Ready { pid } => {
                self.u8(0);
                self.u32(*pid);
            }
            Resp::Pong { pid } => {
                self.u8(1);
                self.u32(*pid);
            }
            Resp::Acq(a) => {
                self.u8(2);
                self.res_str(a, |w, a| w.acquired(a));
            }
            Resp::Part(p) => {
                self.u8(3);
                self.res_str(p, |w, a| match a {
                    None => w.u8(0),
                    Some(a) => {
                        w.u8(1);
                        w.acquired(a);
                    }
                });
            }
            Resp::Fresh(f) => {
                self.u8(4);
                match f {
                    Fresh::Node(n) => {
                        self.u8(0);
                        self.node(n);
                    }
                    Fresh::Gone => self.u8(1),
                    Fresh::NotCached => self.u8(2),
                    Fresh::Error(e) => {
                        self.u8(3);
                        self.str(e);
                    }
                }
            }
            Resp::Node(n) => {
                self.u8(5);
                match n {
                    None => self.u8(0),
                    Some(n) => {
                        self.u8(1);
                        self.node(n);
                    }
                }
            }
            Resp::Dispatch(d) => {
                self.u8(6);
                match d {
                    Dispatch::Stale => self.u8(0),
                    Dispatch::Ambiguous(k) => {
                        self.u8(1);
                        self.u32(*k as u32);
                    }
                    Dispatch::NotSent(why) => {
                        self.u8(2);
                        self.str(why);
                    }
                    Dispatch::Sent {
                        pattern,
                        result,
                        dispatch_us,
                    } => {
                        self.u8(3);
                        self.pattern(pattern);
                        match result {
                            Ok(()) => self.u8(0),
                            Err((m, proves_nothing)) => {
                                self.u8(1);
                                self.str(m);
                                self.bool(*proves_nothing);
                            }
                        }
                        self.u64(*dispatch_us);
                    }
                }
            }
            Resp::Point(p) => {
                self.u8(9);
                self.res_str(p, |w, p| {
                    w.hwnd(p.top);
                    w.u32(p.chain.len() as u32);
                    for n in &p.chain {
                        w.node(n);
                    }
                    w.u8(p.searched as u8);
                });
            }
            Resp::Image(i) => {
                self.u8(10);
                self.res_str(i, |w, s| {
                    w.u32(s.w);
                    w.u32(s.h);
                    w.u32(s.src_w);
                    w.u32(s.src_h);
                    w.bytes(&s.png);
                    w.u32(s.masked);
                    w.u64(s.capture_us);
                    w.u64(s.encode_us);
                });
            }
            Resp::Rects(r) => {
                self.u8(11);
                self.res_str(r, |w, v| match v {
                    None => w.u8(0),
                    Some(v) => {
                        w.u8(1);
                        w.rects(v);
                    }
                });
            }
            Resp::Caret(r) => {
                self.u8(12);
                self.res_str(r, |w, v| match v {
                    None => w.u8(0),
                    Some((t, bare)) => {
                        w.u8(1);
                        w.str(t);
                        w.u8(u8::from(*bare));
                    }
                });
            }
            Resp::Rich(r) => {
                self.u8(13);
                self.res_str(r, |w, v| match v {
                    None => w.u8(0),
                    Some(t) => {
                        w.u8(1);
                        w.str(t);
                    }
                });
            }
            Resp::Done => self.u8(7),
            Resp::Bad(e) => {
                self.u8(8);
                self.str(e);
            }
        }
    }
}

pub struct R<'a> {
    b: &'a [u8],
    i: usize,
}

type Res<T> = Result<T, String>;

impl<'a> R<'a> {
    pub fn new(b: &'a [u8]) -> R<'a> {
        R { b, i: 0 }
    }
    fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        let end = self.i.checked_add(n).filter(|&e| e <= self.b.len()).ok_or("frame too short")?;
        let s = &self.b[self.i..end];
        self.i = end;
        Ok(s)
    }
    fn u8(&mut self) -> Res<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Res<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().map_err(|_| "u16")?))
    }
    fn u32(&mut self) -> Res<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().map_err(|_| "u32")?))
    }
    fn i32(&mut self) -> Res<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().map_err(|_| "i32")?))
    }
    fn u64(&mut self) -> Res<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().map_err(|_| "u64")?))
    }
    fn hwnd(&mut self) -> Res<Hwnd> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().map_err(|_| "hwnd")?) as Hwnd)
    }
    fn bool(&mut self) -> Res<bool> {
        Ok(self.u8()? != 0)
    }
    /// A count, checked against the bytes left so a bad length cannot allocate wildly.
    fn len(&mut self, unit: usize) -> Res<usize> {
        let n = self.u32()? as usize;
        if n.saturating_mul(unit) > self.b.len() - self.i {
            return Err("bad length".into());
        }
        Ok(n)
    }
    fn str(&mut self) -> Res<String> {
        let n = self.len(1)?;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| "bad UTF-8".into())
    }
    fn ints(&mut self) -> Res<Vec<i32>> {
        let n = self.len(4)?;
        (0..n).map(|_| self.i32()).collect()
    }
    fn hwnds(&mut self) -> Res<Vec<Hwnd>> {
        let n = self.len(8)?;
        (0..n).map(|_| self.hwnd()).collect()
    }
    fn key(&mut self) -> Res<ElKey> {
        Ok((self.ints()?, self.i32()?))
    }
    fn rect(&mut self) -> Res<[i32; 4]> {
        Ok([self.i32()?, self.i32()?, self.i32()?, self.i32()?])
    }
    fn rects(&mut self) -> Res<Vec<[i32; 4]>> {
        let n = self.len(16)?;
        (0..n).map(|_| self.rect()).collect()
    }
    fn bytes(&mut self) -> Res<Vec<u8>> {
        let n = self.len(1)?;
        Ok(self.take(n)?.to_vec())
    }
    fn limits(&mut self) -> Res<Limits> {
        Ok(Limits {
            node_budget: self.u32()? as usize,
            deadline: Duration::from_millis(self.u64()?),
        })
    }
    fn res_str<T>(&mut self, ok: impl FnOnce(&mut Self) -> Res<T>) -> Res<Result<T, String>> {
        match self.u8()? {
            0 => Ok(Ok(ok(self)?)),
            1 => Ok(Err(self.str()?)),
            t => Err(format!("bad result tag {t}")),
        }
    }

    pub fn node(&mut self) -> Res<Node> {
        let f = self.u32()?;
        let bit = |i: u32| f & (1 << i) != 0;
        let mut n = Node {
            enabled: bit(0),
            offscreen: bit(1),
            password: bit(2),
            focused: bit(3),
            selected: bit(4),
            has_invoke: bit(5),
            has_value: bit(6),
            has_toggle: bit(7),
            has_expand: bit(8),
            has_selection_item: bit(9),
            has_text: bit(10),
            has_scroll_item: bit(11),
            has_scroll: bit(12),
            focusable: bit(16),
            read_only: bit(17).then_some(bit(18)),
            caps_ok: bit(19),
            props_failed: bit(20),
            depth: self.u16()?,
            runtime_id: self.ints()?,
            control_type: self.i32()?,
            name: self.str()?,
            automation_id: self.str()?,
            ..Default::default()
        };
        for r in n.rect.iter_mut() {
            *r = self.i32()?;
        }
        if bit(13) {
            n.value = Some(self.str()?);
        }
        if bit(14) {
            n.toggle = Some(self.i32()?);
        }
        if bit(15) {
            n.expand = Some(self.i32()?);
        }
        Ok(n)
    }

    fn acquired(&mut self) -> Res<Acquired> {
        // A node takes at least 32 bytes on the wire.
        let n = self.len(32)?;
        let mut nodes = Vec::with_capacity(n);
        for _ in 0..n {
            nodes.push(self.node()?);
        }
        Ok(Acquired {
            nodes,
            truncated: match self.u8()? {
                0 => None,
                1 => Some("budget"),
                2 => Some("deadline"),
                _ => Some("other"),
            },
            partial: self.bool()?,
            dialog: self.bool()?,
            uia_calls: self.u32()?,
            node_errors: self.u32()?,
            call_us: self.u64()?,
            total_us: self.u64()?,
        })
    }

    fn pattern(&mut self) -> Res<Pattern> {
        Ok(match self.u8()? {
            0 => Pattern::Invoke,
            1 => Pattern::Toggle,
            2 => Pattern::Select,
            3 => Pattern::Expand,
            4 => Pattern::Collapse,
            5 => Pattern::SetValue(self.str()?),
            6 => Pattern::Focus,
            7 => Pattern::ScrollIntoView,
            8 => Pattern::Scroll(match self.u8()? {
                0 => ScrollDir::Up,
                1 => ScrollDir::Down,
                2 => ScrollDir::Left,
                3 => ScrollDir::Right,
                4 => ScrollDir::Top,
                5 => ScrollDir::Bottom,
                d => return Err(format!("bad scroll direction {d}")),
            }),
            t => return Err(format!("bad pattern tag {t}")),
        })
    }

    pub fn req(&mut self) -> Res<Req> {
        let r = match self.u8()? {
            0 => Req::Ping,
            2 => Req::ReadWindow {
                main: self.hwnd()?,
                extra: self.hwnds()?,
                limits: self.limits()?,
            },
            3 => Req::ReadPart {
                main: self.hwnd()?,
                part: match self.u8()? {
                    0 => Part::Hwnd(self.hwnd()?),
                    1 => Part::Key(self.key()?),
                    2 => Part::Context(self.key()?),
                    3 => Part::Ancestors(self.key()?),
                    4 => Part::Selected,
                    t => return Err(format!("bad part tag {t}")),
                },
                limits: self.limits()?,
            },
            4 => Req::Refresh {
                main: self.hwnd()?,
                key: self.key()?,
            },
            5 => Req::ResolveLive {
                main: self.hwnd()?,
                key: self.key()?,
            },
            6 => Req::Dispatch {
                main: self.hwnd()?,
                key: self.key()?,
                pattern: self.pattern()?,
                expect: self.u64()?,
            },
            7 => Req::Poke { h: self.hwnd()? },
            8 => Req::Synthetic { n: self.u32()? },
            9 => Req::FromPoint {
                x: self.i32()?,
                y: self.i32()?,
                skip_pid: self.u32()?,
                only_pid: self.u32()?,
            },
            10 => Req::Capture {
                h: self.hwnd()?,
                crop: self.rect()?,
                masks: self.rects()?,
                max_side: self.u32()?,
            },
            11 => Req::TextRects {
                main: self.hwnd()?,
                key: self.key()?,
                phrase: self.str()?,
            },
            12 => Req::Focused { main: self.hwnd()? },
            13 => Req::BeforeCaret {
                main: self.hwnd()?,
                key: self.key()?,
                n: self.u32()?,
            },
            14 => Req::RichText {
                main: self.hwnd()?,
                key: self.key()?,
                label: self.str()?,
            },
            t => return Err(format!("bad request tag {t}")),
        };
        self.end()?;
        Ok(r)
    }

    pub fn resp(&mut self) -> Res<Resp> {
        let r = match self.u8()? {
            0 => Resp::Ready { pid: self.u32()? },
            1 => Resp::Pong { pid: self.u32()? },
            2 => Resp::Acq(self.res_str(|r| r.acquired())?),
            3 => Resp::Part(self.res_str(|r| match r.u8()? {
                0 => Ok(None),
                1 => Ok(Some(r.acquired()?)),
                t => Err(format!("bad option tag {t}")),
            })?),
            4 => Resp::Fresh(match self.u8()? {
                0 => Fresh::Node(self.node()?),
                1 => Fresh::Gone,
                2 => Fresh::NotCached,
                3 => Fresh::Error(self.str()?),
                t => return Err(format!("bad fresh tag {t}")),
            }),
            5 => Resp::Node(match self.u8()? {
                0 => None,
                1 => Some(self.node()?),
                t => return Err(format!("bad option tag {t}")),
            }),
            6 => Resp::Dispatch(match self.u8()? {
                0 => Dispatch::Stale,
                1 => Dispatch::Ambiguous(self.u32()? as usize),
                2 => Dispatch::NotSent(self.str()?),
                3 => Dispatch::Sent {
                    pattern: self.pattern()?,
                    result: match self.u8()? {
                        0 => Ok(()),
                        1 => Err((self.str()?, self.bool()?)),
                        t => return Err(format!("bad result tag {t}")),
                    },
                    dispatch_us: self.u64()?,
                },
                t => return Err(format!("bad dispatch tag {t}")),
            }),
            7 => Resp::Done,
            8 => Resp::Bad(self.str()?),
            9 => Resp::Point(self.res_str(|r| {
                let top = r.hwnd()?;
                let n = r.len(32)?;
                let chain = (0..n).map(|_| r.node()).collect::<Res<Vec<Node>>>()?;
                let searched = r.u8()? != 0;
                Ok(Pointed { top, chain, searched })
            })?),
            10 => Resp::Image(self.res_str(|r| {
                Ok(Shot {
                    w: r.u32()?,
                    h: r.u32()?,
                    src_w: r.u32()?,
                    src_h: r.u32()?,
                    png: r.bytes()?,
                    masked: r.u32()?,
                    capture_us: r.u64()?,
                    encode_us: r.u64()?,
                })
            })?),
            11 => Resp::Rects(self.res_str(|r| match r.u8()? {
                0 => Ok(None),
                1 => Ok(Some(r.rects()?)),
                t => Err(format!("bad option tag {t}")),
            })?),
            12 => Resp::Caret(self.res_str(|r| match r.u8()? {
                0 => Ok(None),
                1 => Ok(Some((r.str()?, r.u8()? != 0))),
                t => Err(format!("bad option tag {t}")),
            })?),
            13 => Resp::Rich(self.res_str(|r| match r.u8()? {
                0 => Ok(None),
                1 => Ok(Some(r.str()?)),
                t => Err(format!("bad option tag {t}")),
            })?),
            t => return Err(format!("bad response tag {t}")),
        };
        self.end()?;
        Ok(r)
    }

    fn end(&self) -> Res<()> {
        if self.i == self.b.len() {
            Ok(())
        } else {
            Err(format!("{} bytes left over in frame", self.b.len() - self.i))
        }
    }
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

/// Encodes `body` behind a 4-byte length and writes it in one call.
pub fn write_frame(out: &mut impl Write, fill: impl FnOnce(&mut W)) -> std::io::Result<usize> {
    let mut w = W(Vec::with_capacity(256));
    w.0.extend_from_slice(&[0; 4]);
    fill(&mut w);
    let len = (w.0.len() - 4) as u32;
    w.0[..4].copy_from_slice(&len.to_le_bytes());
    out.write_all(&w.0)?;
    out.flush()?;
    Ok(w.0.len())
}

/// Reads one frame. Ok(None) on a clean end of stream before a frame starts.
pub fn read_frame(inp: &mut impl Read) -> std::io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match inp.read(&mut len[got..])? {
            0 if got == 0 => return Ok(None),
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => got += n,
        }
    }
    let n = u32::from_le_bytes(len) as usize;
    if n > MAX_FRAME {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut buf = vec![0u8; n];
    inp.read_exact(&mut buf)?;
    Ok(Some(buf))
}

pub fn decode_req(b: &[u8]) -> Res<Req> {
    R::new(b).req()
}

pub fn decode_resp(b: &[u8]) -> Res<Resp> {
    R::new(b).resp()
}

/// `n` made-up nodes shaped like a real read: names, ids, some values, a few levels deep.
pub fn synthetic(n: u32) -> Acquired {
    let nodes = (0..n)
        .map(|i| Node {
            depth: (i % 7) as u16,
            runtime_id: vec![42, 0x1234, i as i32, 7],
            control_type: 50000 + (i % 40) as i32,
            name: format!("Element number {i}"),
            automation_id: format!("item{i}"),
            enabled: true,
            rect: [i as i32, 10, i as i32 + 80, 36],
            value: (i % 5 == 0).then(|| format!("value {i}")),
            toggle: (i % 11 == 0).then_some(1),
            has_invoke: i % 2 == 0,
            has_value: i % 5 == 0,
            ..Default::default()
        })
        .collect();
    Acquired {
        nodes,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_req(r: Req) {
        let mut w = W::default();
        w.req(&r);
        assert_eq!(decode_req(&w.0).unwrap(), r);
    }

    fn round_resp(r: Resp) {
        let mut w = W::default();
        w.resp(&r);
        assert_eq!(decode_resp(&w.0).unwrap(), r);
    }

    fn sample_node() -> Node {
        Node {
            depth: 3,
            runtime_id: vec![42, -7, 99],
            control_type: 50004,
            name: "Gr\u{fc}\u{df}e \u{2192} \"x\"".into(),
            automation_id: "id1".into(),
            enabled: true,
            password: false,
            focused: true,
            rect: [-10, 20, 300, -4],
            value: Some(String::new()),
            toggle: Some(2),
            expand: None,
            selected: true,
            has_value: true,
            has_scroll: true,
            ..Default::default()
        }
    }

    #[test]
    fn requests_round_trip() {
        let l = Limits {
            node_budget: 5000,
            deadline: Duration::from_millis(3000),
        };
        let key = (vec![1, 2, 3], 50000);
        round_req(Req::Ping);
        round_req(Req::ReadWindow {
            main: -1,
            extra: vec![1, 2, isize::MAX],
            limits: l,
        });
        round_req(Req::ReadPart {
            main: 5,
            part: Part::Key(key.clone()),
            limits: l,
        });
        round_req(Req::ReadPart {
            main: 5,
            part: Part::Hwnd(9),
            limits: l,
        });
        round_req(Req::Refresh { main: 5, key: key.clone() });
        round_req(Req::ResolveLive { main: 5, key: key.clone() });
        for pattern in [
            Pattern::Invoke,
            Pattern::Toggle,
            Pattern::Select,
            Pattern::Expand,
            Pattern::Collapse,
            Pattern::SetValue("a\r\nb \u{1f600}".into()),
            Pattern::Focus,
            Pattern::ScrollIntoView,
            Pattern::Scroll(ScrollDir::Bottom),
            Pattern::Scroll(ScrollDir::Left),
        ] {
            round_req(Req::Dispatch {
                main: 5,
                key: key.clone(),
                pattern,
                expect: 42,
            });
        }
        round_req(Req::Poke { h: 77 });
        round_req(Req::Synthetic { n: 2000 });
        round_req(Req::FromPoint {
            x: -5,
            y: 1200,
            skip_pid: 42,
            only_pid: 7,
        });
        round_req(Req::Capture {
            h: 9,
            crop: [1, 2, 300, 400],
            masks: vec![[5, 6, 7, 8], [-1, -2, 3, 4]],
            max_side: 1024,
        });
        round_req(Req::TextRects {
            main: 5,
            key: key.clone(),
            phrase: "exact phrase".into(),
        });
        round_req(Req::Focused { main: 77 });
        round_req(Req::BeforeCaret {
            main: 5,
            key: key.clone(),
            n: 11,
        });
        round_req(Req::RichText {
            main: 5,
            key: key.clone(),
            label: "e3".into(),
        });
    }

    #[test]
    fn responses_round_trip() {
        let mut a = synthetic(50);
        a.nodes.push(sample_node());
        a.truncated = Some("deadline");
        a.partial = true;
        a.uia_calls = 3;
        a.node_errors = 1;
        a.call_us = 1234;
        a.total_us = 99999;
        round_resp(Resp::Ready { pid: 7 });
        round_resp(Resp::Pong { pid: 8 });
        round_resp(Resp::Acq(Ok(a.clone())));
        round_resp(Resp::Acq(Err("subtree: boom".into())));
        round_resp(Resp::Part(Ok(None)));
        round_resp(Resp::Part(Ok(Some(a))));
        round_resp(Resp::Fresh(Fresh::Node(sample_node())));
        round_resp(Resp::Fresh(Fresh::Gone));
        round_resp(Resp::Fresh(Fresh::NotCached));
        round_resp(Resp::Fresh(Fresh::Error("e".into())));
        round_resp(Resp::Node(None));
        round_resp(Resp::Node(Some(sample_node())));
        round_resp(Resp::Dispatch(Dispatch::Stale));
        round_resp(Resp::Dispatch(Dispatch::Ambiguous(3)));
        round_resp(Resp::Dispatch(Dispatch::NotSent("no".into())));
        round_resp(Resp::Dispatch(Dispatch::Sent {
            pattern: Pattern::SetValue("v".into()),
            result: Err(("refused".into(), true)),
            dispatch_us: 55,
        }));
        round_resp(Resp::Dispatch(Dispatch::Sent {
            pattern: Pattern::Invoke,
            result: Ok(()),
            dispatch_us: 1,
        }));
        round_resp(Resp::Done);
        round_resp(Resp::Bad("x".into()));
        round_resp(Resp::Point(Ok(Pointed {
            top: 77,
            chain: vec![sample_node(), sample_node()],
            searched: true,
        })));
        round_resp(Resp::Point(Err("nothing there".into())));
        round_resp(Resp::Image(Ok(Shot {
            w: 10,
            h: 20,
            src_w: 30,
            src_h: 40,
            png: vec![0x89, 1, 2, 3],
            masked: 1,
            capture_us: 5,
            encode_us: 6,
        })));
        round_resp(Resp::Image(Err("blank".into())));
        round_resp(Resp::Rects(Ok(None)));
        round_resp(Resp::Rects(Ok(Some(vec![[1, 2, 3, 4]]))));
        round_resp(Resp::Rects(Err("x".into())));
        round_resp(Resp::Caret(Ok(None)));
        round_resp(Resp::Caret(Ok(Some(("hello world".into(), true)))));
        round_resp(Resp::Caret(Err("x".into())));
        round_resp(Resp::Rich(Ok(None)));
        round_resp(Resp::Rich(Ok(Some("e3 text \"a\"\nbold 0+1 \"a\"\n".into()))));
        round_resp(Resp::Rich(Err("x".into())));
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode_req(&[]).is_err());
        assert!(decode_req(&[99]).is_err());
        // Ping with trailing bytes.
        assert!(decode_req(&[0, 1]).is_err());
        // A string length far past the end must not allocate.
        assert!(decode_resp(&[8, 0xff, 0xff, 0xff, 0x7f]).is_err());
        let mut w = W::default();
        w.resp(&Resp::Acq(Ok(synthetic(3))));
        assert!(decode_resp(&w.0[..w.0.len() - 1]).is_err());
    }

    #[test]
    fn frames() {
        let mut buf = Vec::new();
        write_frame(&mut buf, |w| w.req(&Req::Synthetic { n: 5 })).unwrap();
        write_frame(&mut buf, |w| w.req(&Req::Ping)).unwrap();
        let mut rd = &buf[..];
        assert_eq!(decode_req(&read_frame(&mut rd).unwrap().unwrap()).unwrap(), Req::Synthetic { n: 5 });
        assert_eq!(decode_req(&read_frame(&mut rd).unwrap().unwrap()).unwrap(), Req::Ping);
        assert!(read_frame(&mut rd).unwrap().is_none());
        let mut cut = &buf[..3];
        assert!(read_frame(&mut cut).is_err());
    }

    #[test]
    fn synthetic_size() {
        let mut w = W::default();
        w.resp(&Resp::Acq(Ok(synthetic(2000))));
        // About 80 bytes a node.
        assert!(w.0.len() < 2000 * 120, "{}", w.0.len());
    }
}
