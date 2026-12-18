//! Spoken replies through skyclimb-speak, at low verbosity by default, plus the two rules that
//! keep our own voice out of the recogniser:
//!
//! - Echo: while we speak and for 150 ms after, microphone audio is held back from the
//!   recogniser (it gets silence of the same length instead), so our words are never heard as
//!   commands. The last 200 ms is kept.
//! - Barge-in: a separate energy check runs on every 10 ms frame meanwhile. Three loud frames in
//!   a row (default above -32 dBFS) stop our speech at once, and the kept audio goes to the
//!   recogniser, so "stop" or "yes" said over us is still heard.
//!
//! Limitation: there is no echo cancellation. Speakers loud enough to reach the barge-in level
//! at the microphone would interrupt themselves; a headset or a lower volume avoids that, and
//! `--barge-db` raises the level.

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use skyclimb_speak::{Backend, Event, NeuralOptions, Options, Priority, Speaker, Utterance};

use crate::app::Ev;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verbosity {
    Off,
    Brief,
    Full,
}

impl Verbosity {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "brief" => Some(Self::Brief),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

/// Test runs: the engine that said each reply ("neural", "WinRT", "SAPI"), in order.
pub static STARTED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Echo tail after our speech ends.
const TAIL: Duration = Duration::from_millis(150);
/// Audio kept back during the echo window (replayed on barge-in).
const KEEP_MS: usize = 200;
const FRAME: usize = 160;
const BARGE_FRAMES: u32 = 3;
/// Words that only report a state. Status is shown (the status line, the tick, the cross) and
/// never said: a line that is nothing but one of these is dropped, whatever path it came by.
const STATUS_WORDS: &[&str] = &[
    "queued",
    "done",
    "working",
    "stopped",
    "noted",
    "okay",
    "ok",
    "ready",
    "resuming",
    "cancelled",
    "canceled",
    "finished",
    "sent",
    "typed",
    "listening",
    "thinking",
];

/// The line is only a status word ("Done.", "Queued", "okay!"), so it is never spoken.
pub fn status_only(text: &str) -> bool {
    let t = text.trim().trim_end_matches(['.', '!', ',']).trim().to_ascii_lowercase();
    t.is_empty() || STATUS_WORDS.contains(&t.as_str())
}

pub struct Voice {
    speaker: Option<Speaker>,
    pub verbosity: Verbosity,
    active: HashSet<Utterance>,
    /// Set while our speech may still be in the microphone.
    echo_until: Option<Instant>,
    barge_db: f32,
    loud: u32,
    frame: Vec<f32>,
    /// Audio held back during the echo window, oldest first.
    held: VecDeque<(Vec<f32>, Instant)>,
    held_len: usize,
    /// While an approval waits, nothing but the question is said: other lines wait here and are
    /// said once it is answered.
    exclusive: bool,
    waiting: Vec<String>,
    /// Voice replies turned off by the user: only approval questions are said.
    quiet: bool,
    /// The reply voice and pace; a neural voice loads on first use and unloads when idle.
    choice: VoiceChoice,
    silent: bool,
    tx: Sender<Ev>,
    /// Ends a running voice preview (set by `stop`).
    preview_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// A preview is speaking: its sound is ours, so the recogniser treats it like a reply.
    previewing: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// The reply voice: a Windows voice by name (None: the default one), or an installed neural
/// voice as `neural:<model>/<voice>`. Switching engines is this one setting.
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceChoice {
    pub voice: Option<String>,
    pub rate: f32,
}

impl Default for VoiceChoice {
    fn default() -> Self {
        VoiceChoice { voice: None, rate: 1.0 }
    }
}

impl VoiceChoice {
    pub fn neural(&self) -> bool {
        self.voice.as_deref().is_some_and(|v| v.starts_with(crate::host::NEURAL_PREFIX))
    }

