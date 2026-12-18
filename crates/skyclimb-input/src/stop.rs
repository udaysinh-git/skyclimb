//! The shared stop flag, the global stop hotkey and the Esc-twice detector.

use crate::chord::{KeySpec, Modifier, parse_chord};
use crate::sys::hotkey::{self, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
use crate::takeover::{Origin, RawKey, TakeoverMonitor};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const DEFAULT_STOP_CHORD: &str = "ctrl+alt+backspace";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "source", content = "detail", rename_all = "snake_case")]
pub enum StopSource {
    Hotkey(String),
    EscTwice,
    Programmatic,
    /// Another skyclimb engine in this logon session stopped.
    Session,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StopEvent {
    pub source: StopSource,
    /// Keys and buttons released by the stop.
    pub released: usize,
}

struct Inner {
    /// The whole stop state in one word: `generation << 1 | stopped`. One word means a resume and a
    /// new stop can never interleave into "resumed at the new generation".
    word: &'static AtomicU64,
    source: Mutex<Option<StopSource>>,
    subs: Mutex<Vec<Sender<StopEvent>>>,
}

/// A cloneable stop flag. Every send loop checks it between chunks, so a trip halts typing within
/// one chunk; the injector then releases everything it holds. It stays set until `reset`.
#[derive(Clone)]
pub struct StopSignal(Arc<Inner>);

impl Default for StopSignal {
    fn default() -> Self {
        Self::shared(Box::leak(Box::new(AtomicU64::new(0))))
    }
}

impl std::fmt::Debug for StopSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StopSignal").field("set", &self.is_set()).finish()
    }
}

/// The word a running operation that started at `generation` expects to see.
pub const fn running_word(generation: u64) -> u64 {
    generation << 1
}

impl StopSignal {
    pub fn new() -> Self {
        Self::default()
    }

    /// A signal kept in `cell`, which another process may map and read (the UI Automation worker
    /// checks it right before each mutating call).
    pub fn shared(cell: &'static AtomicU64) -> Self {
        Self(Arc::new(Inner {
            word: cell,
            source: Mutex::new(None),
            subs: Mutex::new(Vec::new()),
        }))
    }

