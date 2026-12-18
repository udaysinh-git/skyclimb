//! Several Claude Code sessions, one engine. The pop-up runs one session per task in flight; the
//! first starts `skyclimb serve` over stdio as always, the others start `skyclimb attach`, a small
//! shim that joins the same engine through a named pipe (`<control pipe>-mcp`). So there is one UI
//! Automation worker, one overlay, one stop and one approval state however many sessions run.
//!
//! The engine runs one tool call at a time (the engine lock), so two tasks take turns between their
//! steps and never act at the same moment; the time they save is the model's thinking, which is most
//! of a turn.
//!
//! Who may join: the pipe rejects remote clients, the first instance is created with
//! FILE_FLAG_FIRST_PIPE_INSTANCE, the client's image must be skyclimb.exe from the engine's own
//! folder, and its first line must carry the pop-up's pairing secret. The shim checks the server's
//! image before it sends the secret, so a program that took the name first never gets it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use windows::Win32::Foundation::HANDLE;

/// Sessions joined at once besides the engine's own.
pub const MAX_JOINED: usize = 6;
/// How long a client has to say hello.
const HELLO_WAIT: Duration = Duration::from_secs(2);
/// Longest hello line.
const MAX_HELLO: u64 = 256;

/// The runtime `serve` and `attach` run on. Both timers and pipe I/O must be on: a named pipe made
/// on a runtime without I/O panics (an engine built that way died at start when paired).
pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build()
}

/// The hub pipe that goes with control pipe `control`.
pub fn pipe_name(control: &str) -> String {
    format!("{control}-mcp")
}

/// `hello <secret>` checked against `secret` (constant time).
pub fn hello_ok(line: &str, secret: &str) -> bool {
    line.trim_end_matches(['\r', '\n'])
        .strip_prefix("hello ")
        .is_some_and(|s| crate::sys::pipe::same_secret(s, secret))
}

/// The program allowed to join: skyclimb.exe next to this one, lower case like `process_path`.
pub fn shim_image() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn raw(h: std::os::windows::io::RawHandle) -> HANDLE {
    HANDLE(h)
}

/// Creates the hub's first pipe instance (fails if the name is taken). Must run inside the runtime.
pub fn create(name: &str) -> std::io::Result<NamedPipeServer> {
    ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(crate::sys::pipe::path(name))
}

pub type Reader = BufReader<tokio::io::ReadHalf<NamedPipeServer>>;
pub type Writer = tokio::io::WriteHalf<NamedPipeServer>;

/// Accepts sessions on `first` until the runtime ends. `serve` runs one MCP session on a connection
/// that passed the checks and returns when it ends.
pub async fn listen<F, Fut>(name: String, first: NamedPipeServer, secret: String, serve: F)
where
    F: Fn(Reader, Writer) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let serve = Arc::new(serve);
    let live = Arc::new(AtomicUsize::new(0));
    let path = crate::sys::pipe::path(&name);
    let mut server = first;
    loop {
        if server.connect().await.is_err() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = server.disconnect();
            continue;
        }
        // The next client gets a fresh instance at once; this one is served on its own task.
        let next = match ServerOptions::new().reject_remote_clients(true).create(&path) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("skyclimb: session pipe: {e}");
                let _ = server.disconnect();
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        let conn = std::mem::replace(&mut server, next);
        let (serve, live, secret) = (serve.clone(), live.clone(), secret.clone());
        tokio::spawn(async move {
            match admit(conn, &secret, &live).await {
                Ok((r, w)) => {
                    let n = live.fetch_add(1, Ordering::SeqCst) + 1;
                    eprintln!("skyclimb: a session joined ({n} joined)");
                    serve(r, w).await;
                    let n = live.fetch_sub(1, Ordering::SeqCst) - 1;
                    eprintln!("skyclimb: a session left ({n} joined)");
                }
                Err(e) => eprintln!("skyclimb: {e}"),
            }
        });
    }
}

/// One connection: who it is, its hello, then the session. Returns the halves ready for MCP, or why
/// it was turned away.
pub async fn admit(conn: NamedPipeServer, secret: &str, live: &Arc<AtomicUsize>) -> Result<(Reader, Writer), String> {
    use std::os::windows::io::AsRawHandle;
    let image = crate::sys::pipe::client_image(raw(conn.as_raw_handle()));
    if image.is_empty() || image != shim_image() {
        return Err("refused a client that is not skyclimb.exe from this folder".into());
    }
    let (r, mut w) = tokio::io::split(conn);
    let mut r = BufReader::new(r);
    let mut line = String::new();
    let said = tokio::time::timeout(HELLO_WAIT, (&mut r).take(MAX_HELLO).read_line(&mut line)).await;
    if !matches!(said, Ok(Ok(n)) if n > 0) || !hello_ok(&line, secret) {
        let _ = w.write_all(b"refused\n").await;
        return Err("refused a client without the pairing secret".into());
    }
    if live.load(Ordering::SeqCst) >= MAX_JOINED {
        let _ = w.write_all(b"full\n").await;
        return Err(format!("refused a session: {MAX_JOINED} already joined"));
    }
    w.write_all(b"ok\n").await.map_err(|e| e.to_string())?;
    Ok((r, w))
}

