//! Telling real user input apart from ours, without low-level hooks.
//!
//! What this can and cannot distinguish:
//! - Raw Input reports a device handle for events from a real keyboard, mouse, touchpad or
//!   digitizer, and a null handle for events injected with SendInput (by anyone). Our events also
//!   carry [`crate::signature`] in their extra info, which raw input passes through. So the monitor
//!   separates three origins: a real device, our own injection, and some other injector
//!   (on-screen keyboard, voice typing, remote tools, AutoHotkey).
//! - Where an injected event arrives without our signature, the monitor matches it against a
//!   short log of what this process sent in the last 250 ms before calling it foreign.
//! - `GetLastInputInfo` counts every input including ours, so it is only exposed as
//!   [`system_idle_ms`] for information.
//! - `LLKHF_INJECTED` would need a low-level hook, which this crate avoids on purpose (hooks add
//!   latency to every key on the system and are killed by Windows when slow).
//! - Not visible: input that never reaches raw input on this desktop (the secure desktop, other
//!   sessions), precision touchpad gestures that Windows consumes, and touch or pen when the
//!   digitizer does not expose a HID usage this monitor registers for.
//! - Remote Desktop input arrives from virtual devices with handles, so it counts as the user,
//!   which is what you want.

use crate::event::{InputEvent, is_skyclimb_signature, kf};
use crate::mouse::MouseEnv;
use crate::sys;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Keyboard,
    MouseMove,
    MouseButton,
    MouseWheel,
    Touch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// A physical (or remote desktop virtual) device.
    Device,
    /// Injected by skyclimb.
    Ours,
    /// Injected by some other program.
    OtherInjected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserInput {
    pub kind: ActivityKind,
    pub at: Instant,
}

impl UserInput {
    pub fn ago(&self) -> Duration {
        self.at.elapsed()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TakeoverEvent {
    UserActive {
        kind: ActivityKind,
        origin: Origin,
        ms_since_start: u64,
    },
}

/// One key transition from the raw keyboard stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawKey {
    pub vk: u16,
    pub down: bool,
    pub origin: Origin,
    pub at: Instant,
}

#[derive(Clone, Debug, Serialize)]
pub struct TakeoverConfig {
    /// Net pointer movement that counts as the user taking over...
    pub move_px: f64,
    /// ...within this window.
    pub move_window_ms: u64,
    /// Count input injected by other programs (on-screen keyboard, voice typing) as the user.
    pub count_other_injected: bool,
    pub keyboard: bool,
    pub buttons: bool,
    pub wheel: bool,
    pub touch: bool,
}

impl Default for TakeoverConfig {
    fn default() -> Self {
        TakeoverConfig {
            move_px: 12.0,
            move_window_ms: 150,
            count_other_injected: true,
            keyboard: true,
            buttons: true,
            wheel: true,
            touch: true,
        }
    }
}

/// Raw input sample as the sys layer reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawSample {
    Key {
        vk: u16,
        make: u16,
        flags: u16,
        device: bool,
        extra: u32,
    },
    Mouse {
        flags: u16,
        buttons: u16,
        dx: i32,
        dy: i32,
        device: bool,
        extra: u32,
    },
    Hid {
        device: bool,
    },
}

// ---------------------------------------------------------------------------------------------
// Send log: what this process injected recently, for events whose extra info got lost.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sent {
    Key(u16),
    Packet,
    Mouse,
}

static SEND_LOG: Mutex<VecDeque<(Instant, Sent)>> = Mutex::new(VecDeque::new());
const SEND_LOG_WINDOW: Duration = Duration::from_millis(250);

pub(crate) fn note_sent(events: &[InputEvent]) {
    let now = Instant::now();
    let mut log = SEND_LOG.lock().unwrap_or_else(|p| p.into_inner());
    for e in events {
        log.push_back((
            now,
            match *e {
                InputEvent::Keyboard { flags, .. } if flags & kf::UNICODE != 0 => Sent::Packet,
                InputEvent::Keyboard { vk, .. } => Sent::Key(vk),
                InputEvent::Mouse { .. } => Sent::Mouse,
            },
        ));
    }
    while log.len() > 4096 || log.front().is_some_and(|(t, _)| now.duration_since(*t) > SEND_LOG_WINDOW) {
        log.pop_front();
    }
}