    /// The cell holding the state word.
    pub fn cell(&self) -> &'static AtomicU64 {
        self.0.word
    }

    /// The raw state word (`generation << 1 | stopped`).
    pub fn word(&self) -> u64 {
        self.0.word.load(Ordering::SeqCst)
    }

    pub fn is_set(&self) -> bool {
        self.word() & 1 == 1
    }

    pub fn trip(&self, source: StopSource) {
        self.bump();
        self.notify(source, 0);
    }

    /// Sets the stop and moves to a new generation in one step.
    fn bump(&self) {
        let mut w = self.0.word.load(Ordering::SeqCst);
        loop {
            let next = (((w >> 1) + 1) << 1) | 1;
            match self.0.word.compare_exchange_weak(w, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return,
                Err(now) => w = now,
            }
        }
    }

    fn notify(&self, source: StopSource, released: usize) {
        *self.0.source.lock().unwrap_or_else(|p| p.into_inner()) = Some(source.clone());
        let ev = StopEvent { source, released };
        self.0
            .subs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|tx| tx.send(ev.clone()).is_ok());
    }

    /// Ends whatever runs now without an emergency stop: the generation moves on, so every operation
    /// bound to the old one fails its next check, and nothing needs a resume. When a stop is set it
    /// stays exactly as it is (it still needs its own resume). Returns the new generation, or None
    /// when stopped. Subscribers are not told: this is not a stop.
    pub fn cancel_running(&self) -> Option<u64> {
        let mut w = self.0.word.load(Ordering::SeqCst);
        loop {
            if w & 1 == 1 {
                return None;
            }
            let next = ((w >> 1) + 1) << 1;
            match self.0.word.compare_exchange_weak(w, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some(next >> 1),
                Err(now) => w = now,
            }
        }
    }

    /// Clears whatever stop is set (tests and tools that own the signal alone).
    pub fn reset(&self) {
        self.0.word.fetch_and(!1, Ordering::SeqCst);
        *self.0.source.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// Clears the stop only when it is the one from `generation`: a resume meant for an older stop
    /// does nothing once a newer one has come. Atomic: a stop that lands at the same moment wins.
    pub fn reset_if(&self, generation: u64) -> bool {
        let stopped = (generation << 1) | 1;
        let ok = self
            .0
            .word
            .compare_exchange(stopped, generation << 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        if ok {
            *self.0.source.lock().unwrap_or_else(|p| p.into_inner()) = None;
        }
        ok
    }

    /// How many times this signal has tripped. Anything bound to an older generation (an approval,
    /// a queued call) was issued before the latest stop.
    pub fn generation(&self) -> u64 {
        self.word() >> 1
    }

    /// Work that captured `generation` at its start may go on: no stop is set and none has come since,
    /// so a stop followed by a resume never revives it.
    pub fn current(&self, generation: u64) -> bool {
        self.word() == running_word(generation)
    }

    pub fn source(&self) -> Option<StopSource> {
        self.0.source.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn subscribe(&self) -> Receiver<StopEvent> {
        let (tx, rx) = channel();
        self.0.subs.lock().unwrap_or_else(|p| p.into_inner()).push(tx);
        rx
    }

    /// Trip, then release everything the live backend holds. Used by the hotkey and Esc threads.
    pub fn trip_and_release(&self, source: StopSource) {
        // Set the stop first so no send loop starts another chunk, then release.
        self.bump();
        let released = crate::emergency_release();
        self.notify(source, released);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HotkeyError {
    /// RegisterHotKey failed because another program already owns this chord.
    AlreadyTaken {
        chord: String,
    },
    Invalid {
        chord: String,
        message: String,
    },
    Failed {
        chord: String,
        message: String,
    },
}

impl std::fmt::Display for HotkeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HotkeyError::AlreadyTaken { chord } => write!(
                f,
                "stop hotkey {chord} is already registered by another program; pick another chord"
            ),
            HotkeyError::Invalid { chord, message } => write!(f, "stop hotkey {chord} is not valid: {message}"),
            HotkeyError::Failed { chord, message } => write!(f, "could not register stop hotkey {chord}: {message}"),
        }
    }
}

/// Modifier bits and virtual key for RegisterHotKey.
pub fn hotkey_parts(chord: &str) -> Result<(u32, u32), String> {
    let c = parse_chord(chord)?;
    let vk = match c.key {
        KeySpec::Vk(vk) => vk as u32,
        KeySpec::Char(ch) => {
            let mut buf = [0u16; 2];
            if ch.encode_utf16(&mut buf).len() != 1 {
                return Err(format!("{ch:?} has no key"));
            }
            crate::sys::vk_key_scan(buf[0], crate::sys::foreground_layout())
                .ok_or_else(|| format!("{ch:?} has no key on this layout"))?
                .0 as u32
        }
    };
    let mut mods = 0;
    for m in &c.mods {
        mods |= match m {
            Modifier::Ctrl => MOD_CONTROL,
            Modifier::Alt => MOD_ALT,
            Modifier::Shift => MOD_SHIFT,
            Modifier::Win => MOD_WIN,
        };
    }
    if mods == 0 {
        return Err("a stop hotkey needs at least one modifier so it cannot fire while typing".into());
    }
    Ok((mods, vk))
}

/// A system-wide stop chord registered with RegisterHotKey on its own thread. Pressing it trips
/// the stop signal, releases held keys and buttons, and sends a `StopEvent` on `events()`. The
/// chord is consumed by Windows, so the foreground app does not see it. Dropping unregisters.
pub struct StopHotkey {
    chords: Vec<String>,
    events: Receiver<StopEvent>,
    _thread: hotkey::HotkeyThread,
}

impl StopHotkey {
    pub fn register(chord: &str, stop: StopSignal) -> Result<StopHotkey, HotkeyError> {
        Self::register_many(&[chord], stop)
    }

    /// Register the primary chord and an optional second one.
    pub fn register_with(primary: &str, secondary: Option<&str>, stop: StopSignal) -> Result<StopHotkey, HotkeyError> {
        let mut v = vec![primary];
        v.extend(secondary);
        Self::register_many(&v, stop)
    }

    fn register_many(chords: &[&str], stop: StopSignal) -> Result<StopHotkey, HotkeyError> {
        let mut keys = Vec::new();
        let mut names = Vec::new();
        for c in chords {
            let parts = hotkey_parts(c).map_err(|message| HotkeyError::Invalid {
                chord: c.to_string(),
                message,
            })?;
            keys.push(parts);
            names.push(parse_chord(c).map(|p| p.canonical()).unwrap_or_else(|_| c.to_string()));
        }
        let (tx, rx) = channel();
        let names2 = names.clone();
        let thread = hotkey::spawn(
            keys,
            Box::new(move |i| {
                let chord = names2.get(i).cloned().unwrap_or_default();
                stop.trip_and_release(StopSource::Hotkey(chord.clone()));
                let _ = tx.send(StopEvent {
                    source: StopSource::Hotkey(chord),
                    released: 0,
                });
            }),
        )
        .map_err(|(i, taken, message)| {
            let chord = names.get(i).cloned().unwrap_or_default();
            if taken {
                HotkeyError::AlreadyTaken { chord }
            } else {
                HotkeyError::Failed { chord, message }
            }
        })?;
        Ok(StopHotkey {
            chords: names,
            events: rx,
            _thread: thread,
        })
    }

    pub fn chords(&self) -> &[String] {
        &self.chords
    }

    pub fn events(&self) -> &Receiver<StopEvent> {
        &self.events
    }
}

/// Two presses of Esc on a real keyboard within the window. Injected Esc (ours or anyone's) and
/// auto-repeat do not count.
#[derive(Debug)]
pub struct EscTwice {
    window: Duration,
    last_press: Option<Instant>,
    down: bool,
}

impl EscTwice {
    pub fn new(window: Duration) -> Self {
        EscTwice {
            window,
            last_press: None,
            down: false,
        }
    }

    /// Feed one key transition; true when this is the second press inside the window.
    pub fn feed(&mut self, k: &RawKey) -> bool {
        if k.vk != 0x1B || k.origin != Origin::Device {
            return false;
        }
        if !k.down {
            self.down = false;
            return false;
        }
        if self.down {
            return false; // auto-repeat
        }
        self.down = true;
        match self.last_press {
            Some(t) if k.at.saturating_duration_since(t) <= self.window => {
                self.last_press = None;
                true
            }
            _ => {
                self.last_press = Some(k.at);
                false
            }
        }
    }
}

/// Runs [`EscTwice`] on a takeover monitor's raw keyboard stream and trips the stop signal. The
/// Esc key still reaches the foreground app (raw input only observes).
pub struct EscTwiceDetector {
    events: Receiver<StopEvent>,
    quit: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl EscTwiceDetector {
    pub fn start(monitor: &TakeoverMonitor, stop: StopSignal, window: Duration) -> EscTwiceDetector {
        let keys = monitor.subscribe_keys();
        let (tx, rx) = channel();
        let quit = Arc::new(AtomicBool::new(false));
        let q = quit.clone();
        let join = std::thread::Builder::new()
            .name("skyclimb-esc-twice".into())
            .spawn(move || {
                let mut d = EscTwice::new(window);
                while !q.load(Ordering::SeqCst) {
                    match keys.recv_timeout(Duration::from_millis(100)) {
                        Ok(k) => {
                            if d.feed(&k) {
                                stop.trip_and_release(StopSource::EscTwice);
                                let _ = tx.send(StopEvent {
                                    source: StopSource::EscTwice,
                                    released: 0,
                                });
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .ok();
        EscTwiceDetector { events: rx, quit, join }
    }

    pub fn events(&self) -> &Receiver<StopEvent> {
        &self.events
    }
}

impl Drop for EscTwiceDetector {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(vk: u16, down: bool, origin: Origin, ms: u64, t0: Instant) -> RawKey {
        RawKey {
            vk,
            down,
            origin,
            at: t0 + Duration::from_millis(ms),
        }
    }

    #[test]
    fn esc_twice_from_device_within_window() {
        let t = Instant::now();
        let mut d = EscTwice::new(Duration::from_secs(1));
        assert!(!d.feed(&key(0x1B, true, Origin::Device, 0, t)));
        assert!(!d.feed(&key(0x1B, false, Origin::Device, 50, t)));
        assert!(d.feed(&key(0x1B, true, Origin::Device, 600, t)));
    }

    #[test]
    fn esc_twice_ignores_repeat_injection_and_slow_presses() {
        let t = Instant::now();
        let mut d = EscTwice::new(Duration::from_secs(1));
        // Auto-repeat while held.
        assert!(!d.feed(&key(0x1B, true, Origin::Device, 0, t)));
        assert!(!d.feed(&key(0x1B, true, Origin::Device, 500, t)));
        assert!(!d.feed(&key(0x1B, false, Origin::Device, 600, t)));
        // Too slow.
        assert!(!d.feed(&key(0x1B, true, Origin::Device, 1700, t)));
        assert!(!d.feed(&key(0x1B, false, Origin::Device, 1750, t)));
        // Injected Esc does not count, ours or foreign.
        assert!(!d.feed(&key(0x1B, true, Origin::Ours, 1800, t)));
        assert!(!d.feed(&key(0x1B, true, Origin::OtherInjected, 1900, t)));
        // Another key between presses does not reset it, but the real second press triggers.
        assert!(!d.feed(&key(0x41, true, Origin::Device, 2000, t)));
        assert!(d.feed(&key(0x1B, true, Origin::Device, 2100, t)));
    }

    #[test]
    fn stop_signal_notifies_and_resets() {
        let s = StopSignal::new();
        let rx = s.subscribe();
        assert!(!s.is_set());
        s.clone().trip(StopSource::Programmatic);
        assert!(s.is_set());
        assert_eq!(rx.try_recv().unwrap().source, StopSource::Programmatic);
        assert_eq!(s.generation(), 1);
        s.reset();
        assert!(!s.is_set());
        assert_eq!(s.source(), None);
        s.trip(StopSource::Programmatic);
        assert_eq!(s.generation(), 2);
        // A resume carrying an older stop's generation does nothing.
        assert!(!s.reset_if(1));
        assert!(s.is_set());
        assert!(s.reset_if(2));
        assert!(!s.is_set());
        assert!(!s.reset_if(2), "not stopped any more");
        assert!(s.current(2) && !s.current(1));
        // A task cancel ends work bound to generation 2 and needs no resume.
        assert_eq!(s.cancel_running(), Some(3));
        assert!(!s.current(2) && s.current(3) && !s.is_set());
        // It never clears or replaces a stop.
        s.trip(StopSource::Programmatic);
        assert_eq!(s.cancel_running(), None);
        assert!(s.is_set() && s.generation() == 4);
    }

    #[test]
    fn the_newest_stop_always_wins_over_a_resume() {
        // R3-3A: one thread stops over and over while another resumes whatever stop it last saw.
        // Whatever the interleaving, a resume may only clear the stop it named, so after both
        // finish the signal is set unless the very last stop was the one resumed.
        for _ in 0..20 {
            let s = StopSignal::new();
            let a = s.clone();
            let b = s.clone();
            let trips = std::thread::spawn(move || {
                for _ in 0..20_000 {
                    a.trip(StopSource::Programmatic);
                }
            });
            let resumes = std::thread::spawn(move || {
                let mut cleared = Vec::new();
                for _ in 0..40_000 {
                    let g = b.generation();
                    if b.reset_if(g) {
                        cleared.push(g);
                    }
                }
                cleared
            });
            trips.join().unwrap();
            let cleared = resumes.join().unwrap();
            let last = s.generation();
            assert_eq!(last, 20_000);
            assert_eq!(s.is_set(), !cleared.contains(&last), "the last stop stands unless it was resumed");
            // A resume never clears a stop newer than the one it named.
            assert!(cleared.windows(2).all(|w| w[0] < w[1]));
        }
    }

    #[test]
    fn hotkey_chords_need_a_modifier() {
        assert_eq!(hotkey_parts("ctrl+alt+backspace"), Ok((MOD_CONTROL | MOD_ALT, 0x08)));
        assert_eq!(hotkey_parts("ctrl+shift+f12"), Ok((MOD_CONTROL | MOD_SHIFT, 0x7B)));
        assert!(hotkey_parts("f12").is_err());
        assert!(hotkey_parts("ctrl+nosuch").is_err());
    }
}
