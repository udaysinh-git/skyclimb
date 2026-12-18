//! `mcp-check --only features`: approvals, stop, guide mode, desk, draw and the keyboard tools over real
//! MCP stdio, against two test windows this check launches. Nothing else is touched: desk ops name only
//! those windows, approvals go through this server's own control pipe, and synthetic input runs only
//! when the session is unlocked (the input crate's guard still checks the foreground).

use std::path::Path;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Client, find_ref, ms, single_window};
use crate::sys::{pipe, win32};

const TITLE_B: &str = "skyclimb test window B";

pub(super) struct TestWin {
    pub(super) child: Child,
    pub(super) hwnd: isize,
}

impl TestWin {
    pub(super) fn spawn(exe: &Path, title: &str, at: (i32, i32)) -> Result<TestWin, String> {
        TestWin::spawn_with(exe, title, at, &[])
    }

    /// `spawn` with more test-window flags.
    pub(super) fn spawn_with(exe: &Path, title: &str, at: (i32, i32), more: &[&str]) -> Result<TestWin, String> {
        let mut child = Command::new(exe)
            .args(["test-window", "--title", title, "--at", &format!("{},{}", at.0, at.1)])
            .args(more)
            .spawn()
            .map_err(|e| format!("spawn test-window: {e}"))?;
        let pid = child.id();
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(50));
            if let Some(h) = win32::top_level_windows().into_iter().find(|&h| {
                win32::window_pid(h) == pid
                    && win32::class_name(h) == crate::sys::testwin::MAIN_CLASS
                    && win32::title(h) == title
                    && win32::info(h).visible
            }) {
                return Ok(TestWin { child, hwnd: h });
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        Err(format!("test window {title:?} did not appear"))
    }

    pub(super) fn end(mut self) {
        if win32::is_window(self.hwnd) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

/// Timed tool call, printed. Returns (text, is_error).
pub(super) fn call(
    c: &mut Client,
    times: &mut Vec<(String, Duration)>,
    label: &str,
    tool: &str,
    args: Value,
) -> Result<(String, bool), String> {
    let (text, err, wall) = c.tool(tool, args)?;
    times.push((label.to_string(), wall));
    println!("--- {label}: {} ms{}", ms(wall), if err { " (error)" } else { "" });
    println!("{}", text.trim_end());
    Ok((text, err))
}

pub(super) fn init(c: &mut Client, print: bool) -> Result<(), String> {
    let init = c.request(
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"mcp-check","version":"0"}}),
    )?;
    c.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
    let list = c.request("tools/list", json!({}))?;
    if print {
        let instr = init.result["instructions"].as_str().unwrap_or_default();
        println!(
            "instructions: {} bytes, {} words (~{} tokens)",
            instr.len(),
            instr.split_whitespace().count(),
            instr.len().div_ceil(4)
        );
        let t = list.result.to_string();
        println!("tools/list: result {} bytes (~{} tokens)", t.len(), t.len().div_ceil(4));
        for tool in list.result["tools"].as_array().into_iter().flatten() {
            println!("  {:<9} {:>4} bytes", tool["name"].as_str().unwrap_or("?"), tool.to_string().len());
        }
    }
    Ok(())
}

