//! `skyclimb` with no arguments (or `skyclimb up`) and `skyclimb doctor`.
//!
//! `up` checks what the voice pop-up needs (Claude Code present and logged in, the speech model,
//! the pop-up next to this exe), fetches the pinned speech model when it is missing (hash-checked,
//! with a progress line), then starts `skyclimb-voice`. The pop-up starts Claude Code, which starts
//! `skyclimb serve` (the engine and its overlay) as its MCP server. Everything runs in this process's
//! job object, so closing the console, Ctrl+C or quitting the pop-up ends all of it.
//!
//! `doctor` prints a short health report and the MCP registration for Claude Code, opencode and
//! Codex. It never logs in, never opens the microphone and starts no model.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::sys::win32;

fn exe_dir() -> Result<PathBuf, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(me.parent().map(Path::to_path_buf).unwrap_or_default())
}

fn voice_exe() -> Result<PathBuf, String> {
    let v = exe_dir()?.join("skyclimb-voice.exe");
    if v.is_file() {
        Ok(v)
    } else {
        Err(format!(
            "{} is missing. Keep skyclimb.exe and skyclimb-voice.exe in the same folder (the engine's control pipe accepts only the pop-up from its own folder).",
            v.display()
        ))
    }
}

/// `claude --version`, when Claude Code is on PATH.
fn claude_version() -> Option<String> {
    let o = Command::new("claude").arg("--version").output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// `claude auth status` exits 0 when logged in. Only detects; never logs in.
fn claude_logged_in() -> Option<bool> {
    Command::new("claude")
        .args(["auth", "status"])
        .output()
        .ok()
        .map(|o| o.status.success())
}

pub const HOTKEYS: &str = "  Ctrl+Alt+Space      talk (press again to stop listening)
  Ctrl+Alt+T          type an instruction instead
  Ctrl+Alt+Backspace  stop the agent now (Esc twice works too while listening)
  Ctrl+Alt+Y / N      answer yes or no when the agent asks before a risky step
  Ctrl+Alt+R          let the agent run again after a stop (or say resume)
  Right-click pop-up  quit (or Ctrl+C here)";

pub fn up(args: &[String]) -> Result<(), String> {
    let voice = voice_exe()?;
    let Some(v) = claude_version() else {
        return Err("Claude Code was not found on PATH. Install it from https://code.claude.com, run `claude` once to log in, then run `skyclimb` again.".into());
    };
    match claude_logged_in() {
        Some(true) => {}
        Some(false) => {
            return Err(format!(
                "Claude Code {v} is installed but not logged in. Run `claude` once and log in, then run `skyclimb` again."
            ));
        }
        None => eprintln!("skyclimb: could not read Claude Code's login state; trying anyway"),
    }
    println!("Claude Code {v}, logged in");
    // The speech model: `stt-check` reads the folder; `download-model --yes` fetches the pinned files,
    // checks their SHA-256 and prints progress.
    let check = Command::new(&voice).arg("stt-check").output().map_err(|e| e.to_string())?;
    if !String::from_utf8_lossy(&check.stdout).contains("installed: yes") {
        println!("Fetching the speech model (once; size and progress below)...");
        let ok = Command::new(&voice)
            .args(["download-model", "--yes"])
            .status()
            .map_err(|e| e.to_string())?
            .success();
        if !ok {
            return Err("the speech model download failed (see above); run `skyclimb up` again to retry".into());
        }
    } else {
        println!("speech model present");
    }
    if !win32::kill_children_on_exit() {
        eprintln!("skyclimb: could not create a job object; if this console is killed, quit the pop-up by hand");
    }
    println!("Starting the pop-up (it starts Claude Code, which starts the engine)...\n");
    // Hands-free by default: listening starts at once, no key needed. Keys are an option.
    println!(
        "Listening from the start: just speak. Say \"what can I say\" for the list, \"stop\" to stop the agent,\nor \"open settings\". The bar and the tray icon have the same menu.\n\nOptional keys (turn them off in Settings, Hotkeys, or run with --no-hotkeys):\n{HOTKEYS}\n"
    );
    // A pop-up that ends abnormally after running a while (a crash, not a startup error or a
    // quit) is started again, a few times at most, so one fault does not end the session.
    let mut restarts: Vec<std::time::Instant> = Vec::new();
    if args.iter().any(|a| a == "--bypass") || args.windows(2).any(|w| w[0] == "--approvals" && w[1] == "bypass") {
        println!(
            "Bypass is on: nothing asks before acting, and anything heard or shown on screen can steer it.\nSay \"ask me again\" to turn it off. \"Stop\" always stops.\n"
        );
    }
    // `--bypass` / `--approvals X` are saved by the first pop-up; a restarted one keeps whatever
    // the owner said since ("ask me again"), so they are not passed again.
    let mut args: Vec<String> = args.to_vec();
    loop {
        let started = std::time::Instant::now();
        let status = Command::new(&voice)
            .args(&args)
            .status()
            .map_err(|e| format!("could not start {}: {e}", voice.display()))?;
        args = without_approvals(&args);
        if status.success() {
            return Ok(());
        }
        restarts.retain(|t| t.elapsed() < std::time::Duration::from_secs(600));
        if !should_restart(started.elapsed(), restarts.len()) {
            return Err(format!("the pop-up exited with {status}"));
        }
        restarts.push(std::time::Instant::now());
        eprintln!("skyclimb: the pop-up stopped unexpectedly ({status}); starting it again");
    }
}

fn without_approvals(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--bypass" => {}
            "--approvals" => {
                it.next();
            }
            _ => out.push(a.clone()),
        }
    }
    out
}

