//! Is some other program playing sound right now? Read from the peak meters of the audio
//! sessions on the default playback device, leaving out skyclimb's own processes. Nothing is
//! captured: no loopback, no recording, only the level meter Windows keeps for each session
//! (what the volume mixer shows).
//!
//! The answer has a hold time, so a pause between two sentences of a video still counts as
//! playing. Tests set the flag by hand (`force`) and never start the meter thread.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A session this loud or louder is playing (about -34 dBFS peak; system beeps and a silent but
/// open session stay below it).
const LOUD: f32 = 0.02;
/// How often the meters are read.
const POLL: Duration = Duration::from_millis(150);
/// Loud readings needed among the last `WINDOW` (sustained sound, about half a second).
const NEED: usize = 4;
const WINDOW: usize = 6;
/// How long "playing" lasts after the last sustained reading.
pub const HOLD: Duration = Duration::from_millis(1200);

/// Sustained-level test over the last few readings.
#[derive(Default)]
struct Sustain {
    recent: std::collections::VecDeque<bool>,
}

impl Sustain {
    fn push(&mut self, loud: bool) -> bool {
        self.recent.push_back(loud);
        while self.recent.len() > WINDOW {
            self.recent.pop_front();
        }
        self.recent.iter().filter(|x| **x).count() >= NEED
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The shared answer. Cheap to clone; read from any thread.
#[derive(Clone, Default)]
pub struct OtherAudio {
    /// Wall clock ms of the last loud reading from another program (0: never).
    last_loud: Arc<AtomicU64>,
    /// 0: from the meters, 1: forced off, 2: forced on (tests and e2e scenarios).
    forced: Arc<AtomicU8>,
    /// The process whose sound counted last (file name only), for the log and the bar.
    source: Arc<std::sync::Mutex<String>>,
}

impl OtherAudio {
    /// Starts the meter thread. It ends with the process.
    pub fn start() -> OtherAudio {
        let o = OtherAudio::default();
        let last = o.last_loud.clone();
        let source = o.source.clone();
        let _ = std::thread::Builder::new()
            .name("other-audio".into())
            .spawn(move || meter_loop(&last, &source));
        o
    }

    /// The program whose sound counted last (its file name), or empty.
    pub fn source(&self) -> String {
        if self.forced.load(Ordering::Relaxed) == 2 {
            return "test".into();
        }
        self.source.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// A flag that only changes through `force` (no meter thread).
    pub fn manual() -> OtherAudio {
        OtherAudio::default()
    }

    /// Sets the answer by hand: Some(true) playing, Some(false) quiet, None back to the meters.
    pub fn force(&self, v: Option<bool>) {
        self.forced.store(
            match v {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            },
            Ordering::Relaxed,
        );
    }

    /// Another program played sound within the hold time.
    pub fn playing(&self) -> bool {
        match self.forced.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => {
                let t = self.last_loud.load(Ordering::Relaxed);
                t != 0 && now_ms().saturating_sub(t) < HOLD.as_millis() as u64
            }
        }
    }
}

/// True for our own programs: this process and anything named skyclimb*.exe (the engine, the
/// neural voice helper).
fn ours(file: &str) -> bool {
    file.starts_with("skyclimb")
}

/// A session's process file name ("chrome.exe"), cached by pid. Pid 0 is Windows' system sounds.
fn file_of(pid: u32, names: &mut HashMap<u32, String>) -> String {
    if pid == 0 {
        return "system sounds".into();
    }
    if pid == std::process::id() {
        return "skyclimb-voice.exe".into();
    }
    names
        .entry(pid)
        .or_insert_with(|| {
            let img = crate::sys::process_image(pid).to_ascii_lowercase();
            img.rsplit(['\\', '/']).next().unwrap_or("").to_string()
        })
        .clone()
}

/// Sessions that never count: skyclimb's own processes (replies, cues) and Windows' system
/// sounds (notification beeps are short and are not media).
fn ignored(pid: u32, file: &str) -> bool {
    pid == 0 || pid == std::process::id() || ours(file)
}

fn meter_loop(last: &AtomicU64, source: &std::sync::Mutex<String>) {
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{
        AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::core::Interface;

    // SAFETY: COM is set up once for this thread; every interface used below is owned here.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut mgr: Option<(IAudioSessionManager2, Instant)> = None;
    let mut sustain = Sustain::default();
    let mut was_playing = false;
    loop {
        std::thread::sleep(POLL);
        // The default device can change: it is looked up again every few seconds.
        if mgr.as_ref().is_none_or(|(_, t)| t.elapsed() > Duration::from_secs(5)) {
            // SAFETY: plain COM calls on this thread.
            mgr = unsafe {
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .and_then(|e| e.GetDefaultAudioEndpoint(eRender, eConsole))
                    .and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None))
                    .ok()
                    .map(|m| (m, Instant::now()))
            };
            if names.len() > 256 {
                names.clear();
            }
        }
        let Some((m, _)) = &mgr else { continue };
        let mut loud = false;
        let mut who = String::new();
        // SAFETY: COM calls on interfaces owned by this thread.
        unsafe {
            let Ok(list) = m.GetSessionEnumerator() else {
                mgr = None;
                continue;
            };
            let n = list.GetCount().unwrap_or(0);
            for i in 0..n {
                let Ok(s) = list.GetSession(i) else { continue };
                if s.GetState().is_ok_and(|st| st != AudioSessionStateActive) {
                    continue;
                }
                let Ok(s2) = s.cast::<IAudioSessionControl2>() else { continue };
                let pid = s2.GetProcessId().unwrap_or(0);
                let file = file_of(pid, &mut names);
                if ignored(pid, &file) {
                    continue;
                }
                let Ok(meter) = s.cast::<IAudioMeterInformation>() else { continue };
                if meter.GetPeakValue().is_ok_and(|p| p >= LOUD) {
                    loud = true;
                    who = file;
                    break;
                }
            }
        }
        if sustain.push(loud) {
            last.store(now_ms(), Ordering::Relaxed);
            if !who.is_empty()
                && let Ok(mut s) = source.lock()
            {
                *s = who.clone();
            }
            if !was_playing {
                was_playing = true;
                // Process file name only; never a window title.
                crate::timing::event("other_audio_on", Instant::now(), serde_json::json!({ "process": who }));
            }
        } else if was_playing && now_ms().saturating_sub(last.load(Ordering::Relaxed)) >= HOLD.as_millis() as u64 {
            was_playing = false;
            crate::timing::event("other_audio_off", Instant::now(), serde_json::json!({}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sustained_sound_from_other_programs_counts() {
        let mut s = Sustain::default();
        // One loud reading (a beep) is not playing.
        assert!(!s.push(true));
        assert!(!s.push(false));
        assert!(!s.push(false));
        let mut s = Sustain::default();
        let got: Vec<bool> = [true, true, true, true, false, true].iter().map(|l| s.push(*l)).collect();
        assert_eq!(got, [false, false, false, true, true, true]);
        assert!(ignored(0, "system sounds"));
        assert!(ignored(std::process::id(), "whatever.exe"));
        assert!(ignored(42, "skyclimb.exe"));
        assert!(ignored(42, "skyclimb-speak.exe"));
        assert!(!ignored(42, "chrome.exe"));
    }

    #[test]
    fn forced_flag_and_hold() {
        let o = OtherAudio::manual();
        assert!(!o.playing());
        o.force(Some(true));
        assert!(o.playing());
        o.force(Some(false));
        assert!(!o.playing());
        o.force(None);
        o.last_loud.store(now_ms(), Ordering::Relaxed);
        assert!(o.playing(), "a reading just now is within the hold time");
        o.last_loud.store(now_ms() - HOLD.as_millis() as u64 - 10, Ordering::Relaxed);
        assert!(!o.playing(), "older than the hold time");
    }
}
