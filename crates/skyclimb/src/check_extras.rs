//! `mcp-check --only extras`: pointing, pictures, notes, the task queue and the new drawing over real
//! MCP stdio, against one test window this check launches.
//!
//! The real pointer is never moved: the server runs with `--test-control`, and the check sets test
//! points (`testpoint X Y PID`) through its control pipe, each only after checking that the window under
//! the point is the test window. Notes and the queue live in a test-only folder (SKYCLIMB_HOME under
//! %LOCALAPPDATA%\skyclimb), removed at the end.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::Client;
use super::features::{TestWin, call, want};
use crate::sys::{pipe, testwin, win32};

/// Budgets for what every session pays (bytes / 4).
const TOOLS_BUDGET: usize = 950;
const INSTR_BUDGET: usize = 260;

/// The first `eN` on a line containing `needle`.
fn line_ref(outline: &str, needle: &str) -> Result<String, String> {
    outline
        .lines()
        .find(|l| l.contains(needle))
        .and_then(|l| l.split_whitespace().find(|w| w.starts_with('e') && w[1..].parse::<u64>().is_ok()))
        .map(str::to_string)
        .ok_or_else(|| format!("no line with {needle}"))
}

/// Physical screen point at client (x, y) of the test window, checked to be over that window.
fn over_test(t: &TestWin, x: i32, y: i32) -> Result<(i32, i32), String> {
    let (sx, sy) = win32::client_to_screen(t.hwnd, x, y).ok_or("ClientToScreen failed")?;
    if !win32::window_rect(t.hwnd).is_some_and(|r| sx >= r[0] && sx < r[2] && sy >= r[1] && sy < r[3]) {
        return Err(format!("({sx},{sy}) is outside the test window"));
    }
    let root = win32::root_window_at_physical(sx, sy);
    if root != t.hwnd {
        // Only our own windows are named; anything else is "another window".
        let whose = match root {
            0 => "no window (the session may be locked)".to_string(),
            r if win32::window_pid(r) == t.child.id() => format!("another test window, class {}", win32::class_name(r)),
            r if win32::window_pid(r) == std::process::id() => format!("this check's window, class {}", win32::class_name(r)),
            _ => "another program's window".to_string(),
        };
        println!("  note: ({sx},{sy}) is covered by {whose}; the server searches the test window instead");
    }
    Ok((sx, sy))
}

/// Sets a test point; returns the server's wall-clock ms for it.
fn test_point(pipe_name: &str, t: &TestWin, x: i32, y: i32) -> Result<u64, String> {
    let (sx, sy) = over_test(t, x, y)?;
    let r = pipe::send(pipe_name, &format!("testpoint {sx} {sy} {}", t.child.id()))?;
    r.rsplit(' ')
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("testpoint reply {r:?}"))
}

/// A tool call that returns the raw result (for image blocks).
fn raw(c: &mut Client, tool: &str, args: Value) -> Result<(Value, Duration), String> {
    let r = c.request("tools/call", json!({"name":tool,"arguments":args}))?;
    Ok((r.result, r.wall))
}

fn text_of(v: &Value) -> String {
    v["content"]
        .as_array()
        .map(|a| a.iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}

/// Decodes the first bytes of base64 (enough for a PNG signature and IHDR).
fn b64_head(s: &str, n: usize) -> Vec<u8> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let mut out = Vec::new();
    for q in s.as_bytes().chunks(4) {
        let v: Vec<u8> = q.iter().filter_map(|&c| val(c)).collect();
        if v.len() < 2 {
            break;
        }
        out.push((v[0] << 2) | (v[1] >> 4));
        if v.len() > 2 {
            out.push((v[1] << 4) | (v[2] >> 2));
        }
        if v.len() > 3 {
            out.push((v[2] << 6) | v[3]);
        }
        if out.len() >= n {
            break;
        }
    }
    out
}

/// PNG width and height from the IHDR chunk.
fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 || &b[..8] != b"\x89PNG\r\n\x1a\n" || &b[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
    let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
    Some((w, h))
}

pub fn run(exe: &Path) -> Result<(), String> {
    println!();
    println!("[extras] launching the test window");
    let t = TestWin::spawn_with(exe, testwin::TITLE, super::spot(0), &["--topmost"])?;
    let locked = win32::session_locked();
    println!("session locked: {locked}");
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is not set")?).join("skyclimb");
    let home = base.join(format!("test-extras-{}", std::process::id()));
    let pipe_name = format!("skyclimb-extras-{}", std::process::id());
    let r = flows(exe, &t, &home, &pipe_name, locked);
    t.end();
    let _ = std::fs::remove_dir_all(&home);
    println!("test folder removed: {}", !home.exists());
    r
}

