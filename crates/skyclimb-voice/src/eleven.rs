//! Opt-in cloud backend: ElevenLabs realtime speech-to-text over WebSocket
//! (`/v1/speech-to-text/realtime`, model `scribe_v3_live` by default), built from the published
//! API reference. Audio is sent as base64 PCM 16 kHz mono in 100 ms `input_audio_chunk` messages.
//! Commits are manual: the local VAD sends `commit: true` after the same pause the local backend
//! uses, so both backends release clauses on the same rule.
//!
//! Latency, measured from India (Dec 2026): the service transcribes nothing until 2 s of session
//! audio have arrived, so 2 s of silence go out as the socket opens; the commit round trip is
//! about 330 ms (the backend is ~300 ms away; the India residency endpoint needs an enterprise
//! account). Optional early release (`--eleven-release partial`) sends the clause at our pause
//! from the latest partial, once one has arrived late enough to have heard the end of speech;
//! the commit still runs and its text is compared. It is off by default: on short commands the
//! partial often still lacked the last word.
//!
//! The API key is read from the process environment, then from the user-level environment
//! (HKCU\Environment), and only ever goes into the request header. It is never printed,
//! logged or written anywhere.

use std::collections::VecDeque;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::app::Ev;
use crate::backend::{BackendMsg, SpeechBackend};
use crate::intent;
use crate::listen::{Cut, Heard};
use crate::stt::{SAMPLE_RATE, normalise};
use crate::timing;
use crate::vad::{FRAME, Vad, VadEvent};

pub const KEY_VAR: &str = "ELEVENLABS_API_KEY";
const MAX_KEYTERMS: usize = 100;
const MAX_KEYTERM_CHARS: usize = 1000;

/// Process environment first, then the user-level environment in the registry.
pub fn api_key() -> Option<String> {
    std::env::var(KEY_VAR)
        .ok()
        .filter(|k| !k.trim().is_empty())
        .or_else(|| crate::sys::user_env(KEY_VAR))
        .map(|k| k.trim().to_string())
}

#[derive(Debug, Clone, PartialEq)]
pub enum ServerMsg {
    SessionStarted {
        session_id: String,
    },
    Partial {
        text: String,
    },
    Committed {
        text: String,
    },
    /// Any error message type (`error`, `auth_error`, `quota_exceeded`, ...).
    Error {
        kind: String,
        error: String,
    },
    Other(String),
}

const ERROR_TYPES: &[&str] = &[
    "error",
    "auth_error",
    "quota_exceeded",
    "commit_throttled",
    "unaccepted_terms",
    "rate_limited",
    "queue_overflow",
    "resource_exhausted",
    "session_time_limit_exceeded",
    "input_error",
    "invalid_request",
    "chunk_size_exceeded",
    "insufficient_audio_activity",
    "transcriber_error",
];

pub fn parse(text: &str) -> Option<ServerMsg> {
    let v: Value = serde_json::from_str(text).ok()?;
    let ty = v.get("message_type")?.as_str()?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    Some(match ty {
        "session_started" => ServerMsg::SessionStarted {
            session_id: s("session_id"),
        },
        "partial_transcript" => ServerMsg::Partial { text: s("text") },
        "committed_transcript" | "committed_transcript_with_timestamps" => ServerMsg::Committed { text: s("text") },
        t if ERROR_TYPES.contains(&t) => ServerMsg::Error {
            kind: t.to_string(),
            error: s("error"),
        },
        other => ServerMsg::Other(other.to_string()),
    })
}

fn b64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

pub fn audio_message(pcm16: &[i16]) -> String {
    let bytes: Vec<u8> = pcm16.iter().flat_map(|s| s.to_le_bytes()).collect();
    json!({ "message_type": "input_audio_chunk", "audio_base_64": b64(&bytes), "commit": false, "sample_rate": SAMPLE_RATE }).to_string()
}

pub fn commit_message() -> String {
    json!({ "message_type": "input_audio_chunk", "audio_base_64": "", "commit": true, "sample_rate": SAMPLE_RATE }).to_string()
}

