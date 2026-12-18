//! Stop and takeover: the safety base shared by every part of `serve`.
//!
//! One process-wide [`StopSignal`] is checked by the batch executor between steps and while it polls,
//! right before every UIA dispatch (inside the UIA job), and by the injector before every chunk. It is
//! tripped by the stop hotkey (ctrl+alt+backspace by default), by Esc pressed twice on the real
//! keyboard, and by a `stop` message on the control pipe. A trip releases held keys and buttons (the
//! input crate does that on the hotkey thread), clears every annotation, parks the pointer and revokes
//! every approval. The stop then stays: the call that was running returns `STOPPED by user`, and so
//! does every later call, until the user resumes. Resuming is something only the user does: an
//! explicit "resume" or "continue" in the voice pop-up (which sends `resume` on the paired control
//! pipe), or ctrl+alt+r on a real keyboard (seen by the raw input monitor; an injected press does
//! nothing). A new request or a correction never resumes. Each stop bumps the signal's generation,
//! so a call queued before the stop does not run after a resume either. A correction uses
//! `cancel-task`, which bumps the generation without the stop bit: the running call ends, nothing
//! stays stopped, and an emergency stop is left as it is.
//!
//! A [`TakeoverMonitor`] watches raw input. At the stricter approval levels, while the user is
//! active, injection refuses (the input crate's guard) and UIA steps that change state wait for a
//! quiet period first; a call during which the user was active says so and marks the window stale.
//! In bypass (the default) the user's activity is no refusal: a step waits a moment only while the
//! user holds a mouse button, then goes ahead. A single Esc on the real keyboard (not swallowed)
//! clears annotations.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use skyclimb_input::{EscTwiceDetector, Origin, StopHotkey, StopSignal, StopSource, TakeoverConfig, TakeoverMonitor, UserInput};
use skyclimb_overlay::{Clear, Overlay};

pub const DEFAULT_STOP_CHORD: &str = "ctrl+alt+backspace";
/// Esc twice within this window stops.
const ESC_TWICE: Duration = Duration::from_millis(600);
/// Group name of the approval prompt: a single Esc does not clear it.
pub const PROMPT_GROUP: &str = "approval";

/// The overlay, once something has started it (pointer, marks or a prompt).
pub type OvSlot = Arc<Mutex<Option<Overlay>>>;

#[derive(Debug, Clone)]
pub struct Settings {
    pub stop_chord: String,
    /// Quiet period a UIA step waits for after real user input before it acts.
    pub quiet: Duration,
    /// Longest a step waits for the user to go quiet before it gives up with "the user took over".
    pub quiet_max: Duration,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            stop_chord: DEFAULT_STOP_CHORD.into(),
            quiet: Duration::from_millis(600),
            quiet_max: Duration::from_millis(3000),
        }
    }
}

/// The device chord that resumes after a stop.
pub const RESUME_CHORD: &str = "ctrl+alt+r";

/// Last time a real (device) Y or N went down while real Ctrl and Alt were held. Milliseconds since `t0`.
#[derive(Default)]
pub struct DeviceKeys {
    t0: Option<Instant>,
    y: AtomicU64,
    n: AtomicU64,
}

