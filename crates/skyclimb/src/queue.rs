//! The spoken-task queue, engine side: `<home>\queue.json`, driven by the voice pop-up through the
//! control pipe (`queue add <text>`, `queue list`, `queue next`, `queue done <id>`, `queue stop <id>`,
//! `queue clear`). No MCP tool. A `stop` on the pipe ends running tasks.
//!
//! By default the queue lives in memory only and is gone when the engine exits. With `--queue-file on`
//! it is kept in the file, which holds the text of each spoken task (up to 300 characters, secrets
//! refused) in plain text, readable by this Windows user. A task leaves the file as soon as it is done
//! or stopped, so only waiting and running tasks are on disk.
//!
//! Replies are one line, since the pipe answers each message with one line.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::paths;

const MAX_TASKS: usize = 50;
const MAX_TEXT: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: u32,
    pub text: String,
    /// Milliseconds since the Unix epoch.
    pub created: u64,
    /// pending, running, done or stopped.
    pub status: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    next: u32,
    tasks: Vec<Task>,
}

static LOCK: Mutex<()> = Mutex::new(());

/// `--queue-file on`: keep the queue in queue.json. Off by default.
pub static PERSIST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The queue when it is not kept on disk.
static MEM: Mutex<Option<File>> = Mutex::new(None);

fn persist() -> bool {
    PERSIST.load(std::sync::atomic::Ordering::Relaxed)
}

fn path() -> Option<PathBuf> {
    paths::home().map(|h| h.join("queue.json"))
}