/// Caps to the documented realtime limits: 100 keyterms, 1000 characters in total.
pub fn keyterms_message(terms: &[String]) -> (String, usize) {
    let mut kept: Vec<&String> = Vec::new();
    let mut chars = 0;
    for t in terms {
        if kept.len() >= MAX_KEYTERMS || chars + t.chars().count() > MAX_KEYTERM_CHARS {
            break;
        }
        chars += t.chars().count();
        kept.push(t);
    }
    (
        json!({ "message_type": "update_keyterms", "keyterms": kept }).to_string(),
        kept.len(),
    )
}

/// App and control names from a skyclimb outline (or a `windows` listing), for keyterms.
/// Window titles and anything that looks like document content are left out unless
/// `include_titles` is set.
pub fn keyterms_from_outline(outline: &str, include_titles: bool) -> Vec<String> {
    const ROLES: &[&str] = &[
        "button",
        "menuitem",
        "menu",
        "tab",
        "tabitem",
        "listitem",
        "link",
        "hyperlink",
        "checkbox",
        "radio",
        "toggle",
        "combobox",
        "edit",
        "treeitem",
        "splitbutton",
        "nav",
        "group",
        "slider",
        "spinner",
    ];
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: &str| {
        let s = s.trim();
        if s.is_empty() || s.chars().count() > 40 || s.split_whitespace().count() > 5 {
            return;
        }
        if !out.iter().any(|x| x.eq_ignore_ascii_case(s)) {
            out.push(s.to_string());
        }
    };
    for line in outline.lines() {
        let line = line.trim();
        let mut parts = line.splitn(3, ' ');
        let (Some(first), Some(second)) = (parts.next(), parts.next()) else {
            continue;
        };
        let quoted = |s: &str| s.split('"').nth(1).map(str::to_string);
        let is_ref = |p: &str, c: char| p.len() > 1 && p.starts_with(c) && p[1..].chars().all(|d| d.is_ascii_digit());
        if is_ref(first, 'w') {
            // `wN "title" process`: the process (app) name is fine, the title only on request.
            if include_titles && let Some(t) = quoted(line) {
                push(&t);
            }
            if let Some(proc_name) = line.rsplit('"').next().and_then(|r| r.split_whitespace().next()) {
                let lower = proc_name.to_ascii_lowercase();
                push(if lower.ends_with(".exe") {
                    &proc_name[..proc_name.len() - 4]
                } else {
                    proc_name
                });
            }
        } else if first == "window" {
            if include_titles && let Some(t) = quoted(line) {
                push(&t);
            }
        } else if is_ref(first, 'e')
            && ROLES.contains(&second)
            && let Some(name) = quoted(line)
        {
            push(&name);
        }
    }
    out
}

/// Who ends a segment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Commit {
    /// Our VAD sends a manual commit after `pause_ms` of silence (`commit_strategy=manual`).
    Local,
    /// The server's VAD commits after `vad_silence_secs` (`commit_strategy=vad`).
    Server,
    /// Our manual commit, with the server VAD left on as a fallback.
    Both,
    /// `scribe_v3_live` only: the server commits when its end-of-turn probability passes
    /// `end_of_turn_threshold`, with its VAD as the fallback.
    Turn,
}

#[derive(Clone, Debug)]
pub struct ElevenOpts {
    pub region: String,
    pub model_id: String,
    pub language: Option<String>,
    pub zero_retention: bool,
    pub pause_ms: u64,
    pub stop_pause_ms: u64,
    pub commit: Commit,
    /// Server VAD silence for `Server` / `Both` (documented range 0.192 to 3.0 s).
    pub vad_silence_secs: f64,
    /// Silence sent the moment the socket opens. The service only starts producing partials
    /// after the first 2 s of session audio; this gets that out of the way before the user
    /// speaks. Billed as audio.
    pub preroll_ms: u32,
    /// Audio per `input_audio_chunk` message (documented 100 to 1000 ms).
    pub chunk_ms: u32,
    /// Release the clause from the latest partial at our pause instead of waiting for the
    /// commit round trip. The commit still runs and is compared (`Heard::Final`).
    pub early_release: bool,
    /// A partial must arrive this long after speech end to count as covering it.
    pub cover_ms: u64,
}

impl Default for ElevenOpts {
    fn default() -> Self {
        Self {
            region: "default".into(),
            // v3 sends partials about every 300 ms of audio; v2 about once a second.
            model_id: "scribe_v3_live".into(),
            language: Some("en".into()),
            zero_retention: false,
            pause_ms: 350,
            stop_pause_ms: 150,
            commit: Commit::Local,
            vad_silence_secs: 1.0,
            preroll_ms: 2000,
            chunk_ms: 100,
            // Off: on short synthetic commands 3 of 7 early texts lacked the last word.
            early_release: false,
            cover_ms: 300,
        }
    }
}