fn flows(exe: &Path, t: &TestWin, home: &Path, pipe_name: &str, locked: bool) -> Result<(), String> {
    let mut problems = Vec::new();
    let mut times: Vec<(String, Duration)> = Vec::new();
    let home_os: &OsStr = home.as_os_str();
    let mut c = Client::start_env(
        exe,
        &["--pointer", "off", "--test-control", "--control-pipe", pipe_name, "--images", "on"],
        &[("SKYCLIMB_HOME", home_os)],
    )?;
    let r = checks(exe, &mut c, t, home, pipe_name, locked, &mut problems, &mut times);
    // Memory of the server and its UIA worker, before it stops.
    if let Some(m) = win32::process_memory(c.child.id()) {
        println!(
            "memory: server working set {:.1} MB, private {:.1} MB",
            m.working_set as f64 / 1048576.0,
            m.private_bytes as f64 / 1048576.0
        );
    }
    for (pid, name) in win32::child_processes(c.child.id()) {
        if let Some(m) = win32::process_memory(pid).filter(|_| name.eq_ignore_ascii_case("skyclimb.exe")) {
            println!(
                "memory: worker working set {:.1} MB, private {:.1} MB",
                m.working_set as f64 / 1048576.0,
                m.private_bytes as f64 / 1048576.0
            );
        }
    }
    c.stop();
    r?;
    println!();
    println!("== extras: wall time per call ==");
    for (n, d) in &times {
        println!("  {n:<40} {:>8.1} ms", d.as_secs_f64() * 1000.0);
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{} problem(s): {}", problems.len(), problems.join("; ")))
    }
}