fn consume_sent(what: Sent, now: Instant) -> bool {
    let mut log = SEND_LOG.lock().unwrap_or_else(|p| p.into_inner());
    let generic = |s: Sent| match s {
        Sent::Key(0xA0 | 0xA1) => Sent::Key(0x10),
        Sent::Key(0xA2 | 0xA3) => Sent::Key(0x11),
        Sent::Key(0xA4 | 0xA5) => Sent::Key(0x12),
        s => s,
    };
    if let Some(i) = log
        .iter()
        .position(|(t, s)| now.saturating_duration_since(*t) <= SEND_LOG_WINDOW && generic(*s) == generic(what))
    {
        log.remove(i);
        return true;
    }
    false
}

// ---------------------------------------------------------------------------------------------
// Classification (pure apart from the send log)

pub fn classify(device: bool, extra: u32, in_send_log: impl FnOnce() -> bool) -> Origin {
    if is_skyclimb_signature(extra) {
        Origin::Ours
    } else if device {
        Origin::Device
    } else if in_send_log() {
        Origin::Ours
    } else {
        Origin::OtherInjected
    }
}

/// Net movement over a sliding window.
#[derive(Debug)]
pub struct MoveTracker {
    window: Duration,
    threshold: f64,
    samples: VecDeque<(Instant, f64, f64)>,
}

impl MoveTracker {
    pub fn new(threshold_px: f64, window: Duration) -> Self {
        MoveTracker {
            window,
            threshold: threshold_px,
            samples: VecDeque::new(),
        }
    }

    /// Add a movement; true when the net movement inside the window exceeds the threshold.
    pub fn push(&mut self, at: Instant, dx: f64, dy: f64) -> bool {
        self.samples.push_back((at, dx, dy));
        while self
            .samples
            .front()
            .is_some_and(|(t, _, _)| at.saturating_duration_since(*t) > self.window)
        {
            self.samples.pop_front();
        }
        let (sx, sy) = self.samples.iter().fold((0.0, 0.0), |(x, y), (_, dx, dy)| (x + dx, y + dy));
        if (sx * sx + sy * sy).sqrt() > self.threshold {
            self.samples.clear();
            return true;
        }
        false
    }
}

const RI_MOUSE_DOWNS: u16 = 0x0001 | 0x0004 | 0x0010 | 0x0040 | 0x0100;
const RI_MOUSE_WHEELS: u16 = 0x0400 | 0x0800;
const MOUSE_MOVE_ABSOLUTE: u16 = 0x1;
const MOUSE_VIRTUAL_DESKTOP: u16 = 0x2;
const RI_KEY_BREAK: u16 = 0x1;

/// Turns raw samples into origins, activity and key transitions.
pub struct Classifier {
    cfg: TakeoverConfig,
    moves: MoveTracker,
    last_abs: Option<(f64, f64)>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Classified {
    pub origin: Option<Origin>,
    pub activity: Option<ActivityKind>,
    pub key: Option<(u16, bool)>,
}

impl Classifier {
    pub fn new(cfg: TakeoverConfig) -> Self {
        let moves = MoveTracker::new(cfg.move_px, Duration::from_millis(cfg.move_window_ms));
        Classifier {
            cfg,
            moves,
            last_abs: None,
        }
    }

    fn counts(&self, origin: Origin) -> bool {
        origin == Origin::Device || (origin == Origin::OtherInjected && self.cfg.count_other_injected)
    }