fn load(p: &Path) -> File {
    if !persist() {
        return MEM
            .lock()
            .ok()
            .and_then(|m| {
                m.as_ref().map(|f| File {
                    next: f.next,
                    tasks: f.tasks.clone(),
                })
            })
            .unwrap_or_default();
    }
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(p: &Path, f: &File) -> Result<(), String> {
    if !persist() {
        if let Ok(mut m) = MEM.lock() {
            *m = Some(File {
                next: f.next,
                tasks: f.tasks.clone(),
            });
        }
        return Ok(());
    }
    let data = serde_json::to_vec_pretty(f).map_err(|e| e.to_string())?;
    paths::write_atomic(p, &data).map_err(|e| format!("queue: {e}"))
}

fn short(s: &str) -> String {
    let mut t: String = s.chars().take(60).collect();
    if s.chars().count() > 60 {
        t.push('\u{2026}');
    }
    format!("{t:?}")
}

fn line(t: &Task) -> String {
    format!("q{} {} {}", t.id, t.status, short(&t.text))
}

fn parse_id(s: &str) -> Result<u32, String> {
    s.trim()
        .trim_start_matches('q')
        .parse()
        .map_err(|_| format!("bad task id {s:?}: expected qN"))
}

/// Applies one queue command to `f`. Pure, so it is unit tested.
fn apply(f: &mut File, cmd: &str, arg: &str, now: u64) -> Result<String, String> {
    // A finished task's text does not stay on disk: the reply is its last mention.
    let set = |f: &mut File, id: u32, status: &str| -> Result<String, String> {
        let i = f.tasks.iter().position(|t| t.id == id).ok_or_else(|| format!("no task q{id}"))?;
        let mut t = f.tasks.remove(i);
        t.status = status.into();
        Ok(line(&t))
    };
    match cmd {
        "add" => {
            let text: String = arg
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
                .trim()
                .to_string();
            if text.is_empty() {
                return Err("queue add needs the task text".into());
            }
            if text.chars().count() > MAX_TEXT {
                return Err(format!("a task is at most {MAX_TEXT} characters"));
            }
            if let Some(why) = crate::notes::looks_secret(&text) {
                return Err(format!("not queued: {why}"));
            }
            f.next = f.next.max(f.tasks.iter().map(|t| t.id).max().unwrap_or(0)) + 1;
            let t = Task {
                id: f.next,
                text,
                created: now,
                status: "pending".into(),
            };
            let out = format!("added {}", line(&t));
            f.tasks.push(t);
            // Too many: drop the oldest finished ones first, then the oldest of any kind.
            while f.tasks.len() > MAX_TASKS {
                let i = f
                    .tasks
                    .iter()
                    .position(|t| t.status == "done" || t.status == "stopped")
                    .unwrap_or(0);
                f.tasks.remove(i);
            }
            Ok(out)
        }
        "list" => {
            if f.tasks.is_empty() {
                return Ok("queue empty".into());
            }
            Ok(f.tasks.iter().map(line).collect::<Vec<_>>().join(" | "))
        }
        "next" => match f.tasks.iter_mut().find(|t| t.status == "pending") {
            Some(t) => {
                t.status = "running".into();
                Ok(line(t))
            }
            None => Ok("none pending".into()),
        },
        "done" => set(f, parse_id(arg)?, "done"),
        "stop" => set(f, parse_id(arg)?, "stopped"),
        "clear" => {
            let n = f.tasks.len();
            f.tasks.clear();
            Ok(format!("cleared {n}"))
        }
        _ => Err("queue: add <text>, list, next, done <id>, stop <id>, clear".into()),
    }
}

/// Handles `queue ...` from the control pipe: `rest` is everything after `queue `.
pub fn handle(rest: &str) -> String {
    let rest = rest.trim();
    let (cmd, arg) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let Some(p) = path() else {
        return "queue unavailable: LOCALAPPDATA is not set".into();
    };
    let _g = LOCK.lock();
    let mut f = load(&p);
    match apply(&mut f, cmd, arg, paths::wall_ms()) {
        Ok(reply) => {
            if !matches!(cmd, "list")
                && let Err(e) = save(&p, &f)
            {
                return e;
            }
            reply
        }
        Err(e) => e,
    }
}

/// After a stop: every running task becomes stopped. Returns how many.
pub fn stop_running() -> usize {
    let Some(p) = path() else { return 0 };
    let _g = LOCK.lock();
    if !p.exists() {
        return 0;
    }
    let mut f = load(&p);
    let before = f.tasks.len();
    f.tasks.retain(|t| t.status != "running");
    let n = before - f.tasks.len();
    if n > 0 {
        let _ = save(&p, &f);
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_flow() {
        let mut f = File::default();
        assert_eq!(apply(&mut f, "list", "", 1).unwrap(), "queue empty");
        assert_eq!(
            apply(&mut f, "add", "rename the report", 10).unwrap(),
            "added q1 pending \"rename the report\""
        );
        apply(&mut f, "add", "then mail it", 11).unwrap();
        assert!(apply(&mut f, "add", "  ", 12).is_err());
        assert!(apply(&mut f, "add", "my password is hunter2", 12).is_err());
        assert_eq!(apply(&mut f, "next", "", 13).unwrap(), "q1 running \"rename the report\"");
        assert_eq!(apply(&mut f, "done", "q1", 14).unwrap(), "q1 done \"rename the report\"");
        assert_eq!(apply(&mut f, "next", "", 15).unwrap(), "q2 running \"then mail it\"");
        assert_eq!(apply(&mut f, "stop", "2", 16).unwrap(), "q2 stopped \"then mail it\"");
        assert_eq!(apply(&mut f, "next", "", 17).unwrap(), "none pending");
        assert!(apply(&mut f, "done", "q9", 18).is_err());
        // Finished tasks are gone from the file, text and all.
        assert_eq!(apply(&mut f, "list", "", 19).unwrap(), "queue empty");
        apply(&mut f, "add", "one more", 19).unwrap();
        assert_eq!(f.tasks[0].created, 19);
        assert_eq!(apply(&mut f, "clear", "", 20).unwrap(), "cleared 1");
        // Ids are never reused after a clear.
        assert!(apply(&mut f, "add", "again", 21).unwrap().starts_with("added q4"));
        let back: File = serde_json::from_slice(&serde_json::to_vec(&f).unwrap()).unwrap();
        assert_eq!(back.tasks, f.tasks);
    }

    #[test]
    fn the_queue_stays_off_disk_unless_asked() {
        // M6: without --queue-file on, load and save never touch the file.
        assert!(!persist());
        let p = std::env::temp_dir().join(format!("skyclimb-queue-test-{}.json", std::process::id()));
        let mut f = File::default();
        apply(&mut f, "add", "a task", 1).unwrap();
        save(&p, &f).unwrap();
        assert!(!p.exists());
        assert_eq!(load(&p).tasks, f.tasks);
    }

    #[test]
    fn keeps_at_most_fifty() {
        let mut f = File::default();
        for i in 0..60 {
            apply(&mut f, "add", &format!("task {i}"), i).unwrap();
        }
        assert_eq!(f.tasks.len(), MAX_TASKS);
        assert_eq!(f.tasks.last().unwrap().id, 60);
    }
}