pub fn endpoint(o: &ElevenOpts) -> Result<String, String> {
    let host = match o.region.as_str() {
        "default" | "global" => "api.elevenlabs.io",
        "us" => "api.us.elevenlabs.io",
        "eu" => "api.eu.residency.elevenlabs.io",
        "in" => "api.in.residency.elevenlabs.io",
        "sg" => "api.sg.residency.elevenlabs.io",
        other => return Err(format!("unknown ElevenLabs region '{other}' (default, us, eu, in, sg)")),
    };
    let strategy = match o.commit {
        Commit::Local => "manual",
        Commit::Server | Commit::Both => "vad",
        Commit::Turn => "turn_prediction",
    };
    let mut url = format!(
        "wss://{host}/v1/speech-to-text/realtime?model_id={}&audio_format=pcm_16000&commit_strategy={strategy}&include_timestamps=false",
        o.model_id
    );
    if o.commit != Commit::Local {
        url.push_str(&format!("&vad_silence_threshold_secs={:.3}", o.vad_silence_secs.clamp(0.192, 3.0)));
    }
    if let Some(l) = &o.language {
        url.push_str(&format!("&language_code={l}"));
    }
    if o.zero_retention {
        url.push_str("&enable_logging=false");
    }
    Ok(url)
}

enum Out {
    Text(String),
    Close,
}

/// A commit we asked for.
struct Pending {
    speech_end: Option<Instant>,
    sent: Instant,
    /// Text already released from the partial for this segment (early release).
    early: Option<String>,
}

/// Resolved server addresses, looked up ahead of the first connection.
type AddrCache = Arc<Mutex<Option<(Vec<SocketAddr>, Instant)>>>;

pub struct ElevenBackend {
    opts: ElevenOpts,
    tx: Sender<Ev>,
    out: Option<Sender<Out>>,
    vad: Vad,
    buf: Vec<i16>,
    fed: u64,
    last_at: Option<Instant>,
    seg_has_speech: bool,
    awaiting: VecDeque<Pending>,
    partial: String,
    partial_changed: Option<Instant>,
    /// Arrival of the latest partial message, changed or not.
    partial_seen: Option<Instant>,
    /// Early release armed: our pause fired, waiting for a partial that covers speech end.
    early_wait: Option<Option<Instant>>,
    keyterms: Vec<String>,
    addrs: AddrCache,
}

impl ElevenBackend {
    pub fn new(opts: ElevenOpts, tx: Sender<Ev>) -> Result<Self, String> {
        endpoint(&opts)?;
        if api_key().is_none() {
            return Err(format!("{KEY_VAR} is not set (process or user environment)"));
        }
        let b = Self {
            opts,
            tx,
            out: None,
            vad: Vad::new(),
            buf: Vec::with_capacity(16_000),
            fed: 0,
            last_at: None,
            seg_has_speech: false,
            awaiting: VecDeque::new(),
            partial: String::new(),
            partial_changed: None,
            partial_seen: None,
            early_wait: None,
            keyterms: Vec::new(),
            addrs: Arc::new(Mutex::new(None)),
        };
        b.resolve_ahead();
        Ok(b)
    }

    /// DNS for the endpoint on a side thread, so the lookup (130 to 180 ms measured from
    /// India) is not part of the next connection.
    fn resolve_ahead(&self) {
        let Some(host) = endpoint(&self.opts).ok().and_then(|u| host_of(&u)) else {
            return;
        };
        let cache = Arc::clone(&self.addrs);
        let _ = std::thread::Builder::new().name("eleven-dns".into()).spawn(move || {
            if let Ok(a) = (host.as_str(), 443).to_socket_addrs() {
                let v: Vec<SocketAddr> = a.collect();
                if !v.is_empty() {
                    *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((v, Instant::now()));
                }
            }
        });
    }

    fn chunk_samples(&self) -> usize {
        (self.opts.chunk_ms.clamp(100, 1000) as usize) * SAMPLE_RATE as usize / 1000
    }

