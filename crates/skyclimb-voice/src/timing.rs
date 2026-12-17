//! Timing log: one JSON object per line in `%LOCALAPPDATA%\skyclimb\voice\timing.jsonl`.
//!
//! Every record has `t_ms` (milliseconds since this process started, monotonic), `unix_ms`,
//! `run` (process start in unix ms, to tell runs apart) and `ev`. Transcript text is only written
//! when `--debug-transcripts` is on.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

struct Log {
    file: Option<File>,
    echo: bool,
}

static START: OnceLock<Instant> = OnceLock::new();
static RUN: OnceLock<u64> = OnceLock::new();
static LOG: Mutex<Log> = Mutex::new(Log { file: None, echo: false });
static DEBUG_TEXT: OnceLock<bool> = OnceLock::new();

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn init(debug_transcripts: bool, echo: bool) {
    START.get_or_init(Instant::now);
    RUN.get_or_init(unix_ms);
    let _ = DEBUG_TEXT.set(debug_transcripts);
    let path = crate::paths::timing_log();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut l = LOG.lock().unwrap_or_else(|e| e.into_inner());
    l.file = OpenOptions::new().create(true).append(true).open(&path).ok();
    l.echo = echo;
}

pub fn start() -> Instant {
    *START.get_or_init(Instant::now)
}

/// Milliseconds since process start for an instant.
pub fn ms(at: Instant) -> f64 {
    at.saturating_duration_since(start()).as_secs_f64() * 1000.0
}

pub fn debug_transcripts() -> bool {
    DEBUG_TEXT.get().copied().unwrap_or(false)
}

/// Writes one event stamped with `at`. `fields` must be a JSON object.
pub fn event(ev: &str, at: Instant, fields: Value) {
    let mut m = Map::new();
    m.insert("t_ms".into(), json!((ms(at) * 10.0).round() / 10.0));
    m.insert("unix_ms".into(), json!(unix_ms()));
    m.insert("run".into(), json!(RUN.get().copied().unwrap_or(0)));
    m.insert("ev".into(), json!(ev));
    if let Value::Object(f) = fields {
        for (k, v) in f {
            if (k == "text" || k == "reply") && !debug_transcripts() {
                continue;
            }
            m.insert(k, v);
        }
    }
    let line = Value::Object(m).to_string();
    let mut l = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if l.echo {
        eprintln!("[timing] {line}");
    }
    if let Some(f) = l.file.as_mut() {
        let _ = writeln!(f, "{line}");
    }
}