fn approval_id(text: &str) -> Option<String> {
    let i = text.find("NEEDS_APPROVAL id=")? + "NEEDS_APPROVAL id=".len();
    Some(text[i..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect())
}

/// `[x,y,w,h]` of mark `id` from a `draw` listing.
fn mark_rect(list: &str, id: &str) -> Option<[i32; 4]> {
    let l = list.lines().find(|l| l.starts_with(&format!("{id} ")))?;
    let i = l.find(" at [")? + 5;
    let j = l[i..].find(']')? + i;
    let v: Vec<i32> = l[i..j].split(',').filter_map(|x| x.trim().parse().ok()).collect();
    (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
}

pub(super) fn want(problems: &mut Vec<String>, name: &str, ok: bool) {
    println!("  [{}] {name}", if ok { "ok" } else { "FAIL" });
    if !ok {
        problems.push(name.to_string());
    }
}

pub fn run(exe: &Path) -> Result<(), String> {
    println!();
    println!("[features] launching two test windows");
    let a = TestWin::spawn(exe, crate::sys::testwin::TITLE, super::spot(0))?;
    let b = match TestWin::spawn(exe, TITLE_B, super::spot(620)) {
        Ok(b) => b,
        Err(e) => {
            a.end();
            return Err(e);
        }
    };
    let locked = win32::session_locked();
    println!("session locked: {locked}");
    let pipe_name = format!("skyclimb-check-{}", std::process::id());
    let r = flows(exe, &a, &b, &pipe_name, locked);
    a.end();
    b.end();
    r
}

fn flows(exe: &Path, a: &TestWin, b: &TestWin, pipe_name: &str, locked: bool) -> Result<(), String> {
    let mut problems = Vec::new();
    let mut times: Vec<(String, Duration)> = Vec::new();
    let mut c = Client::start(
        exe,
        &[
            "--pointer",
            "instant",
            "--test-control",
            "--control-pipe",
            pipe_name,
            "--quiet-ms",
            "300",
            "--drag",
            "on",
            // These cases are the "Only the dangerous ones" level; bypass is switched on where a
            // case checks it.
            "--approvals",
            "ask",
        ],
    )?;
    let r = (|| -> Result<(), String> {
        init(&mut c, true)?;
        thread::sleep(Duration::from_millis(300));
        let (t, _) = call(
            &mut c,
            &mut times,
            "windows A",
            "windows",
            json!({"filter":crate::sys::testwin::TITLE}),
        )?;
        let wa = t
            .lines()
            .find(|l| l.contains(&format!("\"{}\"", crate::sys::testwin::TITLE)))
            .and_then(|l| l.split(' ').next())
            .ok_or("window A not listed")?
            .to_string();
        let (t, _) = call(&mut c, &mut times, "windows B", "windows", json!({"filter":TITLE_B}))?;
        let wb = single_window(&t)?;
        let (outline, _) = call(&mut c, &mut times, "snapshot A", "snapshot", json!({"window":wa}))?;
        let send = find_ref(&outline, "button", Some("Send"))?;
        let delete = find_ref(&outline, "button", Some("Delete"))?;
        let password = super::password_ref(&outline)?;

        // Approvals.
        println!("\n== approvals ==");
        let approvals = super::Approvals::start(pipe_name)?;
        let (t, _) = call(
            &mut c,
            &mut times,
            "act click Send (no approval)",
            "act",
            json!({"window":wa,"ref":send,"op":"click"}),
        )?;
        let id = approval_id(&t);
        want(&mut problems, "click Send asks for approval", id.is_some());
        let id = id.unwrap_or_default();
        let (t, _) = call(
            &mut c,
            &mut times,
            "act click Send, approval not given yet",
            "act",
            json!({"window":wa,"ref":send,"op":"click","approval":id}),
        )?;
        want(
            &mut problems,
            "retry without the user's approval says not approved",
            t.contains("not approved"),
        );
        let ev = approvals.event(&id).unwrap_or_default();
        println!("approval event: {ev}");
        want(
            &mut problems,
            "the approval event carries the engine's own fields",
            ev["op"] == "click"
                && ev["role"] == "button"
                && ev["name"] == "Send"
                && ev["window"].as_str().is_some_and(|w| w.contains("skyclimb test window"))
                && ev["nonce"].as_str().is_some_and(|n| n.len() == 16)
                && ev["expires"].as_u64().unwrap_or(0) > ev["wall"].as_u64().unwrap_or(u64::MAX),
        );
        let r = pipe::send(pipe_name, &format!("approve {id}"))?;
        want(
            &mut problems,
            "approve without the nonce is refused",
            r.contains("nonce") && !r.contains("approved"),
        );
        let r = pipe::send(pipe_name, &format!("approve {id} 0123456789abcdef"))?;
        want(
            &mut problems,
            "approve with a wrong nonce is refused",
            r.contains("nonce") && !r.contains(" approved"),
        );
        approvals.approve(pipe_name, &id)?;
        let (t, _) = call(
            &mut c,
            &mut times,
            "act click Send, approved",
            "act",
            json!({"window":wa,"ref":send,"op":"click","approval":id}),
        )?;
        want(
            &mut problems,
            "approved click runs",
            !t.contains("NEEDS_APPROVAL") && !t.contains("not approved") && t.contains("Sent"),
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "act click Send, approval reused",
            "act",
            json!({"window":wa,"ref":send,"op":"click","approval":id}),
        )?;
        want(
            &mut problems,
            "an approval is single use",
            t.contains("already used") || t.contains("NEEDS_APPROVAL"),
        );

        let (t, _) = call(
            &mut c,
            &mut times,
            "act click Delete",
            "act",
            json!({"window":wa,"ref":delete,"op":"click"}),
        )?;
        let id2 = approval_id(&t).unwrap_or_default();
        want(&mut problems, "click Delete asks", !id2.is_empty());
        approvals.approve(pipe_name, &id2)?;
        let (t, _) = call(
            &mut c,
            &mut times,
            "act click Send with Delete's approval",
            "act",
            json!({"window":wa,"ref":send,"op":"click","approval":id2}),
        )?;
        want(
            &mut problems,
            "approval for another target is void",
            t.contains("void") && !t.contains("Sent\n"),
        );

        let (t, _) = call(
            &mut c,
            &mut times,
            "batch set Subject, click Send, click Show later",
            "batch",
            json!({"window":wa,"steps":[
                {"op":"set","target":{"role":"edit","name":"Subject:"},"value":"hello"},
                {"op":"click","target":{"role":"button","name":"Send"}},
                {"op":"click","target":{"name":"Show later"}}
            ]}),
        )?;
        let id3 = approval_id(&t).unwrap_or_default();
        want(
            &mut problems,
            "batch stops at Send with step 1 reported",
            !id3.is_empty() && t.contains("step 2 of 3, 1 done"),
        );
        println!("pipe deny {id3}: {}", pipe::send(pipe_name, &format!("deny {id3}"))?);
        let (t, _) = call(
            &mut c,
            &mut times,
            "batch retried after deny",
            "batch",
            json!({"window":wa,"approval":id3,"steps":[{"op":"click","target":{"role":"button","name":"Send"}}]}),
        )?;
        want(&mut problems, "denied approval is not approved", t.contains("denied"));
        let (t, _) = call(
            &mut c,
            &mut times,
            "act type into password",
            "act",
            json!({"window":wa,"ref":password,"op":"type","value":"x"}),
        )?;
        want(
            &mut problems,
            "typing into a password field is refused",
            t.contains("password") && t.to_lowercase().contains("refused"),
        );
        println!("pipe status: {}", pipe::send(pipe_name, "status")?);

        // Stop.
        println!("\n== stop ==");
        let pn = pipe_name.to_string();
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(700));
            pipe::send(&pn, "stop")
        });
        let t0 = Instant::now();
        let (t, _) = call(
            &mut c,
            &mut times,
            "batch: long wait, stopped by control message",
            "batch",
            json!({"window":wa,"timeout_ms":20000,"steps":[
                {"op":"click","target":{"name":"Show later"}},
                {"op":"wait","until":{"text":"never shown"},"timeout_ms":15000},
                {"op":"click","target":{"name":"Hide late"}}
            ]}),
        )?;
        let stop_ms = t0.elapsed();
        let _ = stopper.join();
        want(
            &mut problems,
            "long batch halted: STOPPED by user, 1 step done",
            t.starts_with("STOPPED by user") && t.contains("1/3"),
        );
        println!(
            "  stop to result: {} ms after the batch started (stop sent at 700 ms)",
            stop_ms.as_millis()
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "next call after the stop",
            "batch",
            json!({"window":wa,"steps":[{"op":"click","target":{"name":"Hide late"}}]}),
        )?;
        want(
            &mut problems,
            "the stop holds: the next call is refused",
            t.contains("STOPPED by user"),
        );
        let (t, _) = call(&mut c, &mut times, "snapshot while stopped", "snapshot", json!({"window":wa}))?;
        want(&mut problems, "the stop holds for reads too", t.contains("STOPPED by user"));
        let r = crate::check::resume(pipe_name)?;
        println!("pipe resume: {r}");
        want(&mut problems, "resume ends the stop", r.starts_with("resumed g"));
        let (t, _) = call(
            &mut c,
            &mut times,
            "next call after resume",
            "batch",
            json!({"window":wa,"steps":[{"op":"click","target":{"name":"Hide late"}}]}),
        )?;
        want(
            &mut problems,
            "calls run again after resume",
            t.starts_with("DONE") || t.starts_with("VERIFIED"),
        );

        // Desk on the two test windows only.
        println!("\n== desk ==");
        let (t, _) = call(
            &mut c,
            &mut times,
            "desk snap A left",
            "desk",
            json!({"op":"snap","window":wa,"zone":"left"}),
        )?;
        want(&mut problems, "snap left", t.contains("left") && !t.contains("refused"));
        let (t, _) = call(
            &mut c,
            &mut times,
            "desk tile A B side by side",
            "desk",
            json!({"op":"tile","windows":[wa,wb],"layout":"side_by_side"}),
        )?;
        want(&mut problems, "tile", !t.contains("refused"));
        let (t, _) = call(
            &mut c,
            &mut times,
            "desk state B minimize",
            "desk",
            json!({"op":"state","window":wb,"state":"minimize"}),
        )?;
        want(&mut problems, "minimize", !t.contains("refused") && win32::is_minimized(b.hwnd));
        let (t, _) = call(&mut c, &mut times, "desk undo (minimize)", "desk", json!({"op":"undo"}))?;
        want(
            &mut problems,
            "undo restores",
            t.starts_with("restored") && !win32::is_minimized(b.hwnd),
        );
        let (t, _) = call(&mut c, &mut times, "desk undo (tile)", "desk", json!({"op":"undo"}))?;
        want(&mut problems, "undo tile", t.starts_with("restored"));
        let (t, _) = call(&mut c, &mut times, "desk focus A", "desk", json!({"op":"focus","window":wa}))?;
        want(
            &mut problems,
            "focus is verified when unlocked and refused when locked",
            if locked {
                t.contains("refused")
            } else {
                t.contains("verified") && win32::foreground() == a.hwnd
            },
        );
        let (t, _) = call(
            &mut c,
            &mut times,
            "desk apps filter charac",
            "desk",
            json!({"op":"apps","app":"charac"}),
        )?;
        want(&mut problems, "apps lists", t.contains("apps"));

        // Draw.
        println!("\n== draw ==");
        let (outline, _) = call(&mut c, &mut times, "snapshot A again", "snapshot", json!({"window":wa}))?;
        let send = find_ref(&outline, "button", Some("Send")).unwrap_or(send);
        let notes_ref = find_ref(&outline, "document", Some("Notes:")).or_else(|_| find_ref(&outline, "edit", Some("Notes:")))?;
        let (t, e) = call(
            &mut c,
            &mut times,
            "draw 5 marks",
            "draw",
            json!({"window":wa,"marks":[
                {"kind":"box","on":send,"text":"Send is here","life":"pin","id":"send"},
                {"kind":"ring","on":[10,10,60,30],"life":"pin"},
                {"kind":"arrow","on":delete,"tone":"warn"},
                {"kind":"step","on":notes_ref,"n":1},
                {"kind":"note","text":"Two windows side by side"}
            ]}),
        )?;
        want(&mut problems, "draw 5 marks", !e && t.contains("send box"));
        // Let the marks tracker start its own UIA client before measuring.
        thread::sleep(Duration::from_millis(600));
        let mem = win32::process_memory(c.child.id());
        if let Some(m) = &mem {
            println!(
                "  serve memory with pointer and 5 marks: working set {:.1} MB (peak {:.1}), private {:.1} MB",
                m.working_set as f64 / 1048576.0,
                m.peak_working_set as f64 / 1048576.0,
                m.private_bytes as f64 / 1048576.0
            );
        }
        for (pid, name) in win32::child_processes(c.child.id()) {
            if let Some(m) = win32::process_memory(pid).filter(|_| name.eq_ignore_ascii_case("skyclimb.exe")) {
                println!(
                    "  UIA worker {pid}: working set {:.1} MB, private {:.1} MB",
                    m.working_set as f64 / 1048576.0,
                    m.private_bytes as f64 / 1048576.0
                );
            }
        }
        let (t, e) = call(
            &mut c,
            &mut times,
            "draw on password field",
            "draw",
            json!({"window":wa,"marks":[{"kind":"box","on":password}]}),
        )?;
        want(&mut problems, "never on password fields", e && t.contains("password"));
        let (t, e) = call(
            &mut c,
            &mut times,
            "draw text asking for a code",
            "draw",
            json!({"window":wa,"marks":[{"kind":"label","on":send,"text":"Type the verification code here"}]}),
        )?;
        want(&mut problems, "refuses text asking for a code", e && t.contains("code"));
        let many: Vec<Value> = (0..13).map(|i| json!({"kind":"box","on":[i*10,0,8,8]})).collect();
        let (_, e) = call(&mut c, &mut times, "draw 13 marks", "draw", json!({"window":wa,"marks":many}))?;
        want(&mut problems, "limit of 12 marks", e);
        let (list, _) = call(&mut c, &mut times, "draw list", "draw", json!({"window":wa}))?;
        let before = mark_rect(&list, "send");
        let fa = win32::frame_bounds(a.hwnd).unwrap_or_default();
        let rs = skyclimb_winops::snap(a.hwnd, skyclimb_winops::Zone::Right);
        println!("  winops snap A right (outside MCP): {:?}", rs.status);
        thread::sleep(Duration::from_millis(250));
        let fb = win32::frame_bounds(a.hwnd).unwrap_or_default();
        let (list, _) = call(&mut c, &mut times, "draw list after the move", "draw", json!({"window":wa}))?;
        let after = mark_rect(&list, "send");
        let followed = match (before, after) {
            (Some(x), Some(y)) => x[0] - fa[0] == y[0] - fb[0] && x[1] - fa[1] == y[1] - fb[1] && fa != fb,
            _ => false,
        };
        println!("  mark send before {before:?} frame {fa:?}; after {after:?} frame {fb:?}");
        want(&mut problems, "anchored mark follows the moved window", followed);
        let _ = call(
            &mut c,
            &mut times,
            "batch show Late",
            "batch",
            json!({"window":wa,"steps":[
                {"op":"click","target":{"name":"Show later"}},
                {"op":"wait","until":{"target":{"role":"button","name":"Late"}}}
            ]}),
        )?;
        let (o2, _) = call(
            &mut c,
            &mut times,
            "find Late",
            "find",
            json!({"window":wa,"name":"Late","role":"button"}),
        )?;
        let late = find_ref(&o2, "button", Some("Late"))?;
        let _ = call(
            &mut c,
            &mut times,
            "draw pin on Late",
            "draw",
            json!({"window":wa,"marks":[{"kind":"box","on":late,"life":"pin","id":"late"}]}),
        )?;
        let (o3, _) = call(
            &mut c,
            &mut times,
            "find Hide late",
            "find",
            json!({"window":wa,"name":"Hide late"}),
        )?;
        let hide = find_ref(&o3, "button", Some("Hide late"))?;
        let (t1, _) = call(
            &mut c,
            &mut times,
            "act click Hide late",
            "act",
            json!({"window":wa,"ref":hide,"op":"click"}),
        )?;
        thread::sleep(Duration::from_millis(900));
        let (t2, _) = call(&mut c, &mut times, "draw list after Late went", "draw", json!({"window":wa}))?;
        want(
            &mut problems,
            "mark removed when its element is gone",
            (t1.contains("mark late gone") || t2.contains("mark late gone")) && !t2.contains("late box"),
        );
        let (t, _) = call(&mut c, &mut times, "draw clear all", "draw", json!({"window":wa,"clear":"all"}))?;
        want(&mut problems, "clear all", t.starts_with("cleared"));

        // Keyboard and mouse.
        println!("\n== keyboard and mouse ==");
        if locked {
            let (t, _) = call(
                &mut c,
                &mut times,
                "act type into empty Notes (ValuePattern)",
                "act",
                json!({"window":wa,"ref":notes_ref,"op":"type","value":"hi"}),
            )?;
            want(
                &mut problems,
                "type into an empty field sets it and reads back",
                t.contains("read back"),
            );
            let subject = find_ref(&outline, "edit", Some("Subject:"))?;
            let (t, _) = call(
                &mut c,
                &mut times,
                "act type into Subject while locked (needs keys)",
                "act",
                json!({"window":wa,"ref":subject,"op":"type","value":" there"}),
            )?;
            want(
                &mut problems,
                "typing that needs keys refuses cleanly while locked",
                t.contains("locked"),
            );
            let (t, _) = call(
                &mut c,
                &mut times,
                "act press ctrl+a while locked",
                "act",
                json!({"window":wa,"ref":subject,"op":"press","value":"ctrl+a"}),
            )?;
            want(&mut problems, "press refuses cleanly while locked", t.contains("locked"));
            crate::check::skip("live typing, press, drag and mouse fallback: the session is locked");
        } else {
            keyboard(&mut c, &mut times, &mut problems, &wa, pipe_name)?;
        }

        // Close B through approval.
        println!("\n== desk close ==");
        let (t, _) = call(&mut c, &mut times, "desk close B", "desk", json!({"op":"close","window":wb}))?;
        let id4 = approval_id(&t).unwrap_or_default();
        want(&mut problems, "desk close asks", !id4.is_empty());
        approvals.approve(pipe_name, &id4)?;
        let (t, _) = call(
            &mut c,
            &mut times,
            "desk close B approved",
            "desk",
            json!({"op":"close","window":wb,"approval":id4}),
        )?;
        thread::sleep(Duration::from_millis(300));
        want(&mut problems, "B closed", t.contains("closed") && !win32::is_window(b.hwnd));
        Ok(())
    })();
    c.stop();
    r?;

    // Guide mode, and a control client that is not allowed.
    println!("\n== guide mode ==");
    let gpipe = format!("{pipe_name}-guide");
    // A test run of its own (limited to the test window): the main check client holds the acting
    // engine's place outside test runs, and only one engine acts at a time.
    let only = std::ffi::OsString::from(a.child.id().to_string());
    let mut g = Client::start_env(
        exe,
        &["--pointer", "off", "--mode", "guide", "--control-pipe", &gpipe],
        &[("SKYCLIMB_TEST_ONLY_PID", only.as_os_str())],
    )?;
    let r = (|| -> Result<(), String> {
        init(&mut g, false)?;
        let (t, _) = call(
            &mut g,
            &mut times,
            "guide: windows",
            "windows",
            json!({"filter":crate::sys::testwin::TITLE}),
        )?;
        let wa = t
            .lines()
            .find(|l| l.contains("test window\""))
            .and_then(|l| l.split(' ').next())
            .ok_or("A not listed")?
            .to_string();
        let (o, _) = call(
            &mut g,
            &mut times,
            "guide: find Delete",
            "find",
            json!({"window":wa,"name":"Delete"}),
        )?;
        let del = find_ref(&o, "button", Some("Delete"))?;
        let (t, e) = call(
            &mut g,
            &mut times,
            "guide: act click",
            "act",
            json!({"window":wa,"ref":del,"op":"click"}),
        )?;
        want(&mut problems, "guide mode refuses act", e && t.contains("guide mode"));
        let (t, e) = call(
            &mut g,
            &mut times,
            "guide: desk snap",
            "desk",
            json!({"op":"snap","window":wa,"zone":"left"}),
        )?;
        want(&mut problems, "guide mode refuses desk", e && t.contains("guide mode"));
        let (_, e) = call(
            &mut g,
            &mut times,
            "guide: draw step",
            "draw",
            json!({"window":wa,"marks":[{"kind":"step","on":del,"n":1,"text":"Click Delete"}]}),
        )?;
        want(&mut problems, "guide mode draws", !e);
        let reply = pipe::send(&gpipe, "mode act").unwrap_or_else(|e| e);
        println!("pipe mode act from skyclimb.exe without --test-control: {reply}");
        want(
            &mut problems,
            "control client not on the allow list is refused",
            reply.starts_with("refused"),
        );
        Ok(())
    })();
    g.stop();
    r?;

    // Voice operations over the control pipe: a test run of its own, limited to window A, the way
    // the voice end-to-end check runs its engine (outside a test run the engine refuses
    // skyclimb.exe windows, the test windows included).
    if !locked {
        println!("\n== voice operations ==");
        let vpipe = format!("{pipe_name}-voice");
        let mut v = Client::start_env(
            exe,
            &[
                "--pointer",
                "instant",
                "--test-control",
                "--control-pipe",
                &vpipe,
                "--quiet-ms",
                "300",
            ],
            &[("SKYCLIMB_TEST_ONLY_PID", only.as_os_str())],
        )?;
        let r = (|| -> Result<(), String> {
            init(&mut v, true)?;
            let (t, _) = call(
                &mut v,
                &mut times,
                "voice: windows",
                "windows",
                json!({"filter":crate::sys::testwin::TITLE}),
            )?;
            let wa = t
                .lines()
                .find(|l| l.contains("test window\""))
                .and_then(|l| l.split(' ').next())
                .ok_or("A not listed")?
                .to_string();
            voice_ops(&mut v, &mut times, &mut problems, &wa, &vpipe)
        })();
        v.stop();
        r?;
    }
    println!("\n== features: wall time per call ==");
    for (n, d) in &times {
        println!("  {n:<48} {:>8} ms", ms(*d));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{} check(s) failed: {}", problems.len(), problems.join("; ")))
    }
}