/// `skyclimb attach --control-pipe NAME`: joins the engine serving that control pipe and passes MCP
/// between stdin/stdout and the hub pipe until either side ends.
pub fn attach(control: &str) -> Result<(), String> {
    let secret = crate::sys::win32::take_env("SKYCLIMB_PAIR")
        .filter(|s| s.len() >= 16)
        .ok_or("attach needs the pop-up's pairing secret (SKYCLIMB_PAIR)")?;
    let rt = runtime().map_err(|e| e.to_string())?;
    let r = rt.block_on(async move {
        let path = crate::sys::pipe::path(&pipe_name(control));
        let t = std::time::Instant::now();
        let client = loop {
            match ClientOptions::new().open(&path) {
                Ok(c) => break c,
                // All instances busy (231) or not there yet (2): the engine may still be starting.
                Err(e) if matches!(e.raw_os_error(), Some(231) | Some(2)) && t.elapsed() < Duration::from_secs(10) => {
                    tokio::time::sleep(Duration::from_millis(50)).await
                }
                Err(e) => return Err(format!("cannot reach the engine at {path}: {e}")),
            }
        };
        {
            use std::os::windows::io::AsRawHandle;
            let server = crate::sys::pipe::server_image(raw(client.as_raw_handle()));
            if server != shim_image() {
                return Err(format!("{path} is not served by skyclimb.exe from this folder"));
            }
        }
        let (r, mut w) = tokio::io::split(client);
        w.write_all(format!("hello {secret}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut r = BufReader::new(r);
        let mut line = String::new();
        let got = tokio::time::timeout(Duration::from_secs(5), (&mut r).take(MAX_HELLO).read_line(&mut line)).await;
        if !matches!(got, Ok(Ok(_))) || line.trim() != "ok" {
            return Err(format!("the engine did not take this session: {}", line.trim()));
        }
        let up = pump(tokio::io::stdin(), w);
        let down = pump(r, tokio::io::stdout());
        tokio::select! {
            _ = up => {}
            _ = down => {}
        }
        Ok(())
    });
    // stdin's reader thread may still be blocked: do not wait for it.
    rt.shutdown_background();
    r
}

/// Copies `from` to `to`, flushing after every read, until either ends.
async fn pump<R, W>(mut from: R, mut to: W)
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match from.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if to.write_all(&buf[..n]).await.is_err() || to.flush().await.is_err() {
                    break;
                }
            }
        }
    }
    let _ = to.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The engine's runtime can make the session pipe and a client can reach it (a runtime without
    /// I/O panicked here and killed every paired engine at start).
    #[test]
    fn the_engine_runtime_serves_the_session_pipe() {
        let rt = runtime().unwrap();
        let name = format!("skyclimb-hubtest-{}", std::process::id());
        rt.block_on(async {
            let server = create(&name).expect("session pipe");
            let path = crate::sys::pipe::path(&name);
            let client = ClientOptions::new().open(&path).expect("client");
            server.connect().await.expect("connect");
            let (mut r, _w) = tokio::io::split(server);
            let (_cr, mut cw) = tokio::io::split(client);
            cw.write_all(b"hi\n").await.unwrap();
            let mut buf = [0u8; 3];
            r.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"hi\n");
            // The name is taken while it is served.
            assert!(create(&name).is_err());
        });
    }

    #[test]
    fn only_the_pairing_secret_says_hello() {
        let s = "0123456789abcdef0123";
        assert!(hello_ok("hello 0123456789abcdef0123\n", s));
        assert!(hello_ok("hello 0123456789abcdef0123\r\n", s));
        assert!(!hello_ok("hello 0123456789abcdef0124\n", s));
        assert!(!hello_ok("hello\n", s));
        assert!(!hello_ok("0123456789abcdef0123\n", s));
        assert!(!hello_ok("hello  0123456789abcdef0123\n", s));
        assert_eq!(pipe_name("skyclimb-voice-42"), "skyclimb-voice-42-mcp");
    }
}
