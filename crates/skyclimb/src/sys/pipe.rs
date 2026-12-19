//! The control pipe: a local named pipe for messages only the user can send (the voice pop-up's
//! `approve a7`, `deny a7`, `stop`, `mode guide`, `mode act`). Remote clients are rejected, the pipe's
//! default security lets only this user and administrators write, and each client's process image must
//! be on the allow list. The first instance is created with FILE_FLAG_FIRST_PIPE_INSTANCE, so nobody else
//! can own the name while the server runs; clients check that the server is skyclimb.exe from their own
//! folder. Each connection gets its own thread and a fresh instance waits for the next client (at most
//! `MAX_INSTANCES` at once).
//!
//! Framing and time limits: a message counts only when its newline has arrived; both ends work in
//! non-blocking mode with an absolute deadline on every read and write, so a peer that stops reading or
//! writing costs one connection thread for at most that long. A client that subscribes (`guide
//! subscribe`) keeps its connection and gets one JSON line per event through a bounded queue; one that
//! falls behind is cut off and reconnects. `stop` has a pipe of its own (`<name>-stop`), so a flood of
//! connections on the main pipe cannot keep it out.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, NAMED_PIPE_MODE,
    PIPE_NOWAIT, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, PeekNamedPipe, SetNamedPipeHandleState,
};
use windows::core::PCWSTR;

struct Pipe(HANDLE);

impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// SAFETY: a pipe handle may be used from any thread; only the serving thread uses it.
unsafe impl Send for Pipe {}

/// `\\.\pipe\<name>`.
pub fn path(name: &str) -> String {
    format!(r"\\.\pipe\{name}")
}

/// The stop pipe that goes with control pipe `name`.
pub fn stop_name(name: &str) -> String {
    format!("{name}-stop")
}

/// Answers one control message: (message, client image path) to the reply line. Called from one
/// thread per connection, so possibly from several at once.
pub type Handler = Box<dyn Fn(&str, &str) -> String + Send + Sync>;

/// A reply that starts with this keeps the connection open for events (the rest is the first line).
pub const SUBSCRIBE: &str = "\u{1}subscribe ";
/// Instances of the pipe at once: one for messages plus subscribers.
const MAX_INSTANCES: u32 = 16;
/// Lines a subscriber may have waiting before it is cut off.
const SUB_QUEUE: usize = 64;
/// Longest message line accepted.
const MAX_LINE: usize = 512;

static SUBS: std::sync::Mutex<Vec<std::sync::mpsc::SyncSender<String>>> = std::sync::Mutex::new(Vec::new());

/// Sends one line to every subscriber. One that went away, or whose queue is full, is dropped (its
/// connection then closes and the client subscribes again).
pub fn broadcast(line: &str) {
    if let Ok(mut v) = SUBS.lock() {
        v.retain(|tx| tx.try_send(line.to_string()).is_ok());
    }
}

fn create(wide: &[u16], first: bool) -> Option<Pipe> {
    let flags = if first {
        PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        PIPE_ACCESS_DUPLEX
    };
    let h = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            flags,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MAX_INSTANCES,
            BUFFER,
            BUFFER,
            0,
            None,
        )
    };
    (h != INVALID_HANDLE_VALUE && !h.is_invalid()).then_some(Pipe(h))
}

/// Puts a connected pipe end in non-blocking mode: reads and writes return at once, so every one can
/// keep a deadline.
fn nowait(h: HANDLE) -> bool {
    let mode = NAMED_PIPE_MODE(PIPE_READMODE_BYTE.0 | PIPE_NOWAIT.0);
    unsafe { SetNamedPipeHandleState(h, Some(&mode), None, None) }.is_ok()
}

/// Bytes waiting in the pipe, or None when the peer has gone.
fn available(h: HANDLE) -> Option<u32> {
    let mut n = 0u32;
    unsafe { PeekNamedPipe(h, None, 0, None, Some(&mut n), None) }.ok().map(|_| n)
}

/// The pipe's buffer each way.
const BUFFER: u32 = 1024;