/// Live keyboard and mouse: only with the session unlocked and window A brought to the front.
fn keyboard(
    c: &mut Client,
    times: &mut Vec<(String, Duration)>,
    problems: &mut Vec<String>,
    wa: &str,
    pipe_name: &str,
) -> Result<(), String> {
    let (t, _) = call(c, times, "desk focus A", "desk", json!({"op":"focus","window":wa}))?;
    if t.contains("refused") {
        crate::check::skip("live keyboard, typing, drag and mouse fallback: Windows kept another window in front; not forcing it");
        return Ok(());
    }
    let (o, _) = call(c, times, "snapshot A", "snapshot", json!({"window":wa}))?;
    let subject = find_ref(&o, "edit", Some("Subject:"))?;
    let notes = find_ref(&o, "document", Some("Notes:")).or_else(|_| find_ref(&o, "edit", Some("Notes:")))?;
    let (t, _) = call(
        c,
        times,
        "type into Subject",
        "act",
        json!({"window":wa,"ref":subject,"op":"type","value":"hello there"}),
    )?;
    want(problems, "type reads back", t.contains("read back"));
    let long = "The quick brown fox jumps over the lazy dog. ".repeat(6);
    let (t, _) = call(
        c,
        times,
        "type 270 chars into Notes (clipboard)",
        "act",
        json!({"window":wa,"ref":notes,"op":"type","value":long}),
    )?;
    want(problems, "long text via clipboard reads back", t.contains("read back"));
    // The field now holds text, so these 270 go through the keyboard, 16 characters a chunk.
    let (t, _) = call(
        c,
        times,
        "type 270 more chars into Notes (keyboard)",
        "act",
        json!({"window":wa,"ref":notes,"op":"type","value":long}),
    )?;
    want(
        problems,
        "270 characters typed by keyboard",
        !t.contains("refused") && !t.contains("failed") && !t.contains("unknown"),
    );
    let (t, _) = call(
        c,
        times,
        "press ctrl+a in Subject",
        "act",
        json!({"window":wa,"ref":subject,"op":"press","value":"ctrl+a"}),
    )?;
    want(problems, "press runs", !t.contains("refused") && !t.contains("failed"));
    let (t, _) = call(
        c,
        times,
        "press enter in Subject",
        "act",
        json!({"window":wa,"ref":subject,"op":"press","value":"enter"}),
    )?;
    want(problems, "enter in a form with Send asks", t.contains("NEEDS_APPROVAL"));
    let (t, _) = call(
        c,
        times,
        "batch drag pad to pad",
        "batch",
        json!({"window":wa,"steps":[{"op":"drag","target":{"name":"Drag me"},"to":{"name":"Drop here"},"expect":{"text":"Dropped"}}]}),
    )?;
    want(problems, "drag", t.starts_with("VERIFIED"));
    // The image inside "Tap pad" has no pattern of its own; the click goes by mouse to the button.
    let (o, _) = call(c, times, "snapshot A (tap pad)", "snapshot", json!({"window":wa}))?;
    let lines: Vec<&str> = o.lines().collect();
    let img = lines.iter().position(|l| l.contains("button \"Tap pad\"")).and_then(|i| {
        let ind = lines[i].len() - lines[i].trim_start().len();
        lines[i + 1..]
            .iter()
            .take_while(|l| l.len() - l.trim_start().len() > ind)
            .find_map(|l| {
                let (r, rest) = l.trim_start().split_once(' ')?;
                (r.starts_with('e') && rest.starts_with("image")).then(|| r.to_string())
            })
    });
    match img {
        Some(r) => {
            let (t, _) = call(
                c,
                times,
                "batch click the image in Tap pad (no pattern: mouse)",
                "batch",
                json!({"window":wa,"steps":[{"op":"click","ref":r,"expect":{"text":"Pad tapped"}}]}),
            )?;
            want(
                problems,
                "mouse fallback says clicked by mouse",
                t.starts_with("VERIFIED") && t.contains("clicked by mouse") && t.contains("Tap pad"),
            );
        }
        None => crate::check::skip("the mouse fallback: UI Automation shows no image inside Tap pad"),
    }
    // At "Only the dangerous ones", a pad that does nothing of its own has no owner: the click is
    // refused, nothing is sent.
    let (t, _) = call(
        c,
        times,
        "batch click pad (no owner)",
        "batch",
        json!({"window":wa,"steps":[{"op":"click","target":{"name":"Drag me"}}]}),
    )?;
    want(
        problems,
        "a click on a pad with no owner is refused at the ask level",
        t.contains("refused") && t.contains("does nothing of its own"),
    );
    // In bypass the click lands on the pad itself (a document page, a picture in a chat).
    let r = pipe::send(pipe_name, "approvals bypass").unwrap_or_else(|e| e);
    want(problems, "the level is set to bypass", r.contains("approvals bypass"));
    let (t, _) = call(
        c,
        times,
        "batch click pad (no owner, bypass)",
        "batch",
        json!({"window":wa,"steps":[{"op":"click","target":{"name":"Drag me"},"expect":{"text":"Pad clicked"}}]}),
    )?;
    want(
        problems,
        "bypass: a click on a pad with no owner goes by mouse to the pad",
        !t.contains("refused") && !t.contains("NEEDS_APPROVAL") && t.contains("clicked by mouse"),
    );
    let r = pipe::send(pipe_name, "approvals ask").unwrap_or_else(|e| e);
    want(problems, "the level is set back to ask", r.contains("approvals ask"));
    // Double and right click: mouse input on the click's owner, under the same rules.
    let (o, _) = call(c, times, "snapshot A (double click)", "snapshot", json!({"window":wa}))?;
    let pad = find_ref(&o, "button", Some("Tap pad"))?;
    let (t, _) = call(
        c,
        times,
        "act double click Tap pad",
        "act",
        json!({"window":wa,"ref":pad,"op":"click","value":"double"}),
    )?;
    want(
        problems,
        "double click goes by mouse to the owner",
        t.contains("double-clicked by mouse"),
    );
    let (t, _) = call(
        c,
        times,
        "act right click Tap pad",
        "act",
        json!({"window":wa,"ref":pad,"op":"click","value":"right"}),
    )?;
    want(
        problems,
        "right click goes by mouse to the owner",
        t.contains("right-clicked by mouse"),
    );
    let send = find_ref(&o, "button", Some("Send"))?;
    let (t, _) = call(
        c,
        times,
        "act double click Send",
        "act",
        json!({"window":wa,"ref":send,"op":"click","value":"double"}),
    )?;
    want(problems, "a double click on Send asks like a click", t.contains("NEEDS_APPROVAL"));
    let (t, _) = call(
        c,
        times,
        "act double click Drag me (no owner)",
        "batch",
        json!({"window":wa,"steps":[{"op":"click","target":{"name":"Drag me"},"value":"double"}]}),
    )?;
    want(
        problems,
        "a double click with no owner is refused",
        t.contains("refused") && t.contains("does nothing of its own"),
    );
    let (t, e) = call(
        c,
        times,
        "act click with a bad value",
        "act",
        json!({"window":wa,"ref":pad,"op":"click","value":"triple"}),
    )?;
    want(
        problems,
        "a click value other than double or right is an error",
        e || t.contains("bad click value"),
    );
    Ok(())
}