/// Restart only a pop-up that ran for a while (an early exit is a setup problem a restart will
/// not fix), and at most three times in ten minutes.
fn should_restart(ran: std::time::Duration, recent: usize) -> bool {
    ran >= std::time::Duration::from_secs(10) && recent < 3
}

/// The MCP registration snippets, with this exe's path.
fn snippets(exe: &str) -> String {
    let j = exe.replace('\\', "\\\\");
    format!(
        "\
Claude Code (.mcp.json in a project, or `claude mcp add --scope user ...`):
  claude mcp add --transport stdio --scope user skyclimb -- \"{exe}\" serve
  {{ \"mcpServers\": {{ \"skyclimb\": {{ \"command\": \"{j}\", \"args\": [\"serve\"], \"alwaysLoad\": true }} }} }}
opencode (opencode.jsonc; older versions put servers directly under \"mcp\"):
  opencode mcp add skyclimb -- \"{exe}\" serve
  {{ \"mcp\": {{ \"servers\": {{ \"skyclimb\": {{ \"type\": \"local\", \"command\": [\"{j}\", \"serve\"] }} }} }} }}
Codex (~/.codex/config.toml):
  codex mcp add skyclimb -- \"{exe}\" serve
  [mcp_servers.skyclimb]
  command = '{exe}'
  args = [\"serve\"]
  tool_timeout_sec = 60
"
    )
}

pub fn doctor(args: &[String]) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    println!("skyclimb {}", env!("CARGO_PKG_VERSION"));
    let mut bad = false;
    // UI Automation: the worker process starts and answers.
    match crate::sys::uia::Worker::spawn(2000, 2000) {
        Ok(w) => {
            drop(w);
            println!("ok       UI Automation worker starts");
        }
        Err(e) => {
            bad = true;
            println!("missing  UI Automation worker: {e}");
        }
    }
    if win32::session_locked() {
        println!("note     the session is locked: the engine reads nothing until it is unlocked");
    }
    // The rest is the pop-up's side: model, microphone (by name only), hotkeys, Claude Code, layout.
    match voice_exe() {
        Ok(v) => {
            let s = Command::new(&v).arg("doctor").args(args).status().map_err(|e| e.to_string())?;
            bad |= !s.success();
        }
        Err(e) => {
            bad = true;
            println!("missing  voice pop-up: {e}");
        }
    }
    println!("\nUse the engine from another agent (no pop-up needed):");
    print!("{}", snippets(&me.display().to_string()));
    if bad {
        return Err("some checks failed (see above)".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restarted_popup_does_not_get_the_approvals_flags_again() {
        let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(without_approvals(&v("--bypass --no-hotkeys")), v("--no-hotkeys"));
        assert_eq!(
            without_approvals(&v("--approvals strict --debug-transcripts")),
            v("--debug-transcripts")
        );
    }

    #[test]
    fn a_crashed_popup_is_restarted_a_few_times() {
        use std::time::Duration;
        assert!(should_restart(Duration::from_secs(35), 0));
        assert!(should_restart(Duration::from_secs(35), 2));
        assert!(!should_restart(Duration::from_secs(35), 3));
        assert!(!should_restart(Duration::from_secs(2), 0));
    }

    #[test]
    fn snippets_escape_the_path_for_json() {
        let s = snippets(r"C:\Tools\skyclimb\skyclimb.exe");
        assert!(s.contains(r#""command": "C:\\Tools\\skyclimb\\skyclimb.exe""#));
        assert!(s.contains(r#"-- "C:\Tools\skyclimb\skyclimb.exe" serve"#));
        assert!(s.contains("\"alwaysLoad\": true"));
        assert_eq!(HOTKEYS.lines().count(), 6);
    }
}