    fn send(&mut self, s: String) {
        if let Some(o) = &self.out
            && o.send(Out::Text(s)).is_err()
        {
            self.out = None;
        }
    }

    fn flush_audio(&mut self) {
        if !self.buf.is_empty() {
            let m = audio_message(&self.buf);
            self.buf.clear();
            self.send(m);
        }
    }

    fn frame_instant(&self, frame: u64) -> Option<Instant> {
        let at = self.last_at?;
        let behind = self.fed.saturating_sub(frame * FRAME as u64);
        at.checked_sub(Duration::from_secs_f64(behind as f64 / SAMPLE_RATE as f64))
    }

    fn speech_end(&self) -> Option<Instant> {
        self.vad.last_voiced_frame().and_then(|f| self.frame_instant(f))
    }

    fn commit(&mut self) -> Option<Heard> {
        self.flush_audio();
        let end = self.speech_end();
        self.awaiting.push_back(Pending {
            speech_end: end,
            sent: Instant::now(),
            early: None,
        });
        self.seg_has_speech = false;
        self.send(commit_message());
        if self.opts.early_release && !self.partial.is_empty() {
            self.early_wait = Some(end);
            return self.try_early();
        }
        None
    }

    /// Releases the partial as the clause if a partial message arrived late enough to have
    /// seen the end of speech (`cover_ms` after it: chunking plus the round trip).
    fn try_early(&mut self) -> Option<Heard> {
        let end = self.early_wait?;
        let seen = self.partial_seen?;
        let covered = match end {
            Some(e) => seen >= e + Duration::from_millis(self.opts.cover_ms),
            None => false,
        };
        if !covered || self.partial.is_empty() {
            return None;
        }
        self.early_wait = None;
        let text = self.partial.clone();
        let p = self.awaiting.back_mut()?;
        p.early = Some(text.clone());
        timing::event(
            "eleven_early_release",
            Instant::now(),
            json!({ "words": text.split_whitespace().count() }),
        );
        Some(Heard::Clause {
            text,
            cut: Cut::Pause,
            speech_end: end,
            stable_ms: None,
            early: true,
        })
    }
}

