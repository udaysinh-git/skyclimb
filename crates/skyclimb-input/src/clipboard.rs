//! Clipboard helpers for the engine.

use std::sync::Mutex;

use crate::backend::ClipSaved;
use crate::sys::clip;

/// The clipboard a paste in flight must put back: (saved contents, sequence of our text).
static PENDING: Mutex<Option<(ClipSaved, u32)>> = Mutex::new(None);

/// Set by a paste while the user's clipboard is swapped out; cleared after the restore.
pub(crate) fn pending_restore(p: Option<(ClipSaved, u32)>) {
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = p;
}

/// For exit and crash paths: puts back a clipboard a paste swapped out, if the paste did not get
/// to it and nobody copied since. Returns true when something was restored.
pub fn restore_pending() -> bool {
    let p = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
    match p {
        Some((saved, seq)) => clip::restore_if(&saved, seq, true).unwrap_or(false),
        None => false,
    }
}

/// Text on the clipboard (CF_UNICODETEXT), or None when there is no text.
pub fn get_text() -> Result<Option<String>, String> {
    clip::get_text()
}

/// Replace the clipboard with text. With `exclude_from_history` the content is also marked with
/// ExcludeClipboardContentFromMonitorProcessing, CanIncludeInClipboardHistory = 0 and
/// CanUploadToCloudClipboard = 0, so Win+V history, cloud clipboard and well-behaved clipboard
/// managers ignore it.
pub fn set_text(text: &str, exclude_from_history: bool) -> Result<(), String> {
    clip::set_text(text, exclude_from_history).map(|_| ())
}

/// Copy of every clipboard format that can be preserved byte for byte.
pub fn save() -> Result<ClipSaved, String> {
    clip::save()
}

/// Put saved contents back (marked as excluded from history, so the restore does not create a
/// duplicate history entry).
pub fn restore(saved: &ClipSaved) -> Result<(), String> {
    clip::restore(saved, true)
}

/// Clipboard sequence number; changes whenever anyone changes the clipboard.
pub fn sequence() -> u32 {
    clip::seq()
}

/// Save the clipboard, run `f`, then put the saved contents back. The restore always happens,
/// even if something else copied while `f` ran. Returns `f`'s value, or the save/restore error.
pub fn with_restored<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    let saved = save()?;
    let out = f();
    restore(&saved)?;
    Ok(out)
}

/// Whether Win+V clipboard history is on for this user.
pub fn history_enabled() -> Option<bool> {
    clip::history_enabled()
}