    pub fn feed(
        &mut self,
        s: RawSample,
        now: Instant,
        env: impl FnOnce() -> MouseEnv,
        in_send_log: impl FnOnce(Sent2) -> bool,
    ) -> Classified {
        match s {
            RawSample::Key {
                vk, flags, device, extra, ..
            } => {
                let origin = classify(device, extra, || {
                    in_send_log(if vk == 0xE7 { Sent2::Packet } else { Sent2::Key(vk) })
                });
                let down = flags & RI_KEY_BREAK == 0;
                // Key releases are not new activity; auto-repeat downs are (the user is holding a key).
                let activity = (self.cfg.keyboard && down && self.counts(origin)).then_some(ActivityKind::Keyboard);
                Classified {
                    origin: Some(origin),
                    activity,
                    key: Some((vk, down)),
                }
            }
            RawSample::Mouse {
                flags,
                buttons,
                dx,
                dy,
                device,
                extra,
            } => {
                let origin = classify(device, extra, || in_send_log(Sent2::Mouse));
                let mut activity = None;
                if self.counts(origin) {
                    if self.cfg.buttons && buttons & RI_MOUSE_DOWNS != 0 {
                        activity = Some(ActivityKind::MouseButton);
                    } else if self.cfg.wheel && buttons & RI_MOUSE_WHEELS != 0 {
                        activity = Some(ActivityKind::MouseWheel);
                    }
                    let (mx, my) = if flags & MOUSE_MOVE_ABSOLUTE != 0 {
                        let e = env();
                        let (w, h, l, t) = if flags & MOUSE_VIRTUAL_DESKTOP != 0 {
                            (e.width as f64, e.height as f64, e.left as f64, e.top as f64)
                        } else {
                            (e.width as f64, e.height as f64, 0.0, 0.0)
                        };
                        let p = (l + dx as f64 * w / 65535.0, t + dy as f64 * h / 65535.0);
                        let d = self.last_abs.map(|(x, y)| (p.0 - x, p.1 - y)).unwrap_or((0.0, 0.0));
                        self.last_abs = Some(p);
                        d
                    } else {
                        (dx as f64, dy as f64)
                    };
                    if (mx != 0.0 || my != 0.0) && self.moves.push(now, mx, my) && activity.is_none() {
                        activity = Some(ActivityKind::MouseMove);
                    }
                }
                Classified {
                    origin: Some(origin),
                    activity,
                    key: None,
                }
            }
            RawSample::Hid { device } => {
                let origin = if device { Origin::Device } else { Origin::OtherInjected };
                let activity = (self.cfg.touch && self.counts(origin)).then_some(ActivityKind::Touch);
                Classified {
                    origin: Some(origin),
                    activity,
                    key: None,
                }
            }
        }
    }
}

/// What a raw event could correspond to in our send log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent2 {
    Key(u16),
    Packet,
    Mouse,
}

fn in_live_send_log(s: Sent2) -> bool {
    let now = Instant::now();
    consume_sent(
        match s {
            Sent2::Key(vk) => Sent::Key(vk),
            Sent2::Packet => Sent::Packet,
            Sent2::Mouse => Sent::Mouse,
        },
        now,
    )
}

// ---------------------------------------------------------------------------------------------
// Monitor

#[derive(Debug, Default, Serialize, Clone, Copy)]
pub struct MonitorStats {
    pub device_events: u64,
    pub our_events: u64,
    pub other_injected_events: u64,
    pub user_active_events: u64,
}

#[derive(Default)]
struct Shared {
    last: Mutex<Option<UserInput>>,
    subs: Mutex<Vec<Sender<TakeoverEvent>>>,
    key_subs: Mutex<Vec<Sender<RawKey>>>,
    device: AtomicU64,
    ours: AtomicU64,
    other: AtomicU64,
    active: AtomicU64,
}

/// A cheap handle the injector uses to ask "when did the user last do something?".
#[derive(Clone)]
pub struct ActivityHandle(Arc<Shared>);