impl SpeechBackend for ElevenBackend {
    fn name(&self) -> &'static str {
        "elevenlabs"
    }

    fn start(&mut self) -> Result<(), String> {
        if self.out.is_some() {
            return Ok(());
        }
        let key = api_key().ok_or_else(|| format!("{KEY_VAR} is not set"))?;
        let url = endpoint(&self.opts)?;
        let (otx, orx) = mpsc::channel();
        let tx = self.tx.clone();
        let t0 = Instant::now();
        let addrs = self
            .addrs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(120))
            .map(|(a, _)| a);
        std::thread::Builder::new()
            .name("elevenlabs".into())
            .spawn(move || run_socket(&url, key, addrs, orx, tx, t0))
            .map_err(|e| e.to_string())?;
        // Fresh lookup for the next session.
        self.resolve_ahead();
        self.out = Some(otx);
        self.vad = Vad::new();
        self.fed = 0;
        self.buf.clear();
        self.seg_has_speech = false;
        self.awaiting.clear();
        self.partial.clear();
        self.partial_changed = None;
        self.partial_seen = None;
        self.early_wait = None;
        // Queued now, written as soon as the socket is open, ahead of the live audio.
        let step = self.chunk_samples();
        let mut left = self.opts.preroll_ms as usize * SAMPLE_RATE as usize / 1000;
        while left > 0 {
            let n = left.min(step);
            self.send(audio_message(&vec![0i16; n]));
            left -= n;
        }
        if !self.keyterms.is_empty() {
            let (m, _) = keyterms_message(&self.keyterms);
            self.send(m);
        }
        Ok(())
    }

    fn push(&mut self, pcm: &[f32], at: Instant) -> Vec<Heard> {
        let mut out = Vec::new();
        self.fed += pcm.len() as u64;
        self.last_at = Some(at);
        for e in self.vad.push(pcm) {
            let VadEvent::SpeechStart(f) = e;
            self.seg_has_speech = true;
            out.push(Heard::SpeechStart(self.frame_instant(f).unwrap_or(at)));
        }
        self.buf.extend(pcm.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16));
        if self.buf.len() >= self.chunk_samples() {
            self.flush_audio();
        }
        let need = if intent::is_stop(&self.partial) {
            self.opts.stop_pause_ms
        } else {
            self.opts.pause_ms
        };
        if matches!(self.opts.commit, Commit::Local | Commit::Both) && self.seg_has_speech && self.vad.silence_ms().unwrap_or(0) >= need {
            out.extend(self.commit());
        }
        if self.out.is_none() {
            out.push(Heard::Error("ElevenLabs connection is closed".into()));
        }
        out
    }

    fn stop(&mut self) -> Vec<Heard> {
        let mut out = Vec::new();
        if self.seg_has_speech {
            out.extend(self.commit());
        } else {
            self.flush_audio();
        }
        // Results for the last commit still arrive; the socket closes after a few seconds.
        if let Some(o) = self.out.take() {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(4));
                let _ = o.send(Out::Close);
            });
        }
        out
    }

    fn on_message(&mut self, msg: BackendMsg) -> Vec<Heard> {
        match msg {
            BackendMsg::Eleven(ServerMsg::Partial { text }) => {
                let now = Instant::now();
                let p = normalise(&text);
                if self.early_wait.is_some() {
                    // Waiting to release the pre-commit partial. Same words, or the same words
                    // with more on the end, still belong to that segment; anything else (empty
                    // after the commit landed, or new speech) means wait for the commit.
                    let extends = p.starts_with(self.partial.as_str())
                        && (p.len() == self.partial.len() || p.as_bytes().get(self.partial.len()) == Some(&b' '));
                    if !extends || p.is_empty() {
                        self.early_wait = None;
                    } else {
                        if p != self.partial {
                            self.partial = p;
                            self.partial_changed = Some(now);
                        }
                        self.partial_seen = Some(now);
                        return self.try_early().into_iter().collect();
                    }
                }
                self.partial_seen = Some(now);
                if p == self.partial {
                    return Vec::new();
                }
                self.partial = p;
                self.partial_changed = Some(now);
                vec![Heard::Partial(self.partial.clone())]
            }
            BackendMsg::Eleven(ServerMsg::Committed { text }) => {
                let now = Instant::now();
                // A commit we asked for, or one the server made on its own.
                let pending = self.awaiting.pop_front();
                if self.awaiting.is_empty() {
                    self.early_wait = None;
                }
                let asked = pending.is_some();
                let (speech_end, sent, early) = match pending {
                    Some(p) => (p.speech_end, Some(p.sent), p.early),
                    None => {
                        self.seg_has_speech = false;
                        (self.speech_end(), None, None)
                    }
                };
                let text = normalise(&text);
                timing::event(
                    "eleven_commit",
                    now,
                    json!({
                        "by": if asked { "client" } else { "server" },
                        "rtt_ms": sent.map(|s| ms(now.saturating_duration_since(s))),
                        "since_speech_end_ms": speech_end.map(|e| ms(now.saturating_duration_since(e))),
                        "early_matched": early.as_ref().filter(|_| !text.is_empty()).map(|e| same_words(e, &text)),
                    }),
                );
                self.partial.clear();
                self.partial_changed = None;
                let mut v = vec![Heard::Partial(String::new())];
                match early {
                    Some(released) if !text.is_empty() => v.push(Heard::Final { released, text }),
                    Some(_) => {}
                    None if !text.is_empty() => v.push(Heard::Clause {
                        text,
                        cut: Cut::Commit,
                        speech_end,
                        stable_ms: None,
                        early: false,
                    }),
                    None => {}
                }
                v
            }
            BackendMsg::Eleven(ServerMsg::Error { kind, error }) => vec![Heard::Error(format!("ElevenLabs {kind}: {error}"))],
            BackendMsg::Net(e) => {
                self.out = None;
                vec![Heard::Error(e)]
            }
            _ => Vec::new(),
        }
    }

    fn silence_ms(&self) -> u64 {
        self.vad.silence_ms().unwrap_or(0)
    }

    fn speaking(&self) -> bool {
        self.vad.speaking()
    }

    fn pending(&self) -> bool {
        !self.awaiting.is_empty()
    }

    fn set_keyterms(&mut self, terms: &[String]) -> Result<usize, String> {
        self.keyterms = terms.to_vec();
        let (m, n) = keyterms_message(terms);
        if self.out.is_some() {
            self.send(m);
        }
        Ok(n)
    }
}