/// Writes all of `bytes` by `deadline`, or fails. The handle must be in non-blocking mode. Each
/// write is at most one buffer: a larger non-blocking write is never taken in part, so a reply
/// longer than the buffer would never go.
fn write_by(h: HANDLE, bytes: &[u8], deadline: Instant) -> Result<(), String> {
    let mut at = 0;
    while at < bytes.len() {
        let mut w = 0u32;
        let end = (at + BUFFER as usize).min(bytes.len());
        match unsafe { WriteFile(h, Some(&bytes[at..end]), Some(&mut w), None) } {
            Ok(()) => at += w as usize,
            Err(e) if e.code() == ERROR_NO_DATA.to_hresult() => return Err("pipe closed".into()),
            Err(e) => return Err(e.to_string()),
        }
        if at < bytes.len() {
            if Instant::now() >= deadline {
                return Err("write timed out".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    Ok(())
}

/// One whole line (without its newline) by `deadline`. A line cut off by the peer leaving, by the
/// deadline or by the length limit is no message.
fn read_line_by(h: HANDLE, deadline: Instant) -> Result<String, String> {
    read_line_buf(h, deadline, &mut Vec::new(), MAX_LINE)
}

/// `read_line_by` for a stream of lines: bytes after the line stay in `got` for the next call.
fn read_line_buf(h: HANDLE, deadline: Instant, got: &mut Vec<u8>, max: usize) -> Result<String, String> {
    loop {
        if let Some(i) = got.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = got.drain(..=i).take(i).collect();
            return Ok(String::from_utf8_lossy(&line).trim_end_matches('\r').to_string());
        }
        if got.len() > max {
            return Err("line too long".into());
        }
        match available(h) {
            None => return Err("pipe closed before a whole line".into()),
            Some(0) => {
                if Instant::now() >= deadline {
                    return Err("read timed out".into());
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Some(n) => {
                let mut buf = vec![0u8; (n as usize).min(max + 1 - got.len().min(max))];
                let mut r = 0u32;
                unsafe { ReadFile(h, Some(&mut buf), Some(&mut r), None) }.map_err(|e| e.to_string())?;
                got.extend_from_slice(&buf[..r as usize]);
            }
        }
    }
}

/// Writes event lines to a subscriber until it goes away or falls behind.
fn stream(p: Pipe, first: String) {
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(SUB_QUEUE);
    if let Ok(mut v) = SUBS.lock() {
        v.push(tx);
    }
    let _ = std::thread::Builder::new().name("skyclimb-subscriber".into()).spawn(move || {
        let p = p;
        let write = |s: &str| write_by(p.0, format!("{s}\n").as_bytes(), Instant::now() + CLIENT_WAIT).is_ok();
        if write(&first) {
            // A heartbeat every few seconds notices a client that left without an event to write.
            loop {
                match rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(l) => {
                        if !write(&l) {
                            break;
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if !write("{\"event\":\"heartbeat\"}") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        unsafe {
            let _ = DisconnectNamedPipe(p.0);
        }
    });
}

/// How long a client has to send its message, and to read the reply before it is cut off.
const CLIENT_WAIT: Duration = Duration::from_secs(2);

/// Writes the reply by its deadline, then gives the client the rest of CLIENT_WAIT to read it and
/// close before disconnecting. (FlushFileBuffers would wait for a client that never reads.)
fn reply_and_close(p: &Pipe, reply: &str) {
    let deadline = Instant::now() + CLIENT_WAIT;
    if write_by(p.0, format!("{reply}\n").as_bytes(), deadline).is_ok() {
        while Instant::now() < deadline && available(p.0).is_some() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    unsafe {
        let _ = DisconnectNamedPipe(p.0);
    }
}

/// One connection: who it is, its message, the reply (or a subscription).
fn connection(p: Pipe, handle: &Handler, subscribe_ok: bool) {
    let mut pid = 0u32;
    let _ = unsafe { GetNamedPipeClientProcessId(p.0, &mut pid) };
    let image = super::win32::process_path(pid);
    let text = if nowait(p.0) {
        read_line_by(p.0, Instant::now() + CLIENT_WAIT).ok()
    } else {
        None
    };
    let Some(text) = text else {
        unsafe {
            let _ = DisconnectNamedPipe(p.0);
        }
        return;
    };
    let reply = handle(text.trim(), &image);
    match reply.strip_prefix(SUBSCRIBE) {
        Some(first) if subscribe_ok => stream(p, first.to_string()),
        Some(_) => reply_and_close(&p, "error: too many subscribers"),
        None => reply_and_close(&p, &reply),
    }
}

/// Creates the pipe (failing if the name is already taken) and serves it on a new thread. `handle`
/// gets each whole message line and the client's image path; its reply is written back. Each
/// connection is served on its own thread with time limits, so a client that connects and stays
/// silent (or never reads) cannot hold up the next one.
pub fn serve(name: &str, handle: Handler) -> Result<(), String> {
    let wide: Vec<u16> = path(name).encode_utf16().chain(std::iter::once(0)).collect();
    let pipe = create(&wide, true).ok_or_else(|| format!("pipe {} is taken or cannot be created", path(name)))?;
    let handle: std::sync::Arc<Handler> = std::sync::Arc::new(handle);
    std::thread::Builder::new()
        .name("skyclimb-control".into())
        .spawn(move || {
            let mut p = pipe;
            loop {
                let connected = unsafe { ConnectNamedPipe(p.0, None) };
                if let Err(e) = connected
                    && e.code() != ERROR_PIPE_CONNECTED.to_hresult()
                {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                // The next client gets a fresh instance at once; this one is served on its own thread.
                match create(&wide, false) {
                    Some(next) => {
                        let held = std::mem::replace(&mut p, next);
                        let h = handle.clone();
                        let spawned = std::thread::Builder::new()
                            .name("skyclimb-control-conn".into())
                            .spawn(move || connection(held, &h, true));
                        if spawned.is_err() {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                    None => {
                        // Every instance is busy: serve this one here, still bounded by CLIENT_WAIT,
                        // then make the instance wait again (it cannot be swapped for a fresh one).
                        connection_in_place(&p, &handle);
                    }
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Serves a connection on the listening instance itself (no fresh instance could be made), then
/// puts it back in blocking mode for the next ConnectNamedPipe.
fn connection_in_place(p: &Pipe, handle: &Handler) {
    let mut pid = 0u32;
    let _ = unsafe { GetNamedPipeClientProcessId(p.0, &mut pid) };
    let image = super::win32::process_path(pid);
    if nowait(p.0)
        && let Ok(text) = read_line_by(p.0, Instant::now() + CLIENT_WAIT)
    {
        let reply = handle(text.trim(), &image);
        let reply = if reply.starts_with(SUBSCRIBE) {
            "error: too many subscribers".to_string()
        } else {
            reply
        };
        reply_and_close(p, &reply);
    } else {
        unsafe {
            let _ = DisconnectNamedPipe(p.0);
        }
    }
    let mode = NAMED_PIPE_MODE(PIPE_READMODE_BYTE.0 | PIPE_WAIT.0);
    unsafe {
        let _ = SetNamedPipeHandleState(p.0, Some(&mode), None, None);
    }
}

/// The program at the other end of a server pipe handle (the client).
pub fn client_image(h: HANDLE) -> String {
    let mut pid = 0u32;
    if unsafe { GetNamedPipeClientProcessId(h, &mut pid) }.is_err() {
        return String::new();
    }
    super::win32::process_path(pid)
}

/// The program that serves the pipe a client handle is connected to.
pub fn server_image(h: HANDLE) -> String {
    let mut pid = 0u32;
    if unsafe { GetNamedPipeServerProcessId(h, &mut pid) }.is_err() {
        return String::new();
    }
    super::win32::process_path(pid)
}

/// Opens a pipe client handle. Between one client connecting and the server's next instance
/// listening there is a short gap that reports "all pipe instances are busy": that is retried
/// for up to a second.
pub fn open_retrying(path: &str) -> std::io::Result<std::fs::File> {
    let t = Instant::now();
    loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(path) {
            Err(e) if e.raw_os_error() == Some(231) && t.elapsed() < Duration::from_secs(1) => {
                std::thread::sleep(Duration::from_millis(5));
            }
            r => return r,
        }
    }
}

/// Opens the pipe and checks that the server is this build's own skyclimb.exe, so a program that
/// took the name first cannot collect approvals or swallow a stop.
fn open_checked(name: &str) -> Result<std::fs::File, String> {
    use std::os::windows::io::AsRawHandle;
    let f = open_retrying(&path(name)).map_err(|e| format!("open {}: {e}", path(name)))?;
    let server = server_image(HANDLE(f.as_raw_handle()));
    let want = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("skyclimb.exe").to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if server.to_lowercase() != want {
        return Err(format!("{} is not served by this build's skyclimb.exe", path(name)));
    }
    if !nowait(HANDLE(f.as_raw_handle())) {
        return Err("cannot set the pipe's mode".into());
    }
    Ok(f)
}

/// The pairing secret this process sends with every message (the pop-up's, or a check's).
static PAIR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Sets the pairing secret `send` and `subscribe` put in front of each message.
pub fn set_pair(secret: Option<String>) {
    if let Ok(mut p) = PAIR.lock() {
        *p = secret;
    }
}

/// `msg` with the pairing secret in front, when there is one.
fn framed(msg: &str) -> String {
    match PAIR.lock().ok().and_then(|p| p.clone()) {
        Some(s) => format!("@{s} {msg}\n"),
        None => format!("{msg}\n"),
    }
}

/// How long a client waits for the server: a little more than the server's own longest wait
/// (`point` may wait 1.5 s for a tool call).
const SERVER_WAIT: Duration = Duration::from_secs(4);

/// Client side, for `mcp-check`: one message, one reply line, within SERVER_WAIT.
pub fn send(name: &str, msg: &str) -> Result<String, String> {
    use std::os::windows::io::AsRawHandle;
    let f = open_checked(name)?;
    let h = HANDLE(f.as_raw_handle());
    let deadline = Instant::now() + SERVER_WAIT;
    write_by(h, framed(msg).as_bytes(), deadline)?;
    read_line_by(h, deadline).map(|s| s.trim().to_string())
}

/// `send` with a reply of up to `max` bytes (the screen store's scenes, for `mcp-check`).
#[allow(dead_code)]
pub fn send_long(name: &str, msg: &str, max: usize) -> Result<String, String> {
    use std::os::windows::io::AsRawHandle;
    let f = open_checked(name)?;
    let h = HANDLE(f.as_raw_handle());
    let deadline = Instant::now() + SERVER_WAIT;
    write_by(h, framed(msg).as_bytes(), deadline)?;
    read_line_buf(h, deadline, &mut Vec::new(), max).map(|s| s.trim().to_string())
}

/// Client side, for `mcp-check` and tools: sends `msg` (`guide subscribe`) and passes every line the
/// server writes to the returned channel until the pipe closes or goes quiet for longer than two
/// heartbeats.
pub fn subscribe(name: &str, msg: &str) -> Result<std::sync::mpsc::Receiver<String>, String> {
    use std::os::windows::io::AsRawHandle;
    let f = open_checked(name)?;
    write_by(HANDLE(f.as_raw_handle()), framed(msg).as_bytes(), Instant::now() + SERVER_WAIT)?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("pipe-subscriber".into())
        .spawn(move || {
            let h = HANDLE(f.as_raw_handle());
            let mut buf = Vec::new();
            while let Ok(l) = read_line_buf(h, Instant::now() + Duration::from_secs(12), &mut buf, 1 << 16) {
                if tx.send(l).is_err() {
                    break;
                }
            }
            drop(f);
        })
        .map_err(|e| e.to_string())?;
    Ok(rx)
}

/// Splits a pairing secret off a message: `@SECRET rest` gives (Some(SECRET), rest).
pub fn unframe(msg: &str) -> (Option<&str>, &str) {
    match msg.strip_prefix('@') {
        Some(r) => match r.split_once(' ') {
            Some((s, rest)) => (Some(s), rest.trim()),
            None => (Some(r), ""),
        },
        None => (None, msg),
    }
}

/// Constant-time comparison for the pairing secret.
pub fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_frames_round_trip() {
        assert_eq!(unframe("@abc stop"), (Some("abc"), "stop"));
        assert_eq!(unframe("@abc approve a1 ff"), (Some("abc"), "approve a1 ff"));
        assert_eq!(unframe("stop"), (None, "stop"));
        assert!(same_secret("abcd", "abcd"));
        assert!(!same_secret("abcd", "abce"));
        assert!(!same_secret("abc", "abcd"));
    }

    #[test]
    fn only_whole_lines_are_messages_and_slow_peers_time_out() {
        // A real pipe pair in this process: the client writes half a line and stops.
        let name = format!("skyclimb-test-frame-{}", std::process::id());
        let wide: Vec<u16> = path(&name).encode_utf16().chain(std::iter::once(0)).collect();
        let server = create(&wide, true).expect("pipe");
        let client = std::thread::spawn({
            let p = path(&name);
            move || {
                let f = open_retrying(&p).expect("open");
                use std::os::windows::io::AsRawHandle;
                assert!(nowait(HANDLE(f.as_raw_handle())));
                write_by(HANDLE(f.as_raw_handle()), b"approve a1 ff", Instant::now() + Duration::from_secs(1)).unwrap();
                std::thread::sleep(Duration::from_millis(400));
                drop(f);
            }
        });
        let _ = unsafe { ConnectNamedPipe(server.0, None) };
        assert!(nowait(server.0));
        let t = Instant::now();
        let r = read_line_by(server.0, Instant::now() + Duration::from_millis(200));
        assert!(r.is_err(), "half a line is no message: {r:?}");
        assert!(t.elapsed() < Duration::from_millis(390), "the read kept its deadline");
        client.join().unwrap();
        let r = read_line_by(server.0, Instant::now() + Duration::from_millis(500));
        assert!(r.is_err(), "the client left without a newline: {r:?}");
    }

    #[test]
    fn a_full_subscriber_queue_drops_the_subscriber() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<String>(SUB_QUEUE);
        SUBS.lock().unwrap().push(tx);
        for i in 0..SUB_QUEUE + 2 {
            broadcast(&format!("{i}"));
        }
        assert_eq!(rx.try_iter().count(), SUB_QUEUE);
        assert!(SUBS.lock().unwrap().is_empty(), "the subscriber that fell behind is gone");
    }
}
