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
    Preview { seg: u64, text: String },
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
                    let text = job.run();
                    if tx.send(Ev::Backend(BackendMsg::Preview { seg, text })).is_err() {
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
            BackendMsg::Preview { seg, text } if self.l.set_preview(seg, &text) => vec![Heard::Partial(self.l.display_pending())],
            _ => Vec::new(),
        }
    }

    fn silence_ms(&self) -> u64 {
        self.l.silence_ms()
    }

    fn speaking(&self) -> bool {
        self.l.speaking()
    }

    fn set_keyterms(&mut self, terms: &[String]) -> Result<usize, String> {
        // The Kroko package has no bpe.model, so the terms are split into tokens.txt pieces here
        // (see stt::Vocab). They need beam search and apply from the next segment.
        self.l.stt.set_hotwords(terms)
    }
}
