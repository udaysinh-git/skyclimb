//! Speech backends behind one small trait, selected with `--stt local|elevenlabs`.
//!
//! The core feeds 16 kHz mono PCM frames with their capture instant and gets back `Heard`
//! events: speech start, partial (unsent words), clause (final / committed) and errors.
//! Backends that work asynchronously (the local preview decoder, the ElevenLabs socket) post
//! `Ev::Backend` messages to the core, which hands them back through `on_message`.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use crate::app::Ev;
use crate::listen::{Cut, Heard, ListenOpts, Listener};
use crate::stt::{ModelFiles, PreviewJob, Stt, SttOpts};

/// Asynchronous results delivered back to the backend that asked for them.
#[derive(Debug, Clone)]
pub enum BackendMsg {
    Preview { seg: u64, out: crate::stt::PreviewOut },
    Eleven(crate::eleven::ServerMsg),
    Net(String),
}

pub trait SpeechBackend {
    fn name(&self) -> &'static str;
    /// Listening begins (connect, reset state).
    fn start(&mut self) -> Result<(), String>;
    /// Feeds frames; returns events available now.
    fn push(&mut self, pcm: &[f32], at: Instant) -> Vec<Heard>;
    /// Listening ends: return whatever is still pending as a final clause.
    fn stop(&mut self) -> Vec<Heard>;
    fn on_message(&mut self, msg: BackendMsg) -> Vec<Heard>;
    /// Current silence on the local VAD, for the release gate.
    fn silence_ms(&self) -> u64;
    fn speaking(&self) -> bool;
    /// Vocabulary from the screen (app and control names). Backends without hotword support
    /// ignore it and say so once.
    fn set_keyterms(&mut self, terms: &[String]) -> Result<usize, String>;
    /// Results still on their way (a cloud commit in flight).
    fn pending(&self) -> bool {
        false
    }
    /// Words of the latest hypothesis (the clause just cut, right after a `Heard::Clause`) with
    /// the instant each began, when the recogniser reports word times.
    fn words(&self) -> Vec<(String, Option<Instant>)> {
        Vec::new()
    }
    /// Keeps the open clause open for at least this much silence (0 = the normal pause).
    fn hold_open(&mut self, _ms: u64) {}
    /// The open clause already reads as a whole one-step command: a shorter pause ends it.
    fn complete(&mut self, _on: bool) {}
    /// The id of the open segment, moved on by every cut. Backends that cannot tell which segment
    /// a final clause came from return None, and spoken approval answers are off with them.
    fn segment(&self) -> Option<u64> {
        None
    }

    /// The latest clause's audio and its start (ms), for voice recognition. Backends without
    /// local audio have none.
    fn clause_audio(&self) -> Option<(u64, Vec<f32>)> {
        None
    }
}

/// Latest-only mailbox for the preview thread.
type PreviewSlot = Arc<(Mutex<Option<(u64, PreviewJob)>>, Condvar)>;

pub struct LocalBackend {
    l: Listener,
    slot: PreviewSlot,
}

impl LocalBackend {
    pub fn new(files: &ModelFiles, stt: &SttOpts, opts: ListenOpts, tx: Sender<Ev>) -> Result<Self, String> {
        let stt = Stt::new(files, stt)?;
        let slot: PreviewSlot = Arc::new((Mutex::new(None), Condvar::new()));
        let worker = Arc::clone(&slot);
        std::thread::Builder::new()
            .name("preview".into())
            .spawn(move || {
                loop {
                    let (seg, job) = {
                        let (m, cv) = &*worker;
                        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
                        while g.is_none() {
                            g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                        g.take().expect("job")
                    };
                    let out = job.run();
                    if tx.send(Ev::Backend(BackendMsg::Preview { seg, out })).is_err() {
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            l: Listener::new(stt, opts),
            slot,
        })
    }
}

impl Drop for LocalBackend {
    /// A job still waiting in the mailbox holds the recogniser; drop it so unloading frees it.
    fn drop(&mut self) {
        *self.slot.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl SpeechBackend for LocalBackend {
    fn name(&self) -> &'static str {
        "local"
    }

    fn start(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn push(&mut self, pcm: &[f32], at: Instant) -> Vec<Heard> {
        let heard = self.l.push(pcm, at);
        if let Some(job) = self.l.preview_due(at) {
            let (m, cv) = &*self.slot;
            *m.lock().unwrap_or_else(|e| e.into_inner()) = Some((self.l.seg_id(), job));
            cv.notify_one();
        }
        heard
    }

    fn stop(&mut self) -> Vec<Heard> {
        self.l.cut(Cut::Flush).into_iter().collect()
    }

    fn on_message(&mut self, msg: BackendMsg) -> Vec<Heard> {
        match msg {
            BackendMsg::Preview { seg, out } if self.l.set_preview(seg, &out) => vec![Heard::Partial(self.l.display_pending())],
            _ => Vec::new(),
        }
    }

    fn silence_ms(&self) -> u64 {
        self.l.silence_ms()
    }

    fn speaking(&self) -> bool {
        self.l.speaking()
    }

    fn words(&self) -> Vec<(String, Option<Instant>)> {
        self.l.words()
    }

    fn hold_open(&mut self, ms: u64) {
        self.l.hold_open(ms);
    }

    fn complete(&mut self, on: bool) {
        self.l.complete(on);
    }

    fn segment(&self) -> Option<u64> {
        Some(self.l.seg_id())
    }

    fn clause_audio(&self) -> Option<(u64, Vec<f32>)> {
        self.l.clause_audio()
    }

    fn set_keyterms(&mut self, terms: &[String]) -> Result<usize, String> {
        // The Kroko package has no bpe.model, so the terms are split into tokens.txt pieces here
        // (see stt::Vocab). They need beam search and apply from the next segment.
        self.l.stt.set_hotwords(terms)
    }
}
