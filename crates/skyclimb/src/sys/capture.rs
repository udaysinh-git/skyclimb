//! One window's pixels for `snapshot image`: PrintWindow with PW_RENDERFULLCONTENT into a DIB section.
//!
//! The window draws itself into our bitmap, so windows covering it, the desktop and skyclimb's own
//! overlay are never in the picture. It runs in the UIA worker process: PrintWindow waits on the
//! window's thread, and a worker that misses its deadline is killed.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HGDIOBJ,
    ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, PW_RENDERFULLCONTENT};

use super::win32::Hwnd;
use crate::png::Bitmap;

/// Largest window side accepted.
const MAX_SIDE: i32 = 16384;

/// The window's rect (screen, physical pixels) and its pixels, as the window draws them.
pub fn window(h: Hwnd) -> Result<([i32; 4], Bitmap), String> {
    let hw = HWND(h as *mut core::ffi::c_void);
    let mut r = RECT::default();
    unsafe { GetWindowRect(hw, &mut r) }.map_err(|e| format!("GetWindowRect: {e}"))?;
    let (w, hh) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || hh <= 0 || w > MAX_SIDE || hh > MAX_SIDE {
        return Err(format!("window size {w}x{hh} cannot be captured"));
    }
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err("GetDC failed".into());
        }
        let mem = CreateCompatibleDC(Some(screen));
        let _ = ReleaseDC(None, screen);
        if mem.is_invalid() {
            return Err("CreateCompatibleDC failed".into());
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -hh, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = match CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(b) if !bits.is_null() => b,
            _ => {
                let _ = DeleteDC(mem);
                return Err("CreateDIBSection failed".into());
            }
        };
        let old = SelectObject(mem, HGDIOBJ(dib.0));
        let ok = PrintWindow(hw, mem, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
        let n = w as usize * hh as usize * 4;
        // SAFETY: the DIB section holds w*h 32-bit pixels at `bits` until it is deleted below.
        let px = if ok {
            std::slice::from_raw_parts(bits as *const u8, n).to_vec()
        } else {
            Vec::new()
        };
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(mem);
        if !ok {
            return Err("PrintWindow failed (the window would not draw itself)".into());
        }
        Ok((
            [r.left, r.top, r.right, r.bottom],
            Bitmap {
                w: w as u32,
                h: hh as u32,
                px,
            },
        ))
    }
}