impl DeviceKeys {
    fn stamp(&self, at: Instant) -> u64 {
        self.t0.map_or(0, |t0| at.saturating_duration_since(t0).as_millis() as u64 + 1)
    }
    fn slot(&self, vk: u16) -> Option<&AtomicU64> {
        match vk {
            0x59 => Some(&self.y),
            0x4E => Some(&self.n),
            _ => None,
        }
    }
    /// Records a real ctrl+alt+`vk` press.
    pub fn press(&self, vk: u16, at: Instant) {
        if let Some(s) = self.slot(vk) {
            s.store(self.stamp(at), Ordering::SeqCst);
        }
    }
    /// A real ctrl+alt+`vk` (Y or N) within `within` and not before `after`. Consumed: one key press
    /// answers one request.
    pub fn take(&self, vk: u16, within: Duration, after: Instant) -> bool {
        let (Some(t0), Some(slot)) = (self.t0, self.slot(vk)) else {
            return false;
        };
        let v = slot.load(Ordering::SeqCst);
        if v == 0 {
            return false;
        }
        let at = t0 + Duration::from_millis(v - 1);
        if at.elapsed() > within || at + Duration::from_millis(1) < after {
            return false;
        }
        slot.compare_exchange(v, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok()
    }
}

/// Which modifiers are down on the real keyboard, from the raw key stream.
#[derive(Default)]
struct Mods {
    ctrl: [bool; 2],
    alt: [bool; 2],
}

impl Mods {
    fn update(&mut self, vk: u16, down: bool) {
        match vk {
            0x11 | 0xA2 => self.ctrl[0] = down,
            0xA3 => self.ctrl[1] = down,
            0x12 | 0xA4 => self.alt[0] = down,
            0xA5 => self.alt[1] = down,
            _ => {}
        }
    }
    fn ctrl_alt(&self) -> bool {
        self.ctrl.iter().any(|b| *b) && self.alt.iter().any(|b| *b)
    }
}

pub struct Safety {
    pub stop: StopSignal,
    pub settings: Settings,
    /// Why the stop hotkey is not active, if it is not.
    pub hotkey_error: Option<String>,
    pub monitor: Option<TakeoverMonitor>,
    pub monitor_error: Option<String>,
    pub device_keys: Arc<DeviceKeys>,
    /// Single presses of Esc on the real keyboard so far (a guide pauses on one).
    pub esc: Arc<AtomicU64>,
    _hotkey: Option<StopHotkey>,
    _esc: Option<EscTwiceDetector>,
}

/// The refusal every call gets while `stop` stands.
pub fn refusal(stop: &StopSignal) -> String {
    format!(
        "STOPPED by user ({}): nothing runs until the user resumes (says resume or continue in the voice pop-up, or presses {RESUME_CHORD}). Do not retry.",
        source_name(&stop.source())
    )
}

/// `--stop-key off` (or none): this server registers no stop chord.
pub fn stop_key_off(chord: &str) -> bool {
    matches!(chord.trim().to_ascii_lowercase().as_str(), "off" | "none" | "")
}

fn source_name(s: &Option<StopSource>) -> String {
    match s {
        Some(StopSource::Hotkey(c)) => format!("hotkey {c}"),
        Some(StopSource::EscTwice) => "Esc twice".into(),
        Some(StopSource::Programmatic) => "control message".into(),
        Some(StopSource::Session) => "a stop in another skyclimb engine".into(),
        None => "stop".into(),
    }
}

impl Safety {
    /// Starts the hotkey, the raw input monitor and the watcher threads. Nothing here fails the server:
    /// what cannot start is reported (stderr and the server instructions stay honest about it).
    pub fn start(settings: Settings, ov: OvSlot) -> Safety {
        // The stop word lives where the UIA worker can read it right before each mutating call.
        let stop = StopSignal::shared(crate::stopcell::create());
        let (hotkey, hotkey_error) = if stop_key_off(&settings.stop_chord) {
            // Someone else owns the chord (the voice pop-up, which sends `stop` on the pipe).
            (None, None)
        } else {
            let parts = skyclimb_input::stop::hotkey_parts(&settings.stop_chord).ok();
            match StopHotkey::register(&settings.stop_chord, stop.clone()) {
                Ok(h) => {
                    if let Some((m, vk)) = parts {
                        crate::sys::win32::claim_hotkey(m, vk);
                    }
                    (Some(h), None)
                }
                Err(e) => {
                    let ours = parts.is_some_and(|(m, vk)| crate::sys::win32::hotkey_claimed(m, vk));
                    let msg = if ours {
                        format!(
                            "stop hotkey {} is held by another skyclimb process (the voice pop-up or another server), which stops only its own server; pick another chord for this one with --stop-key or SKYCLIMB_STOP_KEY",
                            settings.stop_chord
                        )
                    } else {
                        e.to_string()
                    };
                    (None, Some(msg))
                }
            }
        };
        let (monitor, monitor_error) = match TakeoverMonitor::start(TakeoverConfig::default()) {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e)),
        };
        let esc = monitor.as_ref().map(|m| EscTwiceDetector::start(m, stop.clone(), ESC_TWICE));
        let device_keys = Arc::new(DeviceKeys {
            t0: Some(Instant::now()),
            ..Default::default()
        });
        let esc_count = Arc::new(AtomicU64::new(0));