impl ActivityHandle {
    pub fn last_user_input(&self) -> Option<UserInput> {
        *self.0.last.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Watches raw input on a hidden window and reports real user activity.
pub struct TakeoverMonitor {
    shared: Arc<Shared>,
    started: Instant,
    _thread: sys::raw::RawThread,
}

impl TakeoverMonitor {
    pub fn start(cfg: TakeoverConfig) -> Result<TakeoverMonitor, String> {
        let shared = Arc::new(Shared::default());
        let started = Instant::now();
        let mut classifier = Classifier::new(cfg);
        let s = shared.clone();
        let thread = sys::raw::spawn(Box::new(move |sample| {
            let now = Instant::now();
            let c = classifier.feed(sample, now, sys::mouse_env, in_live_send_log);
            match c.origin {
                Some(Origin::Device) => s.device.fetch_add(1, Ordering::Relaxed),
                Some(Origin::Ours) => s.ours.fetch_add(1, Ordering::Relaxed),
                Some(Origin::OtherInjected) => s.other.fetch_add(1, Ordering::Relaxed),
                None => 0,
            };
            if let (Some((vk, down)), Some(origin)) = (c.key, c.origin) {
                let k = RawKey { vk, down, origin, at: now };
                s.key_subs.lock().unwrap_or_else(|p| p.into_inner()).retain(|tx| tx.send(k).is_ok());
            }
            if let (Some(kind), Some(origin)) = (c.activity, c.origin) {
                s.active.fetch_add(1, Ordering::Relaxed);
                *s.last.lock().unwrap_or_else(|p| p.into_inner()) = Some(UserInput { kind, at: now });
                let ev = TakeoverEvent::UserActive {
                    kind,
                    origin,
                    ms_since_start: now.duration_since(started).as_millis() as u64,
                };
                s.subs.lock().unwrap_or_else(|p| p.into_inner()).retain(|tx| tx.send(ev).is_ok());
            }
        }))?;
        Ok(TakeoverMonitor {
            shared,
            started,
            _thread: thread,
        })
    }

    pub fn last_user_input(&self) -> Option<UserInput> {
        *self.shared.last.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A channel of `UserActive` events.
    pub fn subscribe(&self) -> Receiver<TakeoverEvent> {
        let (tx, rx) = channel();
        self.shared.subs.lock().unwrap_or_else(|p| p.into_inner()).push(tx);
        rx
    }

    /// Every key transition seen by raw input, with its origin. The keys are not swallowed.
    pub fn subscribe_keys(&self) -> Receiver<RawKey> {
        let (tx, rx) = channel();
        self.shared.key_subs.lock().unwrap_or_else(|p| p.into_inner()).push(tx);
        rx
    }

    pub fn activity(&self) -> ActivityHandle {
        ActivityHandle(self.shared.clone())
    }

    pub fn stats(&self) -> MonitorStats {
        MonitorStats {
            device_events: self.shared.device.load(Ordering::Relaxed),
            our_events: self.shared.ours.load(Ordering::Relaxed),
            other_injected_events: self.shared.other.load(Ordering::Relaxed),
            user_active_events: self.shared.active.load(Ordering::Relaxed),
        }
    }

    pub fn started(&self) -> Instant {
        self.started
    }
}

/// Milliseconds since any input at all, injected or not (GetLastInputInfo). Informational only.
pub fn system_idle_ms() -> Option<u32> {
    sys::system_idle_ms()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{mf, signature};

    fn env() -> MouseEnv {
        MouseEnv {
            left: 0,
            top: 0,
            width: 1000,
            height: 1000,
            swapped: false,
        }
    }

    #[test]
    fn origins() {
        assert_eq!(classify(false, signature() as u32, || false), Origin::Ours);
        assert_eq!(classify(true, 0, || true), Origin::Device);
        assert_eq!(classify(false, 0, || true), Origin::Ours);
        assert_eq!(classify(false, 0x1234, || false), Origin::OtherInjected);
    }

    #[test]
    fn our_events_never_count_as_activity() {
        let mut c = Classifier::new(TakeoverConfig::default());
        let now = Instant::now();
        let ours = signature() as u32;
        let r = c.feed(
            RawSample::Key {
                vk: 0x41,
                make: 0x1E,
                flags: 0,
                device: false,
                extra: ours,
            },
            now,
            env,
            |_| false,
        );
        assert_eq!(r.origin, Some(Origin::Ours));
        assert_eq!(r.activity, None);
        let r = c.feed(
            RawSample::Mouse {
                flags: 0,
                buttons: 1,
                dx: 500,
                dy: 0,
                device: false,
                extra: ours,
            },
            now,
            env,
            |_| false,
        );
        assert_eq!(r.activity, None);
        // Lost signature, but we sent a packet a moment ago.
        let r = c.feed(
            RawSample::Key {
                vk: 0xE7,
                make: 0,
                flags: 0,
                device: false,
                extra: 0,
            },
            now,
            env,
            |s| s == Sent2::Packet,
        );
        assert_eq!((r.origin, r.activity), (Some(Origin::Ours), None));
    }

    #[test]
    fn real_keys_and_buttons_count() {
        let mut c = Classifier::new(TakeoverConfig::default());
        let now = Instant::now();
        let r = c.feed(
            RawSample::Key {
                vk: 0x41,
                make: 0x1E,
                flags: 0,
                device: true,
                extra: 0,
            },
            now,
            env,
            |_| false,
        );
        assert_eq!(r.activity, Some(ActivityKind::Keyboard));
        assert_eq!(r.key, Some((0x41, true)));
        let r = c.feed(
            RawSample::Key {
                vk: 0x41,
                make: 0x1E,
                flags: 1,
                device: true,
                extra: 0,
            },
            now,
            env,
            |_| false,
        );
        assert_eq!(r.key, Some((0x41, false)));
        let r = c.feed(
            RawSample::Mouse {
                flags: 0,
                buttons: 0x4,
                dx: 0,
                dy: 0,
                device: true,
                extra: 0,
            },
            now,
            env,
            |_| false,
        );
        assert_eq!(r.activity, Some(ActivityKind::MouseButton));
        let r = c.feed(
            RawSample::Mouse {
                flags: 0,
                buttons: 0x400,
                dx: 0,
                dy: 0,
                device: true,
                extra: 0,
            },
            now,
            env,
            |_| false,
        );
        assert_eq!(r.activity, Some(ActivityKind::MouseWheel));
        // Button releases alone are not activity.
        let r = c.feed(
            RawSample::Mouse {
                flags: 0,
                buttons: 0x2,
                dx: 0,
                dy: 0,
                device: true,
                extra: 0,
            },
            now,
            env,
            |_| false,
        );
        assert_eq!(r.activity, None);
    }

    #[test]
    fn small_nudges_do_not_count_but_real_moves_do() {
        let mut c = Classifier::new(TakeoverConfig::default());
        let t = Instant::now();
        let mv = |c: &mut Classifier, at: Instant, dx: i32, dy: i32| {
            c.feed(
                RawSample::Mouse {
                    flags: 0,
                    buttons: 0,
                    dx,
                    dy,
                    device: true,
                    extra: 0,
                },
                at,
                env,
                |_| false,
            )
            .activity
        };
        // A 3 px jitter back and forth never adds up.
        for i in 0..20 {
            assert_eq!(
                mv(&mut c, t + Duration::from_millis(i * 5), if i % 2 == 0 { 3 } else { -3 }, 0),
                None
            );
        }
        // 10 px spread over a second is slow drift, not a takeover.
        let t2 = t + Duration::from_secs(2);
        for i in 0..10 {
            assert_eq!(mv(&mut c, t2 + Duration::from_millis(i * 200), 1, 0), None);
        }
        // 15 px within 50 ms is.
        let t3 = t + Duration::from_secs(5);
        assert_eq!(mv(&mut c, t3, 5, 0), None);
        assert_eq!(mv(&mut c, t3 + Duration::from_millis(20), 5, 0), None);
        assert_eq!(mv(&mut c, t3 + Duration::from_millis(40), 5, 3), Some(ActivityKind::MouseMove));
    }

    #[test]
    fn absolute_devices_use_screen_pixels() {
        let mut c = Classifier::new(TakeoverConfig::default());
        let t = Instant::now();
        let abs = |c: &mut Classifier, x: i32| {
            c.feed(
                RawSample::Mouse {
                    flags: 1,
                    buttons: 0,
                    dx: x,
                    dy: 0,
                    device: true,
                    extra: 0,
                },
                t,
                env,
                |_| false,
            )
            .activity
        };
        assert_eq!(abs(&mut c, 0), None);
        assert_eq!(abs(&mut c, 400), None); // about 6 px
        assert_eq!(abs(&mut c, 1400), Some(ActivityKind::MouseMove)); // about 15 px more
    }

    #[test]
    fn other_injectors_are_configurable() {
        let cfg = TakeoverConfig {
            count_other_injected: false,
            ..Default::default()
        };
        let mut c = Classifier::new(cfg);
        let r = c.feed(
            RawSample::Key {
                vk: 0x41,
                make: 0,
                flags: 0,
                device: false,
                extra: 7,
            },
            Instant::now(),
            env,
            |_| false,
        );
        assert_eq!((r.origin, r.activity), (Some(Origin::OtherInjected), None));
        let mut c = Classifier::new(TakeoverConfig::default());
        let r = c.feed(
            RawSample::Key {
                vk: 0x41,
                make: 0,
                flags: 0,
                device: false,
                extra: 7,
            },
            Instant::now(),
            env,
            |_| false,
        );
        assert_eq!(r.activity, Some(ActivityKind::Keyboard));
    }

    #[test]
    fn send_log_matches_once() {
        note_sent(&[InputEvent::key(0xA2, 0x1D, false, false), InputEvent::mouse(0, 0, 0, mf::MOVE)]);
        let now = Instant::now();
        assert!(consume_sent(Sent::Key(0x11), now));
        assert!(!consume_sent(Sent::Key(0x11), now));
        assert!(consume_sent(Sent::Mouse, now));
    }
}
