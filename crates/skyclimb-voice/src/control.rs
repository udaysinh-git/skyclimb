//! The engine link: one-line messages to the `skyclimb serve` control pipe (`approve aN NONCE`,
//! `deny aN`, `stop`, `resume gN`, `mode guide|act`, `point <ms>`, `queue ...`, `status`).
//!
//! The server only accepts `skyclimb-voice.exe` from its own folder, and we only talk to a server
//! that is `skyclimb.exe` from our folder (checked on every connection), so a program that took the
//! pipe name first gets neither approvals nor stops. Our session's server is started with
//! `--control-pipe skyclimb-voice-<our pid>`, so the pop-up talks to its own server and never to one
//! a different Claude Code session started. Every message also carries this pop-up's pairing secret
//! (`@SECRET msg`), which the engine got through its environment when Claude Code started it.
//!
//! Every read and write has a deadline; a reply counts only when its newline has arrived.
//!
//! `stop` does not wait behind other messages: it goes out on its own connection at once, to the
//! engine's separate stop pipe first. A stop also drops every message still queued here.
//!
//! Messages go out in order on one worker thread; `point` may wait up to 1.5 s for a running tool
//! call, so nothing here runs on the audio path. Replies come back as `Ev::Control`.

use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use crate::app::Ev;

/// Where control messages go.
pub trait Link: Send {
    fn send(&mut self, line: &str) -> Result<String, String>;
}

/// How far one message got (R4-9). Only `Complete` carries the engine's answer. After a complete
/// write, anything short of a whole reply leaves it unknown whether the engine acted: such a
/// message is never retried and never handed to the model as "not done".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// Nothing of the message reached the engine.
    NotWritten(String),
    /// Some or all of the message was written; no whole reply came back.
    WrittenAwaitingReply(String),
    /// The engine's whole one-line reply.
    Complete(String),
}

/// Whether a send failed because no engine serves the pipe (it never started or it died), as
/// opposed to a slow or busy one.
pub fn engine_missing(err: &str) -> bool {
    err.starts_with("engine pipe not reachable") || err.contains("not served by skyclimb.exe")
}

/// The prefix of an error string for a message the engine may have acted on.
pub const UNKNOWN: &str = "unknown delivery: ";

impl Delivery {
    /// The reply, or an error string; `delivery_unknown` tells the two kinds of error apart.
    pub fn into_result(self) -> Result<String, String> {
        match self {
            Delivery::Complete(r) => Ok(r),
            Delivery::NotWritten(e) => Err(e),
            Delivery::WrittenAwaitingReply(e) => Err(format!("{UNKNOWN}{e}")),
        }
    }
}

/// The real pipe.
pub struct Pipe {
    pub name: String,
}

/// How long we wait for the engine to take a message and answer it (`point` may wait 1.5 s).
const SERVER_WAIT: Duration = Duration::from_secs(4);

/// Opens the engine's pipe and checks who serves it.
fn open_engine(name: &str) -> Result<std::fs::File, String> {
    let path = format!(r"\\.\pipe\{name}");
    // "All pipe instances are busy" lasts only until the server's next instance listens.
    let t = Instant::now();
    let f = loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
            Err(e) if e.raw_os_error() == Some(231) && t.elapsed() < Duration::from_secs(1) => {
                std::thread::sleep(Duration::from_millis(5));
            }
            r => break r.map_err(|e| format!("engine pipe not reachable ({e})"))?,
        }
    };
    let want = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("skyclimb.exe").to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let server = crate::sys::pipe_server_image(&f).to_lowercase();
    if server.is_empty() || server != want {
        return Err("the engine pipe is not served by skyclimb.exe from this folder".into());
    }
    if !crate::sys::pipe_nowait(&f) {
        return Err("cannot set the engine pipe's mode".into());
    }
    Ok(f)
}