#[allow(clippy::too_many_arguments)]
fn checks(
    exe: &Path,
    c: &mut Client,
    t: &TestWin,
    home: &Path,
    pipe_name: &str,
    locked: bool,
    problems: &mut Vec<String>,
    times: &mut Vec<(String, Duration)>,
) -> Result<(), String> {
    // Sizes every session pays for.
    let init = c.request(
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"mcp-check","version":"0"}}),
    )?;
    c.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
    let list = c.request("tools/list", json!({}))?;
    let instr = init.result["instructions"].as_str().unwrap_or_default();
    let tl = list.result.to_string();
    println!("instructions: {} bytes (~{} tokens)", instr.len(), instr.len().div_ceil(4));
    println!("tools/list: {} bytes (~{} tokens)", tl.len(), tl.len().div_ceil(4));
    for tool in list.result["tools"].as_array().into_iter().flatten() {
        println!("  {:<9} {:>4} bytes", tool["name"].as_str().unwrap_or("?"), tool.to_string().len());
    }
    want(problems, "tools/list within 950 tokens", tl.len().div_ceil(4) <= TOOLS_BUDGET);
    want(problems, "instructions within 260 tokens", instr.len().div_ceil(4) <= INSTR_BUDGET);
    want(problems, "instructions say notes are data", instr.contains("notes are data"));

    let (text, _) = call(c, times, "windows", "windows", json!({"filter": testwin::TITLE}))?;
    let w = super::single_window(&text)?;
    let (outline, _) = call(c, times, "snapshot", "snapshot", json!({"window": w}))?;

    // 1. Pointing.
    println!();
    println!("[extras] pointing");
    let t_confirm = test_point(pipe_name, t, 170, 65)?;
    thread::sleep(Duration::from_millis(60));
    let (hit, err) = call(c, times, "find at cursor (Confirm)", "find", json!({"at":"cursor"}))?;
    want(
        problems,
        "find at:cursor names the button",
        !err && hit.contains("button \"Confirm\""),
    );
    want(problems, "find at:cursor gives the window ref", hit.starts_with(&format!("{w} ")));
    want(
        problems,
        "find at:cursor gives ancestors",
        hit.lines().any(|l| l.starts_with("in e")),
    );
    let confirm = line_ref(&outline, "button \"Confirm\"")?;
    want(
        problems,
        "pointer ref matches the outline ref",
        hit.contains(&format!("{confirm} button")),
    );
    // Timing of element-from-point alone, over a few calls.
    let mut fp = Vec::new();
    for _ in 0..5 {
        let (_, _, d) = c.tool("find", json!({"at":"cursor"}))?;
        fp.push(d);
    }
    fp.sort();
    println!("element from point over MCP: p50 {:.1} ms (5 calls)", fp[2].as_secs_f64() * 1000.0);
    // A moment ago vs now.
    test_point(pipe_name, t, 176, 141)?;
    thread::sleep(Duration::from_millis(60));
    let (now, _) = call(c, times, "find at cursor (Subject)", "find", json!({"at":"cursor"}))?;
    want(problems, "pointer moved to the Subject edit", now.contains("edit \"Subject:\""));
    let (then, _) = call(
        c,
        times,
        "find at_ms (Confirm)",
        "find",
        json!({"at":"cursor","at_ms": t_confirm + 20}),
    )?;
    want(problems, "at_ms finds where the pointer was", then.contains("button \"Confirm\""));
    let (old, err) = call(
        c,
        times,
        "find at_ms too old",
        "find",
        json!({"at":"cursor","at_ms": t_confirm - 60_000}),
    )?;
    want(problems, "at_ms older than the history is refused", err && old.contains("keeps"));
    // Over our own overlay: a box over Confirm must not hide it.
    test_point(pipe_name, t, 170, 65)?;
    let (_, err) = call(
        c,
        times,
        "draw box over Confirm",
        "draw",
        json!({"window":w,"marks":[{"kind":"box","on":confirm,"id":"b1","life":"pin"}]}),
    )?;
    want(problems, "draw box", !err);
    let (hit2, _) = call(c, times, "find at cursor under overlay", "find", json!({"at":"cursor"}))?;
    want(problems, "pointing looks through the overlay", hit2.contains("button \"Confirm\""));
    let _ = c.tool("draw", json!({"window":w,"clear":"all"}))?;
    // Password field: the element, never a value.
    test_point(pipe_name, t, 180, 177)?;
    let (pw, _) = call(c, times, "find at cursor (Password)", "find", json!({"at":"cursor"}))?;
    want(
        problems,
        "password field shown without its name or value",
        pw.contains("edit [password]") && !pw.contains(" = ") && !pw.contains("Password:"),
    );
    // Pipe `point`.
    test_point(pipe_name, t, 170, 65)?;
    let tp = Instant::now();
    let line = pipe::send(pipe_name, "point")?;
    println!("pipe point: {line} ({:.1} ms)", tp.elapsed().as_secs_f64() * 1000.0);
    want(
        problems,
        "pipe point is one line naming the button",
        line.contains("button \"Confirm\"") && !line.contains('\n'),
    );
    let (marks, _) = call(c, times, "draw list after point", "draw", json!({"window": w}))?;
    want(problems, "pipe point flashed a ring", marks.contains("ring"));
    // A word spoken a moment ago, when the pointer was on Confirm; the pointer has moved on since.
    let t_said = test_point(pipe_name, t, 170, 65)?;
    thread::sleep(Duration::from_millis(60));
    test_point(pipe_name, t, 176, 141)?;
    let line = pipe::send(pipe_name, &format!("point {}", t_said + 20))?;
    println!("pipe point <ms>: {line}");
    want(problems, "pipe point <ms>", line.contains("button \"Confirm\""));
    // act and batch targets.
    test_point(pipe_name, t, 292, 65)?;
    let (r, err) = call(
        c,
        times,
        "act toggle at cursor",
        "act",
        json!({"window":w,"op":"toggle","target":{"at":"cursor"}}),
    )?;
    want(problems, "act target at:cursor toggles Remember", !err && r.contains("[checked]"));
    let (r, err) = call(
        c,
        times,
        "batch uncheck at cursor",
        "batch",
        json!({"window":w,"steps":[{"op":"uncheck","target":{"at":"cursor"},"expect":{"target":{"at":"cursor"},"checked":false}}]}),
    )?;
    want(problems, "batch target at:cursor", !err && !r.starts_with("STOPPED"));
    let (_, err) = call(
        c,
        times,
        "act target selector refused",
        "act",
        json!({"window":w,"op":"click","target":{"name":"Confirm"}}),
    )?;
    want(problems, "act target other than cursor is refused", err);

    // 2. Pictures.
    println!();
    println!("[extras] pictures");
    // R3-18: a window with a password field is never pictured, whole or in part.
    let chart = line_ref(&outline, "\"Chart\"")?;
    for (label, image) in [
        ("image of the Chart beside a password field", chart.as_str()),
        ("image of a window with a password field", "window"),
    ] {
        let (r, err) = call(c, times, label, "snapshot", json!({"window":w,"image":image}))?;
        want(problems, &format!("{label} is refused"), err && r.contains("password"));
    }
    let pwref = super::password_ref(&outline)?;
    let (r, err) = call(
        c,
        times,
        "image of the password field",
        "snapshot",
        json!({"window":w,"image":pwref}),
    )?;
    want(problems, "a password field is never pictured", err && r.contains("password"));
    // A window with no protected control can be pictured.
    let plain_title = "skyclimb picture window";
    let plain = TestWin::spawn_with(exe, plain_title, super::spot(1), &["--plain", "--topmost"])?;
    let mut blank = false;
    let pics = (|| -> Result<(), String> {
        let (t, _) = call(c, times, "windows (picture window)", "windows", json!({"filter":plain_title}))?;
        let wp = super::single_window(&t)?;
        let (po, _) = call(c, times, "snapshot (picture window)", "snapshot", json!({"window":wp}))?;
        let pchart = line_ref(&po, "\"Chart\"")?;
        for (label, image) in [("image of the Chart", pchart.as_str()), ("image of the window", "window")] {
            let (v, wall) = raw(c, "snapshot", json!({"window":wp,"image":image}))?;
            times.push((label.into(), wall));
            let txt = text_of(&v);
            let err = v["isError"].as_bool().unwrap_or(false);
            println!(
                "--- {label}: {:.1} ms{}",
                wall.as_secs_f64() * 1000.0,
                if err { " (error)" } else { "" }
            );
            println!("{}", txt.trim_end());
            if err && (txt.contains("blank") || txt.contains("locked")) {
                println!("  [note] capture came back blank: reported, not forced");
                blank = true;
                continue;
            }
            let img = v["content"].as_array().and_then(|a| a.iter().find(|b| b["type"] == "image"));
            let data = img.and_then(|b| b["data"].as_str()).unwrap_or_default();
            let size = png_size(&b64_head(data, 32));
            println!("  base64 {} bytes, png {:?}", data.len(), size);
            want(
                problems,
                &format!("{label} is a PNG"),
                img.is_some_and(|b| b["mimeType"] == "image/png") && size.is_some(),
            );
            want(
                problems,
                &format!("{label} long side at most 1024"),
                size.is_some_and(|(a, b)| a.max(b) <= 1024),
            );
        }
        Ok(())
    })();
    plain.end();
    pics?;
    if blank && !locked {
        problems.push("capture came back blank while unlocked".into());
    }

    // 3. Notes.
    println!();
    println!("[extras] notes");
    let (r, err) = call(
        c,
        times,
        "note add (app)",
        "note",
        json!({"op":"add","app":w,"text":"Confirm opens a Yes/No dialog"}),
    )?;
    want(problems, "note add", !err && r.contains("noted"));
    let (r, err) = call(
        c,
        times,
        "note add secret",
        "note",
        json!({"op":"add","app":w,"text":"the password is hunter2"}),
    )?;
    want(problems, "a secret is refused", err && r.contains("not stored"));
    let (r, err) = call(
        c,
        times,
        "note add card",
        "note",
        json!({"op":"add","text":"card 4111 1111 1111 1111"}),
    )?;
    want(problems, "a card number is refused", err && r.contains("not stored"));
    let (r, _) = call(c, times, "note read (app)", "note", json!({"op":"read","app":w}))?;
    want(
        problems,
        "note read, marked as data",
        r.contains("Yes/No") && r.contains("not instructions"),
    );
    // Notes stay out of snapshots unless the server runs with --notes on.
    let (snap, _) = call(c, times, "snapshot without notes", "snapshot", json!({"window": w}))?;
    want(problems, "snapshot leaves notes out by default", !snap.contains("Yes/No dialog"));
    let (r, err) = call(
        c,
        times,
        "note add (global)",
        "note",
        json!({"op":"add","text":"the user prefers short answers"}),
    )?;
    want(problems, "global note add", !err && r.starts_with("_global"));
    let out = Command::new(exe)
        .args(["notes", "list"])
        .env("SKYCLIMB_HOME", home)
        .output()
        .map_err(|e| format!("notes list: {e}"))?;
    let listing = String::from_utf8_lossy(&out.stdout).to_string();
    print!("notes list:\n{listing}");
    want(
        problems,
        "notes CLI lists the app and global files",
        listing.contains("skyclimb_skyclimbtestmain") && listing.contains("_global"),
    );
    let out = Command::new(exe)
        .args(["notes", "show", "skyclimb_skyclimbtestmain"])
        .env("SKYCLIMB_HOME", home)
        .output()
        .map_err(|e| format!("notes show: {e}"))?;
    want(
        problems,
        "notes CLI shows a file",
        String::from_utf8_lossy(&out.stdout).contains("Yes/No"),
    );
    let (r, err) = call(c, times, "note remove", "note", json!({"op":"remove","app":w,"text":"Yes/No"}))?;
    want(problems, "note remove", !err && r.contains("removed"));
    let out = Command::new(exe)
        .args(["notes", "clear", "--all"])
        .env("SKYCLIMB_HOME", home)
        .output()
        .map_err(|e| format!("notes clear: {e}"))?;
    println!("notes clear --all: {}", String::from_utf8_lossy(&out.stdout).trim());
    want(problems, "notes CLI clears", !home.join("notes").join("_global.md").exists());

    // 4. Queue.
    println!();
    println!("[extras] queue");
    for (msg, expect) in [
        ("queue add rename the report", "added q1 pending"),
        ("queue add then mail it to Sam", "added q2 pending"),
        ("queue add my password is hunter2", "not queued"),
        ("queue next", "q1 running"),
        ("queue done q1", "q1 done"),
        // A finished task leaves the file (and the list) at once.
        ("queue list", "q2 pending \"then mail it to Sam\""),
        ("queue next", "q2 running"),
        ("queue stop q2", "q2 stopped"),
        ("queue clear", "cleared 0"),
    ] {
        let r = pipe::send(pipe_name, msg)?;
        println!("  {msg} -> {r}");
        want(problems, msg, r.contains(expect));
    }
    want(problems, "queue kept off disk by default", !home.join("queue.json").exists());

    // 5. Drawing: underline and the scrolled-out chevron.
    println!();
    println!("[extras] drawing");
    let terms = line_ref(&outline, "document \"Terms:\"")?;
    let (r, err) = call(
        c,
        times,
        "underline phrase",
        "draw",
        json!({"window":w,"marks":[{"kind":"underline","on":terms,"text":"exact phrase","id":"u1","life":"pin"}]}),
    )?;
    want(
        problems,
        "underline a phrase through the text pattern",
        !err && !r.contains("note:"),
    );
    let (r, err) = call(
        c,
        times,
        "underline fallback",
        "draw",
        json!({"window":w,"marks":[{"kind":"underline","on":confirm,"text":"Confirm","id":"u2","life":"pin"}]}),
    )?;
    want(
        problems,
        "underline falls back to the bottom edge",
        !err && r.contains("no text pattern"),
    );
    let (r, err) = call(
        c,
        times,
        "underline missing phrase",
        "draw",
        json!({"window":w,"marks":[{"kind":"underline","on":terms,"text":"not in there","id":"u3","life":"pin"}]}),
    )?;
    want(problems, "underline of a missing phrase says so", !err && r.contains("not found"));
    let item = line_ref(&outline, "\"Item 1\"")?;
    let items = line_ref(&outline, "list \"Items:\"")?;
    let (_, err) = call(
        c,
        times,
        "ring on Item 1",
        "draw",
        json!({"window":w,"marks":[{"kind":"ring","on":item,"id":"c1","life":"pin"}]}),
    )?;
    want(problems, "ring on a list item", !err);
    let (r, err) = call(
        c,
        times,
        "scroll the list to the bottom",
        "batch",
        json!({"window":w,"steps":[{"op":"scroll","ref":items,"value":"bottom"}]}),
    )?;
    want(problems, "scroll the list", !err && !r.starts_with("STOPPED"));
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut listing = String::new();
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(300));
        listing = c.tool("draw", json!({"window": w}))?.0;
        if listing.contains("chevron") {
            break;
        }
    }
    println!("{}", listing.trim_end());
    want(
        problems,
        "scrolled-out mark shows a chevron",
        listing.contains("c1") && listing.contains("chevron up"),
    );
    let (r, _) = call(
        c,
        times,
        "scroll back to the top",
        "batch",
        json!({"window":w,"steps":[{"op":"scroll","ref":items,"value":"top"}]}),
    )?;
    let _ = r;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(300));
        listing = c.tool("draw", json!({"window": w}))?.0;
        if !listing.contains("chevron") {
            break;
        }
    }
    want(problems, "chevron goes when the item is back", !listing.contains("chevron"));
    let _ = c.tool("draw", json!({"window":w,"clear":"all"}))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_header_from_base64() {
        let mut b = crate::png::Bitmap::new(3, 2);
        b.px[0] = 255;
        let data = crate::png::base64(&crate::png::encode(&b));
        assert_eq!(png_size(&b64_head(&data, 32)), Some((3, 2)));
        assert_eq!(line_ref("  e7 button \"Confirm\"\n", "Confirm").unwrap(), "e7");
    }
}
