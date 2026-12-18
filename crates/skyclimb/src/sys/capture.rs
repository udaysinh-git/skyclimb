//! Pixels for `snapshot image`.
//!
//! One window: PrintWindow with PW_RENDERFULLCONTENT into a DIB section. The window draws itself into
//! our bitmap, so windows covering it, the desktop and skyclimb's own overlay are never in the
//! picture. It runs in the UIA worker process: PrintWindow waits on the window's thread, and a worker
//! that misses its deadline is killed.
//!
//! A display: one BitBlt from the screen DC (physical pixels, this process is per-monitor aware, so
//! monitors left of or above the primary have negative coordinates and work as they are). Windows
//! that set a display affinity (skyclimb's overlay and pop-up exclude themselves from capture) are
//! left out or blacked out by Windows itself. It waits on no other program, so it runs in the engine.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
    HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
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

/// A top-down 32-bit DIB section selected into its own memory DC.
struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut core::ffi::c_void,
    w: i32,
    h: i32,
}

impl Dib {
    fn new(w: i32, h: i32) -> Result<Dib, String> {
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err("GetDC failed".into());
            }
            let dc = CreateCompatibleDC(Some(screen));
            let _ = ReleaseDC(None, screen);
            if dc.is_invalid() {
                return Err("CreateCompatibleDC failed".into());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bmp = match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) if !bits.is_null() => b,
                _ => {
                    let _ = DeleteDC(dc);
                    return Err("CreateDIBSection failed".into());
                }
            };
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            Ok(Dib { dc, bmp, old, bits, w, h })
        }
    }

    fn pixels(&self) -> Bitmap {
        let n = self.w as usize * self.h as usize * 4;
        // SAFETY: the DIB section holds w*h 32-bit pixels at `bits` while `self` lives.
        let px = unsafe { std::slice::from_raw_parts(self.bits as *const u8, n) }.to_vec();
        Bitmap {
            w: self.w as u32,
            h: self.h as u32,
            px,
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

/// The screen inside `r` (left, top, right, bottom; physical pixels, may be negative), as composed
/// by the desktop window manager.
pub fn screen(r: [i32; 4]) -> Result<Bitmap, String> {
    let (w, h) = (r[2] - r[0], r[3] - r[1]);
    if w <= 0 || h <= 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(format!("display size {w}x{h} cannot be captured"));
    }
    let dib = Dib::new(w, h)?;
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err("GetDC failed".into());
        }
        let ok = BitBlt(dib.dc, 0, 0, w, h, Some(screen), r[0], r[1], SRCCOPY);
        let _ = ReleaseDC(None, screen);
        ok.map_err(|e| format!("BitBlt: {e}"))?;
    }
    Ok(dib.pixels())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same copy as `screen`, from a synthetic bitmap instead of the screen: what one BitBlt of
    /// a 2560x1440 picture and the copy out of the DIB cost here. Nothing on screen is read.
    #[test]
    fn copies_a_synthetic_bitmap() {
        let (w, h) = (2560, 1440);
        let src = Dib::new(w, h).unwrap();
        // SAFETY: the source DIB holds w*h pixels while `src` lives.
        let px = unsafe { std::slice::from_raw_parts_mut(src.bits as *mut u8, w as usize * h as usize * 4) };
        for (i, p) in px.chunks_mut(4).enumerate() {
            p.copy_from_slice(&[(i % 251) as u8, (i % 241) as u8, (i % 239) as u8, 0]);
        }
        let dst = Dib::new(w, h).unwrap();
        let t = std::time::Instant::now();
        unsafe { BitBlt(dst.dc, 0, 0, w, h, Some(src.dc), 0, 0, SRCCOPY) }.unwrap();
        let b = dst.pixels();
        let us = t.elapsed().as_micros();
        println!("blit and copy of {w}x{h}: {:.1} ms", us as f64 / 1000.0);
        assert_eq!((b.w, b.h), (2560, 1440));
        let i = (1000 * 2560 + 7) * 4;
        assert_eq!(
            &b.px[i..i + 3],
            &[((i / 4) % 251) as u8, ((i / 4) % 241) as u8, ((i / 4) % 239) as u8]
        );
    }
}