/// Word-level equality, ignoring case and punctuation.
pub fn same_words(a: &str, b: &str) -> bool {
    let w = |s: &str| -> Vec<String> {
        s.split_whitespace()
            .map(|x| x.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').to_lowercase())
            .filter(|x| !x.is_empty())
            .collect()
    };
    w(a) == w(b)
}

fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    Some(rest.split(['/', '?', ':']).next()?.to_string())
}

fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 10_000.0).round() / 10.0
}

/// Socket thread: one connection, writes queued messages, reads with a short timeout.
fn run_socket(url: &str, key: String, addrs: Option<Vec<SocketAddr>>, rx: Receiver<Out>, tx: Sender<Ev>, t0: Instant) {
    use tungstenite::client::IntoClientRequest;
    use tungstenite::http::HeaderValue;
    use tungstenite::stream::MaybeTlsStream;
    use tungstenite::{Error, Message};

    let report = |s: String| {
        let _ = tx.send(Ev::Backend(BackendMsg::Net(s)));
    };
    let mut req = match url.into_client_request() {
        Ok(r) => r,
        Err(e) => return report(format!("ElevenLabs request: {e}")),
    };
    match HeaderValue::from_str(&key) {
        Ok(v) => {
            req.headers_mut().insert("xi-api-key", v);
        }
        Err(_) => return report("ElevenLabs key contains invalid characters".into()),
    }
    drop(key);
    // With addresses resolved ahead, connect to them directly; otherwise let tungstenite
    // resolve. Either way TCP_NODELAY is on, so a small commit message is not held back.
    let cached = addrs.and_then(|a| {
        a.iter().find_map(|x| {
            TcpStream::connect_timeout(x, Duration::from_secs(3))
                .ok()
                .filter(|s| s.set_nodelay(true).is_ok())
        })
    });
    let resolved_ahead = cached.is_some();
    let connected = match cached {
        Some(sock) => tungstenite::client_tls(req, sock).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(e) => e,
            tungstenite::HandshakeError::Interrupted(_) => Error::Io(std::io::ErrorKind::WouldBlock.into()),
        }),
        None => tungstenite::connect(req),
    };
    let mut ws = match connected {
        Ok((ws, _)) => ws,
        Err(Error::Http(resp)) => return report(format!("ElevenLabs refused the connection: HTTP {}", resp.status())),
        Err(e) => return report(format!("ElevenLabs connection failed: {e}")),
    };
    timing::event(
        "eleven_connected",
        Instant::now(),
        json!({ "connect_ms": ms(t0.elapsed()), "dns_ahead": resolved_ahead }),
    );
    let mut session_seen = false;
    let timeout = Some(Duration::from_millis(10));
    let _ = match ws.get_mut() {
        MaybeTlsStream::Plain(s) => s.set_read_timeout(timeout),
        MaybeTlsStream::Rustls(s) => s.get_mut().set_read_timeout(timeout),
        _ => Ok(()),
    };
    loop {
        loop {
            match rx.try_recv() {
                Ok(Out::Text(t)) => {
                    if let Err(e) = ws.send(Message::text(t)) {
                        return report(format!("ElevenLabs send failed: {e}"));
                    }
                }
                Ok(Out::Close) | Err(TryRecvError::Disconnected) => {
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    return;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        match ws.read() {
            Ok(Message::Text(t)) => {
                let m = parse(t.as_str());
                if !session_seen && matches!(m, Some(ServerMsg::SessionStarted { .. })) {
                    session_seen = true;
                    timing::event(
                        "eleven_session_started",
                        Instant::now(),
                        json!({ "since_start_ms": ms(t0.elapsed()) }),
                    );
                }
                if let Some(m) = m
                    && tx.send(Ev::Backend(BackendMsg::Eleven(m))).is_err()
                {
                    return;
                }
            }
            Ok(Message::Close(f)) => {
                return report(format!(
                    "ElevenLabs closed the session{}",
                    f.map(|f| format!(": {}", f.reason)).unwrap_or_default()
                ));
            }
            Ok(_) => {}
            Err(Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return report(format!("ElevenLabs connection lost: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_documented_partial() {
        // Example from the "transcripts and commit strategies" guide.
        let m = parse(r#"{"message_type": "partial_transcript", "text": "My phone number is 415", "turn_probability": 0.08}"#);
        assert_eq!(
            m,
            Some(ServerMsg::Partial {
                text: "My phone number is 415".into()
            })
        );
    }

    #[test]
    fn parses_committed_and_timestamps() {
        assert_eq!(
            parse(r#"{"message_type":"committed_transcript","text":"open settings"}"#),
            Some(ServerMsg::Committed {
                text: "open settings".into()
            })
        );
        let ts = r#"{"message_type":"committed_transcript_with_timestamps","text":"hi","language_code":"en","words":[{"text":"hi","start":0.1,"end":0.3,"type":"word","speaker_id":"s0","logprob":-0.1,"characters":["h","i"]}]}"#;
        assert_eq!(parse(ts), Some(ServerMsg::Committed { text: "hi".into() }));
    }

    #[test]
    fn parses_session_and_errors() {
        assert_eq!(
            parse(r#"{"message_type":"session_started","session_id":"abc","config":{"keepalive_interval_ms":null}}"#),
            Some(ServerMsg::SessionStarted { session_id: "abc".into() })
        );
        assert_eq!(
            parse(r#"{"message_type":"auth_error","error":"invalid key"}"#),
            Some(ServerMsg::Error {
                kind: "auth_error".into(),
                error: "invalid key".into()
            })
        );
        assert_eq!(
            parse(r#"{"message_type":"invalid_request","error":"bad","channel_index":0}"#),
            Some(ServerMsg::Error {
                kind: "invalid_request".into(),
                error: "bad".into()
            })
        );
        assert_eq!(
            parse(r#"{"message_type":"turn_resumed"}"#),
            Some(ServerMsg::Other("turn_resumed".into()))
        );
        assert_eq!(parse("not json"), None);
    }

    #[test]
    fn builds_client_messages() {
        let v: Value = serde_json::from_str(&audio_message(&[0, 1, -1])).unwrap();
        assert_eq!(v["message_type"], "input_audio_chunk");
        assert_eq!(v["audio_base_64"], "AAABAP//");
        assert_eq!(v["commit"], false);
        assert_eq!(v["sample_rate"], 16000);
        let c: Value = serde_json::from_str(&commit_message()).unwrap();
        assert_eq!((c["commit"].as_bool(), c["audio_base_64"].as_str()), (Some(true), Some("")));
        assert_eq!(b64(b"Man"), "TWFu");
        assert_eq!(b64(b"Ma"), "TWE=");
    }

    #[test]
    fn keyterms_skip_titles_and_content() {
        let outline = "window \"Quarterly report.docx - Word\" pid=1 focused\n  e1 button \"Save\"\n  e2 text \"Revenue grew by twelve percent in the third quarter\"\n  e3 combobox \"Choose your mode\" value=\"Light\"\n  e4 listitem \"Personalization\" selected";
        assert_eq!(
            keyterms_from_outline(outline, false),
            vec!["Save", "Choose your mode", "Personalization"]
        );
        assert!(keyterms_from_outline(outline, true).contains(&"Quarterly report.docx - Word".to_string()));
        let list = "w1 \"Inbox - Outlook\" OUTLOOK.EXE\nw2 \"Settings\" SystemSettings.exe";
        assert_eq!(keyterms_from_outline(list, false), vec!["OUTLOOK", "SystemSettings"]);
    }

    #[test]
    fn keyterm_limits() {
        let many: Vec<String> = (0..150).map(|i| format!("term{i}")).collect();
        assert_eq!(keyterms_message(&many).1, 100);
        let long: Vec<String> = (0..10).map(|_| "x".repeat(300)).collect();
        assert_eq!(keyterms_message(&long).1, 3);
    }

    #[test]
    fn endpoints() {
        let mut o = ElevenOpts {
            region: "in".into(),
            ..ElevenOpts::default()
        };
        let u = endpoint(&o).unwrap();
        assert!(u.starts_with("wss://api.in.residency.elevenlabs.io/v1/speech-to-text/realtime?model_id=scribe_v3_live&audio_format=pcm_16000&commit_strategy=manual"));
        assert!(u.contains("language_code=en") && !u.contains("enable_logging") && !u.contains("vad_silence"));
        o.commit = Commit::Both;
        o.vad_silence_secs = 0.1;
        let u = endpoint(&o).unwrap();
        assert!(u.contains("commit_strategy=vad") && u.contains("vad_silence_threshold_secs=0.192"));
    }
}