/// Writes all of `bytes` by `deadline` (the handle is in non-blocking mode). On failure, says
/// whether any byte had gone out.
fn write_by(f: &mut std::fs::File, bytes: &[u8], deadline: Instant) -> Result<(), (String, bool)> {
    let mut at = 0;
    while at < bytes.len() {
        match f.write(&bytes[at..]) {
            Ok(n) => at += n,
            Err(e) if e.raw_os_error() == Some(232) => return Err(("engine pipe closed".into(), at > 0)),
            Err(e) => return Err((e.to_string(), at > 0)),
        }
        if at < bytes.len() {
            if Instant::now() >= deadline {
                return Err(("engine pipe: write timed out".into(), at > 0));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    Ok(())
}

/// One whole line by `deadline`; bytes after it stay in `got` for the next call.
fn read_line(f: &mut std::fs::File, deadline: Instant, got: &mut Vec<u8>, max: usize) -> Result<String, String> {
    loop {
        if let Some(i) = got.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = got.drain(..=i).take(i).collect();
            return Ok(String::from_utf8_lossy(&line).trim_end_matches('\r').to_string());
        }
        if got.len() > max {
            return Err("engine pipe: line too long".into());
        }
        match crate::sys::pipe_available(f) {
            None => return Err("engine pipe closed before a whole reply".into()),
            Some(0) => {
                if Instant::now() >= deadline {
                    return Err("engine pipe: no reply in time".into());
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Some(n) => {
                let mut buf = vec![0u8; (n as usize).min(max + 1 - got.len().min(max))];
                let r = f.read(&mut buf).map_err(|e| e.to_string())?;
                got.extend_from_slice(&buf[..r]);
            }
        }
    }
}

/// `msg` with our pairing secret in front.
pub fn framed(msg: &str) -> String {
    format!("@{} {msg}\n", crate::sys::pair_secret())
}

/// One message and its one-line reply on pipe `name`, within SERVER_WAIT.
pub fn exchange(name: &str, msg: &str) -> Delivery {
    exchange_up_to(name, msg, 4096)
}

/// `exchange` with a reply of up to `limit` bytes (the screen store's scene).
pub fn exchange_up_to(name: &str, msg: &str, limit: usize) -> Delivery {
    let mut f = match open_engine(name) {
        Ok(f) => f,
        Err(e) => return Delivery::NotWritten(e),
    };
    let deadline = Instant::now() + SERVER_WAIT;
    if let Err((e, some)) = write_by(&mut f, framed(msg).as_bytes(), deadline) {
        return if some {
            Delivery::WrittenAwaitingReply(e)
        } else {
            Delivery::NotWritten(e)
        };
    }
    match read_line(&mut f, deadline, &mut Vec::new(), limit) {
        Ok(r) => Delivery::Complete(r.trim().to_string()),
        Err(e) => Delivery::WrittenAwaitingReply(e),
    }
}

/// One message on its own connection, off the ordered worker (for `stop` and `cancel-task`,
/// which go to the engine's stop pipe first). The main pipe is tried only when nothing reached
/// the stop pipe: a message that may have arrived is never sent twice (R4-9).
pub fn send_now(name: &str, msg: &str) -> Delivery {
    if matches!(msg, "stop" | "cancel-task") {
        match exchange(&format!("{name}-stop"), msg) {
            Delivery::NotWritten(_) => {}
            d => return d,
        }
    }
    exchange(name, msg)
}

impl Link for Pipe {
    fn send(&mut self, msg: &str) -> Result<String, String> {
        exchange(&self.name, msg).into_result()
    }
}

/// Voice operations the stand-in received, in order (end-to-end checks read and clear it).
pub static STUB_SENT: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Test stand-in: answers like the engine would, without one.
#[derive(Default)]
pub struct Stub {
    next_q: u32,
    guide: bool,
}

impl Link for Stub {
    fn send(&mut self, msg: &str) -> Result<String, String> {
        let (cmd, rest) = msg.split_once(' ').unwrap_or((msg, ""));
        Ok(match cmd {
            "approve" => match rest.split_once(' ') {
                Some((id, _nonce)) => format!("{id} approved"),
                None => format!("{rest}: approve needs the request's nonce"),
            },
            "deny" => format!("{} denied", rest.split_whitespace().next().unwrap_or("")),
            "stop" => "stopped g1".into(),
            "cancel-task" => "cancelled g2".into(),
            "resume" => format!("resumed {rest}"),
            "launch" => format!("status=ok w2 {rest:?} \u{2190} launched {rest:?}"),
            "mode" => {
                self.guide = rest == "guide";
                format!("mode {rest}")
            }
            "status" => format!("mode {}", if self.guide { "guide" } else { "act" }),
            "point" => "w1 e5 button \"Stub target\"".into(),
            "key" => format!("status=ok VERIFIED 1/1 \u{b7} w1 / 1 \u{b7} press {rest}"),
            "scroll" => format!("status=ok VERIFIED 1/1 \u{b7} w1 / 1 \u{2713} scroll {rest}"),
            "guide" => format!("guide g1 {rest}"),
            "light" => format!("light {rest}"),
            // Voice operations: recorded for the end-to-end checks, answered as the engine does.
            "hints" | "grid" | "type" | "erase" => {
                STUB_SENT.lock().unwrap_or_else(|e| e.into_inner()).push(msg.to_string());
                let sub = rest.split_whitespace().next().unwrap_or("");
                match (cmd, sub) {
                    (_, "hide") => format!("{cmd} hidden"),
                    ("hints", "show") => "status=ok hints shown: 12 in w1".into(),
                    ("grid", "show") => "status=ok grid shown on w1".into(),
                    ("grid", "pick") => "status=ok grid 5".into(),
                    _ => format!("status=ok DONE 1/1 \u{b7} w1 / 1 \u{b7} {cmd}"),
                }
            }
            "approvals" => format!("approvals {rest}"),
            "peek" => "status=ok peeking".into(),
            "queue" => {
                let (sub, arg) = rest.split_once(' ').unwrap_or((rest, ""));
                match sub {
                    "add" => {
                        self.next_q += 1;
                        format!("added q{} pending {:?}", self.next_q, arg)
                    }
                    "done" => format!("{arg} done"),
                    "stop" => format!("{arg} stopped"),
                    _ => "ok".into(),
                }
            }
            _ => "unknown message".into(),
        })
    }
}

/// Sends control messages in order on a worker thread.
pub struct Control {
    tx: Option<Sender<(u64, u64, String)>>,
    /// Bumped by a stop: queued messages from before it are dropped, not sent.
    epoch: Arc<AtomicU64>,
    next: u64,
    /// For `urgent`: the pipe name and where replies go.
    pipe: Option<(String, Sender<Ev>)>,
}

impl Control {
    pub fn start(mut link: Box<dyn Link>, events: Sender<Ev>) -> Self {
        let (tx, rx) = mpsc::channel::<(u64, u64, String)>();
        let epoch = Arc::new(AtomicU64::new(0));
        let ep = epoch.clone();
        let ok = std::thread::Builder::new()
            .name("control".into())
            .spawn(move || {
                for (id, at_epoch, msg) in rx {
                    let t = Instant::now();
                    // Queued before a stop: never sent.
                    let reply = if at_epoch < ep.load(Ordering::SeqCst) {
                        Err("dropped by a stop".to_string())
                    } else {
                        link.send(&msg)
                    };
                    if events
                        .send(Ev::Control {
                            id,
                            msg,
                            reply,
                            sent: t,
                            at: Instant::now(),
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            })
            .is_ok();
        Self {
            tx: ok.then_some(tx),
            epoch,
            next: 1,
            pipe: None,
        }
    }

    /// The pipe link, with `urgent` messages on their own connections.
    pub fn pipe(name: &str, events: Sender<Ev>) -> Self {
        let mut c = Self::start(Box::new(Pipe { name: name.to_string() }), events.clone());
        c.pipe = Some((name.to_string(), events));
        c
    }

    /// A link that drops everything (no engine: `--no-brain`).
    pub fn none() -> Self {
        Self {
            tx: None,
            epoch: Arc::new(AtomicU64::new(0)),
            next: 1,
            pipe: None,
        }
    }

    /// A stop: every message still queued is dropped. Messages sent after this go out as usual.
    pub fn purge(&mut self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Like `send`, but on the pipe it does not wait behind queued messages (a slow `point` or
    /// `key` must not hold up a `stop`).
    pub fn urgent(&mut self, msg: impl Into<String>) -> u64 {
        let Some((name, events)) = self.pipe.clone() else {
            // No pipe (the stub link): queued, but marked so a purge right after (a stop purges
            // what was queued before it) does not drop it.
            let id = self.next;
            self.next += 1;
            let msg = msg.into();
            crate::timing::event(
                "control_sent",
                Instant::now(),
                serde_json::json!({ "id": id, "cmd": command_word(&msg), "urgent": true }),
            );
            if let Some(tx) = &self.tx {
                let _ = tx.send((id, u64::MAX, msg));
            }
            return id;
        };
        let id = self.next;
        self.next += 1;
        let msg = msg.into();
        crate::timing::event(
            "control_sent",
            Instant::now(),
            serde_json::json!({ "id": id, "cmd": command_word(&msg), "urgent": true }),
        );
        let _ = std::thread::Builder::new().name("control-urgent".into()).spawn(move || {
            let t = Instant::now();
            let reply = send_now(&name, &msg).into_result();
            let _ = events.send(Ev::Control {
                id,
                msg,
                reply,
                sent: t,
                at: Instant::now(),
            });
        });
        id
    }

    /// Queues a message; returns its id (matched in `Ev::Control`).
    pub fn send(&mut self, msg: impl Into<String>) -> u64 {
        let id = self.next;
        self.next += 1;
        let msg = msg.into();
        crate::timing::event(
            "control_sent",
            Instant::now(),
            serde_json::json!({ "id": id, "cmd": command_word(&msg) }),
        );
        if let Some(tx) = &self.tx {
            let _ = tx.send((id, self.epoch.load(Ordering::SeqCst), msg));
        }
        id
    }
}

/// Keeps a `guide subscribe` connection to the engine's pipe and passes each guide event on as
/// `Ev::Guide`. The server starts later than we do (Claude Code launches it), so it retries, and it
/// reconnects after the server restarts. Ends when the core goes away.
pub fn subscribe(name: String, events: Sender<Ev>) {
    let _ = std::thread::Builder::new().name("guide-events".into()).spawn(move || {
        let mut wait = Duration::from_millis(300);
        loop {
            let f = open_engine(&name);
            let Ok(mut f) = f else {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_secs(2));
                if events.send(Ev::GuideTick).is_err() {
                    return;
                }
                continue;
            };
            wait = Duration::from_millis(300);
            if write_by(&mut f, framed("guide subscribe").as_bytes(), Instant::now() + SERVER_WAIT).is_err() {
                continue;
            }
            let mut first = true;
            let mut buf = Vec::new();
            // A heartbeat comes every 5 s: a connection quiet for longer than two is gone.
            while let Ok(line) = read_line(&mut f, Instant::now() + Duration::from_secs(12), &mut buf, 1 << 16) {
                if first {
                    first = false;
                    crate::timing::event(
                        "guide_subscribed",
                        Instant::now(),
                        serde_json::json!({ "ok": line.contains("subscribed") }),
                    );
                    if !line.contains("subscribed") {
                        break;
                    }
                    continue;
                }
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                if v.get("event").and_then(|e| e.as_str()) == Some("heartbeat") {
                    if events.send(Ev::GuideTick).is_err() {
                        return;
                    }
                    continue;
                }
                if events.send(Ev::Guide(v, Instant::now())).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    });
}
/// The first two words of a message, for the log (`queue add`, `point`); task text stays out.
pub fn command_word(msg: &str) -> String {
    let mut w = msg.split_whitespace();
    match (w.next(), w.next()) {
        (Some("queue"), Some(sub)) => format!("queue {sub}"),
        (Some(c), Some(arg)) if matches!(c, "approve" | "deny" | "mode" | "guide" | "key" | "scroll" | "light") => format!("{c} {arg}"),
        (Some(c), _) => c.to_string(),
        _ => String::new(),
    }
}

/// Whether the engine's reply to `msg` says it did what was asked. Anything else, including a
/// reply that cannot be read, is a failure.
pub fn reply_ok(msg: &str, reply: &Result<String, String>) -> bool {
    let Ok(r) = reply else { return false };
    let mut w = msg.split_whitespace();
    match (w.next(), w.next()) {
        (Some("approve"), Some(id)) => r.trim() == format!("{id} approved"),
        (Some("deny"), Some(id)) => r.trim() == format!("{id} denied"),
        (Some("stop"), _) => r.starts_with("stopped"),
        (Some("cancel-task"), _) => r.starts_with("cancelled"),
        (Some("resume"), _) => r.starts_with("resumed g") || r == "not stopped",
        _ => {
            !r.starts_with("refused")
                && !r.starts_with("unknown")
                && !r.starts_with("bad ")
                && !r.starts_with("error")
                && !r.starts_with("STOPPED")
        }
    }
}

/// The status word a direct command's reply starts with (`status=ok ...`): ok, approval,
/// refused, stopped, foreground, busy, failed. None for a reply without one.
pub fn status_code(reply: &str) -> Option<&str> {
    reply.trim_start().strip_prefix("status=")?.split_whitespace().next()
}

/// R5-10: the status words the engine sends. Any other word is treated as an unknown delivery.
pub fn known_status(code: &str) -> bool {
    matches!(
        code,
        "ok" | "approval" | "refused" | "stopped" | "foreground" | "busy" | "failed" | "unknown"
    )
}

/// R5-10: the status words after which nothing ran and the model may try another way.
pub fn falls_back(code: &str) -> bool {
    matches!(code, "failed" | "busy")
}

/// A direct command again with the approval id the user granted. Voice operations carry their
/// payload after ` :`, so the id goes in front of it, among the options.
pub fn with_approval(cmd: &str, id: &str) -> String {
    match cmd.split_once(" :") {
        Some((opts, payload)) => format!("{opts} {id} :{payload}"),
        None => format!("{cmd} {id}"),
    }
}

/// A direct reply without its status word.
pub fn status_text(reply: &str) -> &str {
    match reply.trim_start().strip_prefix("status=") {
        Some(r) => r.split_once(' ').map_or("", |(_, rest)| rest),
        None => reply,
    }
}

/// A pipe error after some of the message was written: the engine may have acted on it.
pub fn delivery_unknown(err: &str) -> bool {
    err.starts_with(UNKNOWN)
}

/// The generation a resume reply names (`resumed g7`).
pub fn resume_generation(reply: &str) -> Option<u64> {
    reply.strip_prefix("resumed g")?.trim().parse().ok()
}

/// The generation a stop reply names (`stopped g7 ...`).
pub fn stop_generation(reply: &str) -> Option<u64> {
    let mut w = reply.split_whitespace();
    (w.next()? == "stopped").then_some(())?;
    w.next()?.trim_end_matches(',').strip_prefix('g')?.parse().ok()
}

/// The queue id in a reply such as `added q3 pending "..."`.
pub fn queue_id(reply: &str) -> Option<u32> {
    reply
        .split_whitespace()
        .find_map(|w| w.strip_prefix('q').and_then(|n| n.parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_and_parsing() {
        let mut s = Stub::default();
        let r = s.send("queue add rename the file").unwrap();
        assert_eq!(queue_id(&r), Some(1));
        assert_eq!(s.send("mode guide").unwrap(), "mode guide");
        assert_eq!(command_word("queue add secret text"), "queue add");
        assert_eq!(command_word("approve a7"), "approve a7");
        assert_eq!(command_word("point 1700000000000"), "point");
        // The nonce never reaches the log.
        assert_eq!(command_word("approve a7 00ff00ff00ff00ff"), "approve a7");
    }

    #[test]
    fn replies_must_say_what_was_asked() {
        let ok = |m: &str, r: &str| reply_ok(m, &Ok(r.to_string()));
        assert!(ok("approve a7 00ff", "a7 approved"));
        assert!(!ok("approve a7 00ff", "a7: wrong nonce"));
        assert!(!ok("approve a7 00ff", "a7 expired"));
        assert!(!ok("approve a7 00ff", "a8 approved"));
        assert!(!ok("approve a7 00ff", ""));
        assert!(ok("deny a7", "a7 denied"));
        assert!(!ok("deny a7", "unknown a7"));
        assert!(ok("stop", "stopped, 1 queued task(s) marked stopped"));
        assert!(!ok("stop", "refused: this program may not control skyclimb"));
        assert!(!reply_ok("stop", &Err("engine pipe not reachable".into())));
        assert!(!ok("key ctrl+s", "STOPPED by user (hotkey): nothing runs"));
    }

    #[test]
    fn typed_status_and_stop_generations() {
        assert_eq!(status_code("status=foreground not run: another window"), Some("foreground"));
        assert_eq!(status_text("status=foreground not run: another window"), "not run: another window");
        assert_eq!(status_code("VERIFIED 1/1"), None);
        assert_eq!(stop_generation("stopped g7, 1 queued task(s) marked stopped"), Some(7));
        assert_eq!(stop_generation("stopped g12"), Some(12));
        assert_eq!(stop_generation("not stopped"), None);
        assert!(framed("stop").starts_with('@') && framed("stop").ends_with(" stop\n"));
    }

    #[test]
    fn a_lost_reply_is_unknown_delivery() {
        // R3-14, R4-9: once any of the line was written, anything but a whole reply means the
        // step may have run, whatever the error said (a raw read failure included).
        for e in [
            "engine pipe: no reply in time",
            "engine pipe closed before a whole reply",
            "Access is denied. (os error 5)",
        ] {
            let r = Delivery::WrittenAwaitingReply(e.into()).into_result();
            assert!(delivery_unknown(r.as_ref().unwrap_err()), "{e}");
        }
        // Nothing was delivered: safe to report as not done.
        for e in ["engine pipe not reachable", "engine pipe closed", "reply"] {
            let r = Delivery::NotWritten(e.into()).into_result();
            assert!(!delivery_unknown(r.as_ref().unwrap_err()), "{e}");
        }
        assert_eq!(Delivery::Complete("ok".into()).into_result(), Ok("ok".into()));
        assert_eq!(status_code("status=unknown the click may have been delivered"), Some("unknown"));
        // R5-10: only the words that mean nothing ran hand the command to the model.
        assert!(known_status("failed") && falls_back("failed") && falls_back("busy"));
        assert!(!falls_back("refused") && !falls_back("stopped") && !falls_back("approval") && !falls_back("ok"));
        assert!(!known_status("partial") && !known_status(""));
        assert_eq!(resume_generation("resumed g7"), Some(7));
        assert_eq!(resume_generation("not stopped"), None);
    }

    #[test]
    fn a_stop_that_may_have_arrived_is_not_sent_again() {
        // R4-9: no stop pipe at all is NotWritten, so the main pipe is tried; both missing stays
        // NotWritten. (An unknown result on the stop pipe returns at once: see send_now.)
        let name = format!("skyclimb-test-none-{}", std::process::id());
        assert!(matches!(send_now(&name, "cancel-task"), Delivery::NotWritten(_)));
    }

    #[test]
    fn a_stop_drops_what_is_queued() {
        // HN-6: messages queued before a stop are never sent.
        struct Slow(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
        impl Link for Slow {
            fn send(&mut self, m: &str) -> Result<String, String> {
                std::thread::sleep(Duration::from_millis(50));
                self.0.lock().unwrap().push(m.to_string());
                Ok("ok".into())
            }
        }
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (tx, rx) = mpsc::channel();
        let mut c = Control::start(Box::new(Slow(sent.clone())), tx);
        c.send("key ctrl+s fg=1");
        c.send("scroll down fg=1");
        c.send("key enter fg=1");
        c.purge();
        c.send("queue stop q1");
        let mut n = 0;
        while n < 4 {
            if rx.recv_timeout(Duration::from_secs(2)).is_ok() {
                n += 1;
            } else {
                break;
            }
        }
        let s = sent.lock().unwrap().clone();
        assert!(s.len() <= 2, "at most the message already on its way went out: {s:?}");
        assert_eq!(s.last().map(String::as_str), Some("queue stop q1"));
        assert!(!s.iter().any(|m| m == "key enter fg=1"));
    }
}
