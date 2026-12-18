//! Clipboard access: save, set text with history exclusion, restore.

use crate::backend::ClipSaved;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::w;

const CF_TEXT: u32 = 1;
const CF_OEMTEXT: u32 = 7;
const CF_UNICODETEXT: u32 = 13;
const CF_LOCALE: u32 = 16;
const CF_BITMAP: u32 = 2;
const CF_DIB: u32 = 8;
const CF_DIBV5: u32 = 17;
/// Cap on what a save will copy, so a huge image on the clipboard does not stall a paste.
const MAX_SAVE_BYTES: usize = 64 << 20;

struct Open;

impl Open {
    fn new() -> Result<Open, String> {
        let mut last = None;
        for _ in 0..40 {
            match unsafe { OpenClipboard(None) } {
                Ok(()) => return Ok(Open),
                Err(e) => last = Some(e),
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Err(match last {
            Some(e) if e.code().0 as u32 == 0x8007_0005 => {
                format!("clipboard access denied ({e}); the session is probably locked or this process is not on the input desktop")
            }
            Some(e) => format!("clipboard stayed open in another program for 200 ms: {e}"),
            None => "clipboard unavailable".into(),
        })
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

pub fn seq() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

fn exclusion_formats() -> [(u32, [u8; 4]); 3] {
    unsafe {
        [
            (
                RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
                [0, 0, 0, 0],
            ),
            (RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")), 0u32.to_le_bytes()),
            (RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")), 0u32.to_le_bytes()),
        ]
    }
}

/// Must be called with the clipboard open and emptied by us.
fn put(format: u32, bytes: &[u8]) -> Result<(), String> {
    unsafe {
        let g = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).map_err(|e| e.to_string())?;
        let p = GlobalLock(g);
        if p.is_null() {
            let _ = GlobalFree(Some(g));
            return Err("GlobalLock failed".into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(g);
        match SetClipboardData(format, Some(HANDLE(g.0))) {
            Ok(_) => Ok(()), // the system owns the memory now
            Err(e) => {
                let _ = GlobalFree(Some(g));
                Err(e.to_string())
            }
        }
    }
}

fn read(format: u32) -> Option<Vec<u8>> {
    unsafe {
        let h = GetClipboardData(format).ok()?;
        let g = HGLOBAL(h.0);
        let size = GlobalSize(g);
        let p = GlobalLock(g);
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p.cast::<u8>(), size).to_vec();
        let _ = GlobalUnlock(g);
        Some(v)
    }
}

fn utf16_bytes(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(|u| u.to_le_bytes()).collect()
}

pub fn set_text(text: &str, exclude_from_history: bool) -> Result<u32, String> {
    {
        let _open = Open::new()?;
        unsafe { EmptyClipboard().map_err(|e| e.to_string())? };
        put(CF_UNICODETEXT, &utf16_bytes(text))?;
        if exclude_from_history {
            for (f, b) in exclusion_formats() {
                put(f, &b)?;
            }
        }
    }
    Ok(seq())
}

pub fn get_text() -> Result<Option<String>, String> {
    let _open = Open::new()?;
    let Some(bytes) = read(CF_UNICODETEXT) else { return Ok(None) };
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|u| *u != 0)
        .collect();
    Ok(Some(String::from_utf16_lossy(&units)))
}

/// Formats that are not plain global memory and cannot be copied byte for byte.
fn is_handle_format(f: u32) -> bool {
    matches!(f, CF_BITMAP | 3 | 9 | 14 | 0x80 | 0x82 | 0x83 | 0x8E | 0x0200..=0x03FF)
}

pub fn save() -> Result<ClipSaved, String> {
    let _open = Open::new()?;
    Ok(save_open())
}

/// `save` with the clipboard already open.
fn save_open() -> ClipSaved {
    let excl: Vec<u32> = exclusion_formats().iter().map(|(f, _)| *f).collect();
    let mut out = ClipSaved::default();
    let (mut text_kept, mut image_kept) = (false, false);
    let mut f = 0u32;
    loop {
        f = unsafe { EnumClipboardFormats(f) };
        if f == 0 {
            break;
        }
        // Original formats enumerate before the ones Windows synthesises from them, so keep the
        // first of each family and let Windows recreate the rest.
        let skip_synth = match f {
            CF_TEXT | CF_OEMTEXT | CF_UNICODETEXT => std::mem::replace(&mut text_kept, true),
            CF_DIB | CF_DIBV5 => std::mem::replace(&mut image_kept, true),
            CF_LOCALE => true,
            _ => excl.contains(&f),
        };
        if skip_synth {
            continue;
        }
        if is_handle_format(f) {
            out.skipped.push(f);
            continue;
        }
        match read(f) {
            Some(bytes) if out.bytes + bytes.len() <= MAX_SAVE_BYTES => {
                out.bytes += bytes.len();
                out.formats.push((f, bytes));
            }
            _ => out.skipped.push(f),
        }
    }
    out
}

/// Puts the saved formats back. Must be called with the clipboard open.
fn put_saved(saved: &ClipSaved, exclude_from_history: bool) -> Result<(), String> {
    unsafe { EmptyClipboard().map_err(|e| e.to_string())? };
    let mut errors = Vec::new();
    for (f, b) in &saved.formats {
        if let Err(e) = put(*f, b) {
            errors.push(format!("format {f}: {e}"));
        }
    }
    if exclude_from_history && !saved.formats.is_empty() {
        for (f, b) in exclusion_formats() {
            let _ = put(f, &b);
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
}

/// Save, then put `text` there, in one clipboard session: nothing anyone copies can land between
/// the two. On a failure the saved contents go back before the clipboard closes. Returns the saved
/// contents and the sequence number of our text (read while the clipboard is still ours).
pub fn swap(text: &str, exclude_from_history: bool) -> Result<(ClipSaved, u32), String> {
    let _open = Open::new()?;
    let saved = save_open();
    let set = (|| -> Result<(), String> {
        unsafe { EmptyClipboard().map_err(|e| e.to_string())? };
        put(CF_UNICODETEXT, &utf16_bytes(text))?;
        if exclude_from_history {
            for (f, b) in exclusion_formats() {
                put(f, &b)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = set {
        let _ = put_saved(&saved, true);
        return Err(e);
    }
    Ok((saved, seq()))
}

/// Puts `saved` back only while the clipboard still holds the text we put there (sequence `ours`).
/// The check and the restore happen while the clipboard is open, so a copy made in between is never
/// overwritten. Ok(false) when someone else changed it.
pub fn restore_if(saved: &ClipSaved, ours: u32, exclude_from_history: bool) -> Result<bool, String> {
    let _open = Open::new()?;
    if seq() != ours {
        return Ok(false);
    }
    put_saved(saved, exclude_from_history).map(|_| true)
}

pub fn restore(saved: &ClipSaved, exclude_from_history: bool) -> Result<(), String> {
    let _open = Open::new()?;
    put_saved(saved, exclude_from_history)
}

/// Whether Windows clipboard history (Win+V) is turned on for this user. None when unknown.
pub fn history_enabled() -> Option<bool> {
    let mut v = 0u32;
    let mut len = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Clipboard"),
            w!("EnableClipboardHistory"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut v as *mut u32).cast()),
            Some(&mut len),
        )
    };
    if r.0 == 0 {
        Some(v != 0)
    } else if r.0 == 2 {
        Some(false) // value absent: history has never been turned on
    } else {
        None
    }
}
