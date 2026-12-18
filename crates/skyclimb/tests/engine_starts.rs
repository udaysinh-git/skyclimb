//! The engine starts the way the pop-up starts it, and answers. A build whose paired engine died at
//! start (a session pipe made on a runtime without I/O) reached the owner once; this fails on that.
//!
//! Each case starts `skyclimb serve` paired (SKYCLIMB_PAIR in its environment, as the pop-up's MCP
//! config gives it), with no stop chord, UI Automation in process and confined to this test's own
//! process (SKYCLIMB_TEST_ONLY_PID), so it can act on nothing. It must answer MCP `initialize` on
//! stdio and a message on its control pipe. With `--sessions on`, a `skyclimb attach` session must
//! reach it too. No window is opened, read or changed.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const SECRET: &str = "0123456789abcdef0123456789abcdef";
const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"engine-starts","version":"1"}}}"#;

struct Kid(Child);

impl Drop for Kid {
    fn drop(&mut self) {
        // Closing stdin ends a serve or attach session; whatever is left goes.
        drop(self.0.stdin.take());
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            if let Ok(Some(_)) = self.0.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(args: &[&str]) -> Kid {
    let child = Command::new(env!("CARGO_BIN_EXE_skyclimb"))
        .args(args)
        .env("SKYCLIMB_PAIR", SECRET)
        .env("SKYCLIMB_TEST_ONLY_PID", std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start skyclimb");
    Kid(child)
}

/// Sends `initialize` and waits for the answer line. Err carries what the process said on stderr.
fn initialize(k: &mut Kid, within: Duration) -> Result<String, String> {
    let mut stdin = k.0.stdin.take().expect("stdin");
    stdin.write_all(format!("{INIT}\n").as_bytes()).map_err(|e| e.to_string())?;
    stdin.flush().map_err(|e| e.to_string())?;
    k.0.stdin = Some(stdin);
    let out = k.0.stdout.take().expect("stdout");
    let err = k.0.stderr.take().expect("stderr");
    let (tx, rx) = mpsc::channel::<Result<String, String>>();
    let tx2 = tx.clone();
    std::thread::spawn(move || {
        let mut line = String::new();
        let r = BufReader::new(out).read_line(&mut line);
        let _ = tx.send(match r {
            Ok(n) if n > 0 => Ok(line),
            _ => Err("stdout closed with no answer".into()),
        });
    });
    std::thread::spawn(move || {
        let lines: Vec<String> = BufReader::new(err).lines().map_while(Result::ok).collect();
        let _ = tx2.send(Err(format!("stderr: {}", lines.join(" | "))));
    });
    let first = rx.recv_timeout(within).map_err(|_| "no answer in time".to_string())?;
    match first {
        Ok(l) => Ok(l),
        // The process ended first: its stderr says why (or the answer may still be coming).
        Err(e) => match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(Ok(l)) => Ok(l),
            _ => Err(e),
        },
    }
}

/// One line to the control pipe and its reply (any reply proves the engine serves it).
fn control_round_trip(pipe: &str) -> Result<String, String> {
    let path = format!(r"\\.\pipe\{pipe}");
    let t = Instant::now();
    let mut f = loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
            Ok(f) => break f,
            Err(_) if t.elapsed() < Duration::from_secs(10) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("control pipe {path}: {e}")),
        }
    };
    f.write_all(b"status\n").map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(f).read_line(&mut line).map_err(|e| e.to_string())?;
    if line.trim().is_empty() {
        return Err("empty reply".into());
    }
    Ok(line)
}

fn serve_args(pipe: &str, sessions: bool) -> Vec<String> {
    let mut a: Vec<String> = [
        "serve",
        "--control-pipe",
        pipe,
        "--stop-key",
        "off",
        "--in-process",
        "--approvals",
        "bypass",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if sessions {
        a.extend(["--sessions".to_string(), "on".to_string()]);
    }
    a
}

#[test]
fn a_paired_engine_answers_mcp_and_its_control_pipe() {
    let pipe = format!("skyclimb-selftest-{}-a", std::process::id());
    let args = serve_args(&pipe, false);
    let mut engine = start(&args.iter().map(String::as_str).collect::<Vec<_>>());
    let init = initialize(&mut engine, Duration::from_secs(30)).expect("the paired engine answers initialize");
    assert!(init.contains("\"result\"") && init.contains("skyclimb"), "{init}");
    let reply = control_round_trip(&pipe).expect("the control pipe answers");
    assert!(!reply.is_empty());
}

#[test]
fn with_sessions_on_an_attached_session_reaches_the_same_engine() {
    let pipe = format!("skyclimb-selftest-{}-b", std::process::id());
    let args = serve_args(&pipe, true);
    let mut engine = start(&args.iter().map(String::as_str).collect::<Vec<_>>());
    let init = initialize(&mut engine, Duration::from_secs(30)).expect("the paired engine answers initialize");
    assert!(init.contains("\"result\""), "{init}");
    control_round_trip(&pipe).expect("the control pipe answers");
    let mut side = start(&["attach", "--control-pipe", &pipe]);
    let init = initialize(&mut side, Duration::from_secs(30)).expect("an attached session answers initialize");
    assert!(init.contains("\"result\"") && init.contains("skyclimb"), "{init}");
    drop(side);
    // The engine outlives a session that left.
    control_round_trip(&pipe).expect("the engine still answers after the attached session left");
}