        // On any stop: clear annotations, park the pointer, remember to report it.
        let rx = stop.subscribe();
        let ov1 = ov.clone();
        let _ = thread::Builder::new().name("skyclimb-stop-watch".into()).spawn(move || {
            while rx.recv().is_ok() {
                let o = ov1.lock().ok().and_then(|g| g.clone());
                if let Some(o) = o {
                    let _ = o.clear(Clear::All);
                    let _ = o.finish_now();
                    let _ = o.park();
                }
            }
        });

        // Real keys: a single Esc clears marks (the prompt stays), Y and N are stamped for the
        // approval hotkeys, which must come from a real keyboard.
        if let Some(m) = &monitor {
            let keys = m.subscribe_keys();
            let (ov2, dk, ec, stop2) = (ov, device_keys.clone(), esc_count.clone(), stop.clone());
            let _ = thread::Builder::new().name("skyclimb-keys".into()).spawn(move || {
                let mut mods = Mods::default();
                while let Ok(k) = keys.recv() {
                    if k.origin != Origin::Device {
                        continue;
                    }
                    mods.update(k.vk, k.down);
                    if !k.down {
                        continue;
                    }
                    match k.vk {
                        0x1B => {
                            ec.fetch_add(1, Ordering::SeqCst);
                            let o = ov2.lock().ok().and_then(|g| g.clone());
                            if let Some(o) = o {
                                clear_marks(&o);
                            }
                        }
                        0x59 | 0x4E if mods.ctrl_alt() => dk.press(k.vk, k.at),
                        0x52 if mods.ctrl_alt() && stop2.is_set() => {
                            let g = stop2.generation();
                            if stop2.reset_if(g) {
                                crate::serve::resumed_event(g);
                                eprintln!("skyclimb: resumed by the user ({RESUME_CHORD})");
                            }
                        }
                        _ => {}
                    }
                }
            });
        }
        Safety {
            stop,
            settings,
            hotkey_error,
            monitor,
            monitor_error,
            device_keys,
            esc: esc_count,
            _hotkey: hotkey,
            _esc: esc,
        }
    }

    /// For tests and `--approvals`-free runs: no threads, no hooks.
    #[cfg(test)]
    pub fn inert() -> Safety {
        Safety {
            stop: StopSignal::new(),
            settings: Settings::default(),
            hotkey_error: None,
            monitor: None,
            monitor_error: None,
            device_keys: Arc::new(DeviceKeys::default()),
            esc: Arc::new(AtomicU64::new(0)),
            _hotkey: None,
            _esc: None,
        }
    }

    pub fn stopped(&self) -> bool {
        self.stop.is_set()
    }

    /// `by user (hotkey ctrl+alt+backspace)`.
    pub fn stop_reason(&self) -> String {
        format!("by user ({})", source_name(&self.stop.source()))
    }

    /// The refusal every call gets while stopped. A call never clears the stop.
    pub fn stopped_refusal(&self) -> String {
        refusal(&self.stop)
    }

    /// The user resumed (an explicit resume through the pop-up, or the resume chord). True when there was
    /// a stop to clear.
    #[cfg(test)]
    pub fn resume(&self) -> bool {
        if !self.stop.is_set() {
            return false;
        }
        self.stop.reset();
        true
    }

    pub fn last_user_input(&self) -> Option<UserInput> {
        self.monitor.as_ref().and_then(|m| m.last_user_input())
    }

    /// R5-7: whether the user has been quiet for the quiet period now, for work that must not wait
    /// (a guide's own scroll). Without an input monitor there is no evidence of activity, so it says
    /// quiet, as `wait_quiet` does.
    pub fn quiet_probe(&self) -> std::sync::Arc<dyn Fn() -> bool + Send + Sync> {
        let act = self.monitor.as_ref().map(|m| m.activity());
        let quiet = self.settings.quiet;
        std::sync::Arc::new(move || {
            act.as_ref()
                .and_then(|a| a.last_user_input())
                .is_none_or(|u| u.at.elapsed() >= quiet)
        })
    }

    /// Before a UIA step that changes state: wait until the user has been quiet for the quiet period.
    /// Ok(waited) or Err when the user stays active past `quiet_max` or a stop comes. In bypass the
    /// only pause is a short one while the user holds a mouse button (dragging something), and it
    /// always goes ahead afterwards: only a stop ends the step.
    pub fn wait_quiet(&self, until: Instant) -> Result<Duration, String> {
        if crate::keys::bypass_on() {
            let waited = crate::keys::user_busy_wait(&self.stop);
            if self.stop.is_set() {
                return Err(self.stop_reason());
            }
            return Ok(waited);
        }
        let t0 = Instant::now();
        let limit = (t0 + self.settings.quiet_max).min(until.max(t0 + self.settings.quiet));
        loop {
            if self.stop.is_set() {
                return Err(self.stop_reason());
            }
            match self.last_user_input() {
                Some(u) if u.at.elapsed() < self.settings.quiet => {
                    if Instant::now() >= limit {
                        return Err(
                            format!("the user took over ({:?} input {} ms ago)", u.kind, u.at.elapsed().as_millis()).to_lowercase(),
                        );
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                _ => return Ok(t0.elapsed()),
            }
        }
    }
}

/// Set when this engine has no working way for the user to stop it (no hotkey, no raw input for
/// Esc twice, no control pipe, no session stop): it then refuses every step that changes anything.
pub static NO_STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This engine is the one that acts in this logon session (R3-15). The first engine to start holds
/// a named mutex and acts; any later one only reads (snapshot, find, windows) until the first
/// exits, and refuses every change with READ_ONLY_TEXT.
pub static ACTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Why a later engine refuses changes.
pub const READ_ONLY_TEXT: &str = "another skyclimb engine is already acting in this session, so this one only reads (no input, window changes, note writes or drawing) until that one exits";

/// Takes the acting role, now or when the engine holding it exits. Test runs use a name of their own.
pub fn claim_acting(test: bool) -> bool {
    let name = if test {
        r"Local\skyclimb-acting-engine-test"
    } else {
        r"Local\skyclimb-acting-engine"
    };
    match crate::sys::win32::hold_named_mutex(name, |waited| {
        ACTING.store(true, Ordering::SeqCst);
        if waited {
            eprintln!("skyclimb: this engine now acts (the one before it exited)");
        }
    }) {
        Ok(now) => {
            if now {
                ACTING.store(true, Ordering::SeqCst);
            }
            now
        }
        Err(e) => {
            // Without the mutex there is no way to know: fail closed.
            eprintln!("skyclimb: acting-engine mutex unavailable ({e}); this engine only reads");
            false
        }
    }
}

/// Why steps that change anything are refused when NO_STOP is set.
pub const NO_STOP_TEXT: &str = "this engine has no working stop (no stop hotkey, no raw keyboard input for Esc twice, no control pipe and no session stop), so it changes nothing";

/// Links this engine's stop with every other skyclimb engine in the logon session: a stop in any of
/// them reaches all. A shared counter in a named section is bumped by each local stop; a watcher
/// thread trips the local signal when another engine bumped it. Test runs use a name of their own.
pub fn link_session(stop: &StopSignal, test: bool) -> Result<(), String> {
    let counter = crate::sys::win32::shared_counter(if test {
        r"Local\skyclimb-session-stop-test"
    } else {
        r"Local\skyclimb-session-stop"
    })?;
    // Our own stops bump the shared counter too; `owned` counts them (raised before the bump), so
    // the reader below trips only for stops from another engine. R4-5: such a stop trips this
    // engine even when it is already stopped, so the generation moves on and a resume meant for
    // the older stop is refused.
    let owned = Arc::new(AtomicU64::new(0));
    let rx = stop.subscribe();
    let o2 = owned.clone();
    thread::Builder::new()
        .name("skyclimb-session-stop-out".into())
        .spawn(move || {
            while let Ok(ev) = rx.recv() {
                if ev.source != StopSource::Session {
                    o2.fetch_add(1, Ordering::SeqCst);
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    let stop = stop.clone();
    let mut last = counter.load(Ordering::SeqCst);
    thread::Builder::new()
        .name("skyclimb-session-stop-in".into())
        .spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(30));
                let now = counter.load(Ordering::SeqCst);
                let delta = now.wrapping_sub(last);
                last = now;
                if delta == 0 {
                    continue;
                }
                let mine = owned.load(Ordering::SeqCst).min(delta);
                owned.fetch_sub(mine, Ordering::SeqCst);
                if delta > mine {
                    stop.trip_and_release(StopSource::Session);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Clears every annotation except the approval prompt.
pub fn clear_marks(o: &Overlay) {
    let keep: Vec<u64> = o
        .list()
        .map(|v| {
            v.into_iter()
                .filter(|a| a.group.as_deref() == Some(PROMPT_GROUP))
                .map(|a| a.id)
                .collect()
        })
        .unwrap_or_default();
    if keep.is_empty() {
        let _ = o.clear(Clear::All);
        return;
    }
    if let Ok(v) = o.list() {
        for a in v.into_iter().filter(|a| !keep.contains(&a.id)) {
            let _ = o.clear(Clear::Id(a.id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_stays_until_resume() {
        let s = Safety::inert();
        let g0 = s.stop.generation();
        s.stop.trip(StopSource::Hotkey("ctrl+alt+backspace".into()));
        assert!(s.stopped());
        assert!(s.stopped_refusal().starts_with("STOPPED by user (hotkey ctrl+alt+backspace)"));
        // Reading the reason any number of times leaves the stop in place.
        let _ = s.stop_reason();
        assert!(s.stopped());
        assert!(s.resume());
        assert!(!s.stopped());
        assert!(!s.resume());
        // A call queued before the stop sees a different generation.
        assert_ne!(s.stop.generation(), g0);
    }

    #[test]
    fn a_stop_in_one_engine_reaches_the_others() {
        // HN-7: two engines in one session, as two signals linked through the shared counter.
        let (a, b) = (StopSignal::new(), StopSignal::new());
        link_session(&a, true).unwrap();
        link_session(&b, true).unwrap();
        a.trip(StopSource::Programmatic);
        let t = Instant::now();
        // The stop word is set before keys are released and the source is recorded.
        while (!b.is_set() || b.source().is_none()) && t.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(b.is_set(), "the other engine stopped too");
        assert_eq!(b.source(), Some(StopSource::Session));
        // No echo: the first engine's stop stays the one it had, with its generation.
        thread::sleep(Duration::from_millis(150));
        assert_eq!(a.generation(), 1);
        assert_eq!(a.source(), Some(StopSource::Programmatic));
    }

    #[test]
    fn modifier_tracking() {
        let mut m = Mods::default();
        assert!(!m.ctrl_alt());
        m.update(0xA2, true);
        m.update(0xA4, true);
        assert!(m.ctrl_alt());
        m.update(0xA4, false);
        assert!(!m.ctrl_alt());
    }

    #[test]
    fn quiet_wait_without_monitor_is_immediate() {
        let s = Safety::inert();
        assert!(s.wait_quiet(Instant::now() + Duration::from_secs(1)).is_ok());
        s.stop.trip(StopSource::Programmatic);
        assert!(
            s.wait_quiet(Instant::now() + Duration::from_secs(1))
                .unwrap_err()
                .starts_with("by user")
        );
    }

    #[test]
    fn device_key_stamps() {
        let d = DeviceKeys {
            t0: Some(Instant::now()),
            ..Default::default()
        };
        let shown = Instant::now();
        assert!(!d.take(0x59, Duration::from_secs(1), shown));
        thread::sleep(Duration::from_millis(5));
        d.press(0x59, Instant::now());
        assert!(!d.take(0x4E, Duration::from_secs(1), shown));
        // A press from before the request was shown does not answer it.
        assert!(!d.take(0x59, Duration::from_secs(1), Instant::now() + Duration::from_millis(50)));
        assert!(d.take(0x59, Duration::from_secs(1), shown));
        // Used once.
        assert!(!d.take(0x59, Duration::from_secs(1), shown));
    }
}
