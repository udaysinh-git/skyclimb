//! Timing log: one JSON object per line in `%LOCALAPPDATA%\skyclimb\voice\timing.jsonl`.
//!
//! Every record has `t_ms` (milliseconds since this process started, monotonic), `unix_ms`,
//! `run` (process start in unix ms, to tell runs apart) and `ev`. Fields go through an allowlist:
//! numbers, booleans and nulls are kept; strings, lists and objects only under the keys in
//! `STR_KEYS` (names of paths, states and tools, never content). Transcript text (`text`) is
//! written only with `--debug-transcripts`; model replies, tool results, screen text and task text
//! never are.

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
/// In-process listener (end-to-end runs): every event, text included, as (name, ms, fields).
static OBSERVER: Mutex<Option<std::sync::mpsc::Sender<(String, f64, Value)>>> = Mutex::new(None);

/// Sends every later event to `tx` too, with transcript text whatever the log setting.
pub fn observe(tx: std::sync::mpsc::Sender<(String, f64, Value)>) {
    *OBSERVER.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
}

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

/// Keys whose string, list or object values are written: words the program chose, not content.
const STR_KEYS: &[&str] = &[
    "path",
    "class",
    "cut",
    "signal",
    "held",
    "reason",
    "how",
    "source",
    "tool",
    "tools",
    "event",
    "state",
    "backend",
    "stt",
    "input",
    "cmd",
    "kind",
    "id",
    "guide",
    "mode",
    "model",
    "after",
    "op",
    "mcp",
    "followed_by",
    "resolved",
    "why",
    "route",
    "gate",
    "process",
    "at",
    "thread",
];
/// Keys whose strings are free-form errors (a backend's message, a process's last line): only an
/// enumerated code is written, never the text.
const CODE_KEYS: &[&str] = &["detail", "note"];
/// Events whose `text` is what the user said or typed (written only with `--debug-transcripts`).
/// Every other event's `text` (spoken replies, screen text, engine answers) is never written.
const TEXT_EVENTS: &[&str] = &[
    "first_partial",
    "final_text",
    "clause_stable",
    "clause_released",
    "approval_unclear",
    "guide_command",
    "queued",
    "queue_start",
    "sent",
    "utterance",
    "route",
    "ignored_unaddressed",
];
/// Longest kept string.
const STR_MAX: usize = 160;

/// The enumerated code for a free-form error message.
pub fn error_code(s: &str) -> &'static str {
    let l = s.to_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| l.contains(x));
    if has(&["timed out", "timeout", "no reply in time", "in time"]) {
        "timeout"
    } else if has(&["not reachable", "cannot find", "not found", "no such"]) {
        "unreachable"
    } else if has(&["closed", "broken pipe", "disconnected", "connection"]) {
        "closed"
    } else if has(&["auth", "api key", "unauthor", "forbidden", "401", "403"]) {
        "auth"
    } else if has(&["not served by", "not paired"]) {
        "wrong_peer"
    } else if has(&["stopped", "stop"]) {
        "stopped"
    } else if has(&["refused", "denied", "not approved"]) {
        "refused"
    } else if has(&["dropped"]) {
        "dropped"
    } else if has(&["parse", "invalid", "json", "utf"]) {
        "bad_data"
    } else if has(&["network", "dns", "tls", "socket", "websocket"]) {
        "network"
    } else if has(&["device", "audio", "speaker"]) {
        "device"
    } else if s.trim().is_empty() {
        "none"
    } else {
        "other"
    }
}

fn keep(k: &str, v: Value) -> Option<Value> {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => Some(v),
        Value::String(s) if CODE_KEYS.contains(&k) => Some(Value::String(error_code(&s).into())),
        Value::Array(_) | Value::Object(_) if CODE_KEYS.contains(&k) => None,
        Value::String(s) if STR_KEYS.contains(&k) => Some(Value::String(s.chars().take(STR_MAX).collect())),
        Value::Array(_) | Value::Object(_) if STR_KEYS.contains(&k) => Some(v),
        _ => None,
    }
}

/// Writes one event stamped with `at`. `fields` must be a JSON object.
pub fn event(ev: &str, at: Instant, fields: Value) {
    if let Some(tx) = OBSERVER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = tx.send((ev.to_string(), ms(at), fields.clone()));
    }
    let mut m = Map::new();
    m.insert("t_ms".into(), json!((ms(at) * 10.0).round() / 10.0));
    m.insert("unix_ms".into(), json!(unix_ms()));
    m.insert("run".into(), json!(RUN.get().copied().unwrap_or(0)));
    m.insert("ev".into(), json!(ev));
    if let Value::Object(f) = fields {
        for (k, v) in f {
            let v = if (k == "text" || k == "ramble") && debug_transcripts() && TEXT_EVENTS.contains(&ev) {
                Some(v)
            } else {
                keep(&k, v)
            };
            if let Some(v) = v {
                m.insert(k, v);
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_allowed_fields_are_kept() {
        assert_eq!(keep("ms", json!(12.5)), Some(json!(12.5)));
        assert_eq!(keep("ok", json!(true)), Some(json!(true)));
        assert_eq!(keep("path", json!("approval_yes")), Some(json!("approval_yes")));
        assert_eq!(keep("reply", json!("the model said this")), None);
        assert_eq!(keep("text", json!("send the report")), None);
        assert_eq!(keep("name", json!("Delete all")), None);
        assert_eq!(keep("say", json!("click OK")), None);
        assert_eq!(
            keep("cmd", json!("x".repeat(500))).map(|v| v.as_str().unwrap().len()),
            Some(STR_MAX)
        );
    }

    #[test]
    fn errors_are_written_as_codes() {
        // MN-5: free-form error text never reaches the log.
        assert_eq!(keep("detail", json!("engine pipe: no reply in time")), Some(json!("timeout")));
        assert_eq!(
            keep("detail", json!("secret-sentinel 4111 in the stderr line")),
            Some(json!("other"))
        );
        assert_eq!(keep("note", json!("auth_error: invalid key")), Some(json!("auth")));
        assert_eq!(keep("detail", json!(null)), Some(json!(null)));
        assert_eq!(keep("detail", json!({"x": "y"})), None);
    }
}