/// The pop-up's voice operations over the control pipe (`voiceops`): dictation into the focused
/// field and "scratch that", number hints, the grid, and approvals that only tighten. Each runs
/// through the act path; these check the guards around it.
fn voice_ops(
    c: &mut Client,
    times: &mut Vec<(String, Duration)>,
    problems: &mut Vec<String>,
    wa: &str,
    pipe_name: &str,
) -> Result<(), String> {
    println!("\n== voice operations (control pipe) ==");
    let (t, _) = call(c, times, "desk focus A (voice)", "desk", json!({"op":"focus","window":wa}))?;
    if t.contains("refused") {
        crate::check::skip("voice operations (dictation, numbers, grid): Windows kept another window in front; not forcing it");
        return Ok(());
    }
    let pipe = |m: &str| -> String {
        let r = pipe::send(pipe_name, m).unwrap_or_else(|e| e);
        println!("pipe {m}: {r}");
        r
    };
    let (o, _) = call(c, times, "snapshot A (voice)", "snapshot", json!({"window":wa}))?;
    let subject = find_ref(&o, "edit", Some("Subject:"))?;
    let notes = find_ref(&o, "document", Some("Notes:")).or_else(|_| find_ref(&o, "edit", Some("Notes:")))?;
    let password = super::password_ref(&o)?;
    let _ = call(c, times, "focus Subject", "act", json!({"window":wa,"ref":subject,"op":"focus"}))?;
    let fg = format!("fg={:x}", win32::foreground());
    let value_of = |c: &mut Client, times: &mut Vec<(String, Duration)>| -> String {
        call(c, times, "snapshot A (value)", "snapshot", json!({"window":wa}))
            .ok()
            .and_then(|(o, _)| o.lines().find(|l| l.contains("edit \"Subject:\"")).map(str::to_string))
            .unwrap_or_default()
    };

    // Dictation.
    let r = pipe(&format!("type {fg} :dictated words"));
    want(problems, "dictation types into the focused field", r.starts_with("status=ok"));
    want(
        problems,
        "the dictated words are there",
        value_of(c, times).contains("dictated words"),
    );
    let r = pipe(&format!("erase {fg} :99"));
    want(
        problems,
        "scratch more than the last chunk is refused",
        r.starts_with("status=refused"),
    );
    let r = pipe(&format!("erase {fg} :14"));
    want(problems, "scratch that erases the last chunk", r.starts_with("status=ok"));
    want(problems, "the chunk is gone", !value_of(c, times).contains("dictated"));
    let r = pipe(&format!("erase {fg} :3"));
    want(problems, "nothing left to scratch is refused", r.starts_with("status=refused"));
    let _ = pipe(&format!("type {fg} :more words"));
    let _ = call(c, times, "focus Notes", "act", json!({"window":wa,"ref":notes,"op":"focus"}))?;
    let r = pipe(&format!("erase {fg} :10"));
    want(
        problems,
        "scratch after focus moved erases nothing",
        r.starts_with("status=refused") && r.contains("focus moved"),
    );
    let _ = call(c, times, "focus password", "act", json!({"window":wa,"ref":password,"op":"focus"}))?;
    let r = pipe(&format!("type {fg} :secret"));
    want(
        problems,
        "dictation into a password field is refused",
        r.starts_with("status=refused") && r.contains("password"),
    );
    let r = pipe("type fg=1 :words");
    want(
        problems,
        "dictation for another front window does not run",
        r.starts_with("status=foreground"),
    );
    let r = pipe("type :words");
    want(
        problems,
        "dictation without fg does not run",
        r.starts_with("status=refused") || r.starts_with("status=failed"),
    );
    let _ = call(
        c,
        times,
        "focus Subject again",
        "act",
        json!({"window":wa,"ref":subject,"op":"focus"}),
    )?;

    // Number hints.
    let label_of = |name: &str| -> Option<String> {
        (1..=90).map(|n| n.to_string()).find(|n| {
            pipe::send(pipe_name, &format!("hints pick {fg} :what is|{n}"))
                .is_ok_and(|r| r.contains(&format!("\"{name}\"")) && r.starts_with("status=ok"))
        })
    };
    let r = pipe(&format!("hints show {fg}"));
    want(
        problems,
        "show numbers tags the window",
        r.starts_with("status=ok") && r.contains("hints shown"),
    );
    match label_of("Tap pad") {
        Some(n) => {
            let r = pipe(&format!("hints pick {fg} :click|{n}"));
            want(problems, "click N acts on that control", r.starts_with("status=ok"));
            let r = pipe(&format!("hints pick {fg} :click|{n}"));
            want(
                problems,
                "the numbers go after an action",
                r.starts_with("status=refused") && r.contains("not showing"),
            );
            let _ = pipe(&format!("hints show {fg}"));
            if let Some(n) = label_of("Tap pad") {
                let r = pipe(&format!("hints pick {fg} :double click|{n}"));
                want(
                    problems,
                    "double click N goes by mouse",
                    r.starts_with("status=ok") && r.contains("double-clicked by mouse"),
                );
            }
        }
        None => want(problems, "the Tap pad has a number", false),
    }
    let _ = pipe(&format!("hints show {fg}"));
    match label_of("Send") {
        Some(n) => {
            let r = pipe(&format!("hints pick {fg} :click|{n}"));
            want(problems, "click N on Send asks", r.starts_with("status=approval"));
            if let Some(id) = approval_id(&r) {
                let _ = pipe(&format!("deny {id}"));
            }
        }
        None => want(problems, "Send has a number", false),
    }
    let r = pipe(&format!("hints pick {fg} :click|400"));
    want(problems, "a number that is not shown is refused", r.starts_with("status=refused"));
    let r = pipe("hints hide");
    want(problems, "hide numbers", r.contains("hints hidden"));

    // The grid.
    let r = pipe(&format!("grid show {fg}"));
    want(problems, "show grid", r.starts_with("status=ok"));
    let r = pipe(&format!("grid pick {fg} :5"));
    want(
        problems,
        "grid narrows into a cell",
        r.starts_with("status=ok") && r.contains("grid 5"),
    );
    let r = pipe(&format!("grid pick {fg} :0"));
    want(problems, "grid cell 0 is refused", r.starts_with("status=refused"));
    let r = pipe(&format!("grid click {fg}"));
    want(
        problems,
        "a grid click is decided like any click (never an unknown outcome)",
        ["status=ok", "status=refused", "status=approval", "status=failed"]
            .iter()
            .any(|s| r.starts_with(s)),
    );
    if let Some(id) = approval_id(&r) {
        let _ = pipe(&format!("deny {id}"));
    }
    let r = pipe("grid hide");
    want(problems, "grid hidden after the click", r.contains("not showing"));

    // Approvals: the paired pop-up sets the owner's level at once, both ways (owner decision).
    let r = pipe("approvals bypass");
    want(problems, "the paired pop-up can set bypass", r.contains("approvals bypass"));
    let r = pipe("approvals ask");
    want(problems, "and set it back to ask", r.contains("approvals ask"));
    Ok(())
}