    /// Speaker options. A neural voice unloads after a minute without speech, and while it
    /// loads the cached fixed phrases or the Windows voice answer.
    pub fn options(&self) -> Options {
        let rate = if self.rate > 0.0 { (self.rate as f64).clamp(0.5, 2.0) } else { 1.0 };
        let mut o = Options {
            rate,
            ..Options::default()
        };
        match self.voice.as_deref().and_then(|v| v.strip_prefix(crate::host::NEURAL_PREFIX)) {
            Some(rest) => {
                let (model, voice) = rest.split_once('/').unwrap_or((rest, ""));
                let mut n = NeuralOptions::new(model);
                n.voice = (!voice.is_empty()).then(|| voice.to_string());
                n.phrases.extend(["Which one?", "Shall I go ahead?"].map(String::from));
                o.max_chars = 600;
                o.backend = Backend::Neural(n);
            }
            None => o.voice = self.voice.clone(),
        }
        o
    }
}

/// A reply as it should be heard. ISO dates ("2026-12-18", which the speech filter would
/// silence as a long digit run) become words ("18 December 2026"). The Windows voice gets the
/// text without the neural voice's marks ("[pause]"), which it would read out.
pub fn for_speech(text: &str, neural: bool) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut last = 0;
    while i + 10 <= b.len() {
        let w = &b[i..i + 10];
        let digits = |r: std::ops::Range<usize>| w[r].iter().all(u8::is_ascii_digit);
        let edge_before = i == 0 || !b[i - 1].is_ascii_alphanumeric();
        let edge_after = i + 10 == b.len() || !b[i + 10].is_ascii_alphanumeric();
        if edge_before && edge_after && digits(0..4) && w[4] == b'-' && digits(5..7) && w[7] == b'-' && digits(8..10) {
            let num = |r: std::ops::Range<usize>| text[i + r.start..i + r.end].parse::<usize>().unwrap_or(0);
            let (y, m, d) = (num(0..4), num(5..7), num(8..10));
            if (1..=12).contains(&m) && (1..=31).contains(&d) {
                out.push_str(&text[last..i]);
                out.push_str(&format!("{d} {} {y}", MONTHS[m - 1]));
                i += 10;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[last..]);
    if neural { out } else { skyclimb_speak::shape::plain(&out) }
}

fn start_speaker(choice: &VoiceChoice, silent: bool, tx: Sender<Ev>) -> Speaker {
    let (s, rx) = if silent {
        Speaker::silent(choice.options())
    } else {
        Speaker::start(choice.options())
    };
    let _ = std::thread::Builder::new().name("speech-events".into()).spawn(move || {
        for e in rx {
            if tx.send(Ev::Speech(e)).is_err() {
                return;
            }
        }
    });
    s
}

/// One short sentence: first sentence, at most `max` words.
pub fn short(text: &str, max: usize) -> String {
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .split_inclusive(['.', '!', '?'])
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let w: Vec<&str> = first.split_whitespace().collect();
    if w.len() <= max {
        first
    } else {
        format!("{}.", w[..max].join(" ").trim_end_matches([',', ';', ':']))
    }
}

impl Voice {
    /// `silent`: the real device gets only silent buffers (tests and benches).
    pub fn start(verbosity: Verbosity, silent: bool, barge_db: f32, tx: Sender<Ev>) -> Self {
        let choice = VoiceChoice::default();
        let speaker = (verbosity != Verbosity::Off).then(|| start_speaker(&choice, silent, tx.clone()));
        Self {
            speaker,
            verbosity,
            active: HashSet::new(),
            echo_until: None,
            barge_db,
            loud: 0,
            frame: Vec::with_capacity(FRAME),
            held: VecDeque::new(),
            held_len: 0,
            exclusive: false,
            waiting: Vec::new(),
            quiet: false,
            choice,
            silent,
            tx,
            preview_cancel: None,
            previewing: std::sync::Arc::default(),
        }
    }

    /// Another reply voice or pace (settings). The old speaker stops and is dropped, which frees
    /// a loaded neural model; the new one loads its model on the first reply.
    pub fn set_choice(&mut self, choice: VoiceChoice) {
        if choice == self.choice {
            return;
        }
        self.choice = choice;
        if self.speaker.is_some() {
            self.stop();
            self.speaker = Some(start_speaker(&self.choice, self.silent, self.tx.clone()));
        }
    }

    /// Says one sentence in another voice without changing the reply voice: a speaker of its own
    /// on a worker thread, which waits for a neural model to load (so the sample is that voice,
    /// not the Windows one standing in) and is dropped when the sentence ends. Only on a real
    /// click or a spoken request; replies stop first so the two do not overlap.
    pub fn preview(&mut self, choice: VoiceChoice, text: &str) {
        self.preview_list(vec![(choice, text.to_string())]);
    }

    /// "preview voices": each voice says its own name in turn. A stop ends the round.
    pub fn preview_many(&mut self, voices: Vec<(String, String)>, rate: f32) {
        let list = voices
            .into_iter()
            .map(|(name, shown)| (VoiceChoice { voice: Some(name), rate }, format!("I'm {shown}.")))
            .collect();
        self.preview_list(list);
    }

    fn preview_list(&mut self, list: Vec<(VoiceChoice, String)>) {
        if self.speaker.is_none() || list.is_empty() {
            return;
        }
        self.stop();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.preview_cancel = Some(cancel.clone());
        let silent = self.silent;
        let previewing = self.previewing.clone();
        previewing.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = std::thread::Builder::new().name("voice-preview".into()).spawn(move || {
            use std::sync::atomic::Ordering;
            struct Done(std::sync::Arc<std::sync::atomic::AtomicBool>);
            impl Drop for Done {
                fn drop(&mut self) {
                    // A short tail so the end of the sample is not heard as speech.
                    std::thread::sleep(Duration::from_millis(250));
                    self.0.store(false, Ordering::Relaxed);
                }
            }
            let _done = Done(previewing);
            for (choice, text) in list {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let mut o = choice.options();
                if let Backend::Neural(n) = &mut o.backend {
                    n.while_loading = skyclimb_speak::WhileLoading::Wait;
                    n.cache_dir = None;
                }
                let (s, rx) = if silent { Speaker::silent(o) } else { Speaker::start(o) };
                let id = s.say(for_speech(&text, choice.neural()), Priority::Normal);
                let until = Instant::now() + Duration::from_secs(40);
                while Instant::now() < until {
                    if cancel.load(Ordering::Relaxed) {
                        s.stop();
                        return;
                    }
                    match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(Event::Finished { id: x, .. } | Event::Stopped { id: x, .. } | Event::Failed { id: x, .. }) if x == id => break,
                        Ok(_) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(_) => break,
                    }
                }
            }
        });
    }

    /// Voice replies off by the user ("voice replies off", the menu): replies, notes, guide lines
    /// and errors are not said. Approval questions still are, so they can be answered by voice.
    /// Speech on at this level, or off. Turning it on starts the speaker if it never ran (the
    /// session began silent, the default).
    pub fn set_verbosity(&mut self, v: Verbosity) {
        if v != Verbosity::Off && self.speaker.is_none() {
            self.speaker = Some(start_speaker(&self.choice, self.silent, self.tx.clone()));
        }
        if v == Verbosity::Off {
            self.stop();
        }
        self.verbosity = v;
    }

    pub fn set_quiet(&mut self, on: bool) {
        self.quiet = on;
        if on {
            self.waiting.clear();
        }
    }

    /// Replies are said (speech is on and not turned off by the user).
    pub fn replies_on(&self) -> bool {
        self.speaker.is_some() && !self.quiet
    }

    /// Says the question again (`repeat the question`).
    pub fn ask_again(&mut self, question: &str) -> Option<Utterance> {
        self.stop();
        self.say(question, Priority::Urgent)
    }

    pub fn muted(&self) -> bool {
        self.speaker.is_none()
    }

    /// An approval is waiting (true) or resolved (false). Lines held meanwhile are said after it.
    pub fn exclusive(&mut self, on: bool) {
        if self.exclusive == on {
            return;
        }
        self.exclusive = on;
        if !on {
            for t in std::mem::take(&mut self.waiting) {
                self.say(&t, Priority::Normal);
            }
        }
    }

    fn say(&mut self, text: &str, p: Priority) -> Option<Utterance> {
        if (self.quiet && p != Priority::Urgent) || status_only(text) {
            return None;
        }
        if self.exclusive && p != Priority::Urgent {
            // Guide narration, the model's answers and notes wait for the question to be answered.
            if self.waiting.len() < 4 {
                self.waiting.push(text.to_string());
            }
            crate::timing::event("say_held", Instant::now(), serde_json::json!({ "text": text }));
            return None;
        }
        let s = self.speaker.as_ref()?;
        let id = s.say(for_speech(text, self.choice.neural()), p);
        self.active.insert(id);
        self.echo_until = None;
        crate::timing::event(
            "say",
            Instant::now(),
            serde_json::json!({ "id": id, "urgent": p == Priority::Urgent, "text": text }),
        );
        Some(id)
    }

    /// A guide step's line (or a part of a spoken answer): spoken unless speech is off. The id
    /// comes back so the caller can tell the engine when it was spoken.
    pub fn guide(&mut self, text: &str) -> Option<Utterance> {
        if self.verbosity == Verbosity::Off || text.trim().is_empty() {
            return None;
        }
        self.say(text, Priority::Normal)
    }

    /// Approval questions are always spoken (unless speech is off), ahead of anything queued.
    /// The id comes back so the caller knows when the question has been said in full.
    pub fn ask(&mut self, question: &str) -> Option<Utterance> {
        self.say(question, Priority::Urgent)
    }

    pub fn error(&mut self, text: &str) {
        if self.verbosity != Verbosity::Off {
            self.say(&short(text, 14), Priority::Normal);
        }
    }

    pub fn note(&mut self, text: &str) {
        if self.verbosity != Verbosity::Off {
            self.say(text, Priority::Normal);
        }
    }

    /// Guide mode steps, and with `full` every reply.
    pub fn reply(&mut self, text: &str, guide: bool) -> Option<Utterance> {
        match self.verbosity {
            Verbosity::Off => None,
            Verbosity::Brief if !guide => None,
            _ => self.say(&short(text, 30), Priority::Normal),
        }
    }

    pub fn stop(&mut self) {
        if let Some(c) = self.preview_cancel.take() {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(s) = &self.speaker {
            s.stop();
        }
    }

    /// `stop`, except while an approval question waits (R3-12): guide and model speech handling
    /// never cut the question off. A user's stop or cancel uses `stop`.
    pub fn stop_unless_asking(&mut self) {
        if !self.exclusive {
            self.stop();
        }
    }

    pub fn on_event(&mut self, e: &Event) {
        match e {
            Event::Finished { id, at } | Event::Stopped { id, at, .. } | Event::Failed { id, at, .. } => {
                // After a barge-in `active` is already empty: no new echo window.
                if self.active.remove(id) && self.active.is_empty() {
                    self.echo_until = Some(*at + TAIL);
                }
            }
            Event::Started { .. } => {}
        }
    }

    /// Our speech may be in the microphone now.
    pub fn echo(&self, now: Instant) -> bool {
        !self.active.is_empty() || self.echo_until.is_some_and(|t| now < t) || self.previewing.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Takes microphone audio. Returns what the recogniser gets now, in order: real audio,
    /// or silence standing in for audio held back as possible echo. `barged` is set when the
    /// user spoke over us (our speech is then stopped).
    pub fn filter(&mut self, samples: Vec<f32>, at: Instant, barged: &mut bool) -> Vec<(Vec<f32>, Instant)> {
        if !self.echo(at) {
            self.loud = 0;
            // Held audio from the window was echo: it goes through as silence.
            let mut out: Vec<(Vec<f32>, Instant)> = self.held.drain(..).map(|(a, t)| (vec![0.0; a.len()], t)).collect();
            self.held_len = 0;
            out.push((samples, at));
            return out;
        }
        let mut loud_now = false;
        for &s in &samples {
            self.frame.push(s);
            if self.frame.len() == FRAME {
                let e = self.frame.iter().map(|x| x * x).sum::<f32>() / FRAME as f32;
                let db = 10.0 * (e + 1e-12).log10();
                self.loud = if db > self.barge_db { self.loud + 1 } else { 0 };
                loud_now |= self.loud >= BARGE_FRAMES;
                self.frame.clear();
            }
        }
        self.held_len += samples.len();
        self.held.push_back((samples, at));
        if loud_now {
            *barged = true;
            self.stop();
            self.active.clear();
            self.echo_until = None;
            self.loud = 0;
            self.held_len = 0;
            return self.held.drain(..).collect();
        }
        // Older than the kept window: released as silence to keep the sample clock.
        let keep = KEEP_MS * 16;
        let mut out = Vec::new();
        while self.held_len > keep {
            let Some((a, t)) = self.held.pop_front() else { break };
            self.held_len -= a.len();
            out.push((vec![0.0; a.len()], t));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_words_are_never_said() {
        for t in ["Done", "Done.", "queued", "Working", "Stopped.", "noted", "Okay.", "OK!", "  "] {
            assert!(status_only(t), "{t}");
        }
        for t in ["Done with the first part, now the second.", "I opened the folder.", "Which one?"] {
            assert!(!status_only(t), "{t}");
        }
        // Every fixed line the pop-up can say is a sentence, never a bare status word.
        for src in [include_str!("app.rs"), include_str!("speech.rs")] {
            for call in [".note(\"", ".error(\"", ".guide(\"", ".ask(\"", "self.say(\""] {
                for part in src.split(call).skip(1) {
                    let line = part.split('"').next().unwrap_or("");
                    assert!(!status_only(line), "spoken status word: {line}");
                    assert!(line.contains(' ') || line.ends_with('?'), "not a sentence: {line}");
                }
            }
        }
    }

    #[test]
    fn short_sentences() {
        assert_eq!(short("Done. I also checked the rest.", 14), "Done.");
        assert_eq!(short("one two three four five", 3), "one two three.");
        assert_eq!(short("", 3), "");
    }

    #[test]
    fn echo_window_and_barge_in() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut v = Voice::start(Verbosity::Off, true, -32.0, tx);
        let t = Instant::now();
        // Not speaking: audio passes through.
        let mut b = false;
        assert_eq!(v.filter(vec![0.1; 320], t, &mut b).len(), 1);
        // Pretend we are speaking.
        v.active.insert(1);
        let quiet = vec![0.001f32; 320];
        let mut out = Vec::new();
        for _ in 0..20 {
            out.extend(v.filter(quiet.clone(), t, &mut b));
        }
        assert!(!b);
        // Released audio during the window is silence, and 200 ms stays held.
        assert!(out.iter().all(|(a, _)| a.iter().all(|x| *x == 0.0)));
        assert_eq!(v.held_len, 3200);
        // A loud voice barges in: speech stops and the held audio comes back as it was.
        // Three loud 10 ms frames are needed: 20 ms is not enough, 40 ms is.
        let loud = vec![0.3f32; 320];
        assert!(v.filter(loud.clone(), t, &mut b).is_empty() || !b);
        assert!(!b);
        let back = v.filter(loud, t, &mut b);
        assert!(b);
        assert!(back.iter().any(|(a, _)| a.iter().any(|x| *x != 0.0)));
        assert!(!v.echo(t));
    }

    #[test]
    fn our_question_never_reaches_the_recogniser() {
        // V-10: while the question ("... Say yes, four seven.") plays and for 150 ms after it ends,
        // the recogniser gets silence for anything below the barge-in level; a barge-in stops the
        // question, and a question cut off accepts no spoken answer (`question_spoken`).
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut v = Voice::start(Verbosity::Off, true, -32.0, tx);
        let t = Instant::now();
        v.active.insert(7);
        let ours = vec![0.01f32; 160];
        let mut b = false;
        let mut out = Vec::new();
        for _ in 0..50 {
            out.extend(v.filter(ours.clone(), t, &mut b));
        }
        v.on_event(&Event::Finished { id: 7, at: t });
        // The tail right after the end is still ours.
        out.extend(v.filter(ours.clone(), t + Duration::from_millis(100), &mut b));
        assert!(!b);
        assert!(out.iter().all(|(a, _)| a.iter().all(|x| *x == 0.0)), "our own voice leaked");
        // After the tail, audio is the user's again.
        let after = v.filter(ours, t + TAIL + Duration::from_millis(1), &mut b);
        assert!(after.iter().any(|(a, _)| a.iter().any(|x| *x != 0.0)));
    }
}
