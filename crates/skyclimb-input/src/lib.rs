//! Guarded synthetic input for skyclimb.
//!
//! Keyboard typing and shortcuts, mouse fallback actions, clipboard paste, a global stop and
//! detection of the user taking over. Everything that touches the OS lives in [`sys`]; the rest
//! is plain Rust that can be tested with the [`DryRun`] backend.
//!
//! Every send goes through the same steps:
//! 1. the shared [`StopSignal`] is checked,
//! 2. the caller's policy callback sees the [`Action`] (with a [`Consequence`] flag when the crate
//!    thinks it matters) and may veto it,
//! 3. the guard takes a fresh [`Snapshot`] (input desktop, foreground window, keyboard focus,
//!    integrity level, recent real user input, modifiers held by someone else) and refuses when the
//!    [`Target`] does not match,
//! 4. the events go out in small chunks, each carrying the [`signature`] in `dwExtraInfo`,
//! 5. the number of events Windows actually inserted is compared with the number requested, and any
//!    key or button left down is released.
//!
//! The crate never logs typed text.
#![deny(unsafe_code)]

pub mod backend;
pub mod chord;
pub mod clipboard;
pub mod event;
pub mod gesture;
pub mod guard;
pub mod injector;
pub mod mouse;
pub mod stop;
pub mod takeover;
pub mod text;

#[allow(unsafe_code)]
pub mod sys;

pub use backend::{Backend, ClipSaved, DryRun, DryRunLog, Live};
pub use chord::{Chord, Consequence, KeySpec, Layout, Modifier, UsLayout, parse_chord};
pub use event::{Held, InputEvent, is_skyclimb_signature, signature};
pub use gesture::{Ease, GestureSpec, GestureText, Pt, Shape, StrokeStats};
pub use guard::{GuardConfig, GuardKind, RefuseReason, Snapshot, Target};
pub use injector::{Action, DragOptions, Injector, Outcome, Status, TypeOptions, Verdict};
pub use mouse::{Button, MouseEnv, Point};
pub use stop::{EscTwice, EscTwiceDetector, HotkeyError, StopEvent, StopHotkey, StopSignal, StopSource};
pub use takeover::{ActivityKind, Origin, TakeoverConfig, TakeoverEvent, TakeoverMonitor, UserInput};
pub use text::{Newline, Piece};

/// Window handle as an integer, so the public API does not depend on the `windows` crate.
pub type Hwnd = isize;

/// Release every key and mouse button that the live backend in this process still holds down.
/// Safe to call from any thread at any time (the stop hotkey thread calls it).
pub fn emergency_release() -> usize {
    backend::live_release_all()
}

/// For a panic anywhere in the process, and for Ctrl+C, Ctrl+Break, closing the console, log off and
/// shutdown: release held keys and buttons and put back a clipboard a paste had swapped out. The
/// previous panic hook still runs. Call once at start. (A process killed outright runs nothing; the
/// stop hotkey thread of a surviving process, or the next key press, releases what it held.)
pub fn install_exit_guard() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        emergency_release();
        clipboard::restore_pending();
        prev(info);
    }));
    sys::on_console_exit(|| {
        emergency_release();
        clipboard::restore_pending();
    });
}
