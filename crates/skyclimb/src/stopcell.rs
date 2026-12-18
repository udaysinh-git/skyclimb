//! The engine's stop state where the UI Automation worker can read it.
//!
//! The engine keeps its stop word (`generation << 1 | stopped`) in a named, pagefile-backed section
//! with a random name. The worker process maps the same section (the name reaches it through its
//! environment) and compares the word with the one the operation started at immediately before each
//! mutating COM call. A stop that lands while the worker waits for a slow pattern therefore keeps
//! the call from going out, and a stop followed by a resume does too, because the generation moved.
//! In `--in-process` mode the worker thread reads the same cell directly.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// The environment variable that carries the section name to the worker.
pub const ENV: &str = "SKYCLIMB_STOP_MAP";

static CELL: OnceLock<&'static AtomicU64> = OnceLock::new();
static NAME: OnceLock<String> = OnceLock::new();

/// The engine's stop cell: a named section the worker can map, or a private cell when no section
/// could be made (then only `--in-process` can dispatch). Called once, when the engine starts.
pub fn create() -> &'static AtomicU64 {
    if let Some(c) = CELL.get() {
        return c;
    }
    let name = format!(
        r"Local\skyclimb-stop-{}-{}",
        std::process::id(),
        &crate::sys::win32::random_hex32()[..16]
    );
    let cell = match crate::sys::win32::shared_counter(&name) {
        Ok(c) => {
            let _ = NAME.set(name);
            c
        }
        Err(e) => {
            eprintln!("skyclimb: no shared stop cell ({e}): the UIA worker process refuses every change");
            Box::leak(Box::new(AtomicU64::new(0)))
        }
    };
    let _ = CELL.set(cell);
    CELL.get().copied().unwrap_or(cell)
}

/// The section name for the worker's environment, when there is one.
pub fn name() -> Option<&'static str> {
    NAME.get().map(String::as_str)
}

/// In the worker: maps the engine's cell named in the environment. Without it, the worker refuses
/// every mutating call.
pub fn attach_from_env() {
    let Some(name) = crate::sys::win32::take_env(ENV) else { return };
    if !name.starts_with(r"Local\skyclimb-stop-") {
        return;
    }
    if let Ok(c) = crate::sys::win32::shared_counter(&name) {
        let _ = CELL.set(c);
    }
}

/// The word now, if a cell is known.
pub fn word() -> Option<u64> {
    CELL.get().map(|c| c.load(Ordering::SeqCst))
}

/// A mutating call bound to `expect` (the running word of the operation's generation) may go out:
/// the cell is known and holds exactly that word.
pub fn ok(expect: u64) -> bool {
    word() == Some(expect)
}

/// The refusal a dispatch gets when `ok` fails.
pub fn refusal(expect: u64) -> String {
    match word() {
        None => "the UI Automation worker cannot see the stop state, so it changes nothing".into(),
        Some(w) if w & 1 == 1 => crate::approve::TAG_STOP.into(),
        Some(w) if w >> 1 != expect >> 1 => crate::approve::TAG_STOP.into(),
        Some(_) => "the stop state does not match this operation".into(),
    }
}
