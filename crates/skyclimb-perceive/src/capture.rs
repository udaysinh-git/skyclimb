//! Change-driven capture.
//!
//! - DXGI Desktop Duplication, one duplication per output, created on the adapter that owns the
//!   output (outputs are enumerated under their adapter, which is what hybrid-GPU laptops need).
//!   `AcquireNextFrame` blocks until the screen changes, so an idle screen costs nothing. Each
//!   frame brings dirty and move rects; only those areas are copied from the GPU, into a CPU
//!   mirror of the display. Pointer-only updates copy nothing. The cursor is not in the image.
//! - `DXGI_ERROR_ACCESS_LOST` (mode change, desktop switch, secure desktop, full-screen switch)
//!   ends the duplication; the caller reopens it and takes a fresh first look. Size and rotation
//!   are read again on every open.
//! - Rotated outputs: the duplicated image is unrotated; dirty rects are mapped and pixels rotated
//!   into display orientation; moves on rotated outputs are treated as dirty areas.
//! - Protected content comes back black (DXGI masks it); `ProtectedContentMaskedOut` is reported.
//! - GDI fallback when duplication is unavailable: BitBlt of the output (or of a limit rect) and
//!   tile hashing against the previous copy. It has to poll, so it is not free when idle.

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180,
    DXGI_MODE_ROTATION_ROTATE270, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, IDXGIAdapter1,
    IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
    HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::core::Interface;

use crate::frame::{Frame, Move, Update, tile_diff};
use crate::geom::Rect;

#[derive(Clone, Debug, PartialEq)]
pub struct OutputInfo {
    pub adapter: u32,
    pub output: u32,
    pub adapter_name: String,
    pub device: String,
    /// Desktop coordinates (physical pixels).
    pub rect: Rect,
    /// 1 identity, 2 rotate 90, 3 rotate 180, 4 rotate 270 (DXGI_MODE_ROTATION).
    pub rotation: i32,
}

fn wstr(w: &[u16]) -> String {
    let n = w.iter().position(|c| *c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..n])
}

/// Every output attached to the desktop, with the adapter that owns it.
pub fn outputs() -> Vec<OutputInfo> {
    let mut v = Vec::new();
    // SAFETY: DXGI enumeration; interfaces are reference counted.
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return v };
        let mut a = 0;
        while let Ok(ad) = f.EnumAdapters1(a) {
            let name = ad.GetDesc1().map(|d| wstr(&d.Description)).unwrap_or_default();
            let mut o = 0;
            while let Ok(out) = ad.EnumOutputs(o) {
                if let Ok(d) = out.GetDesc()
                    && d.AttachedToDesktop.as_bool()
                {
                    let r = d.DesktopCoordinates;
                    v.push(OutputInfo {
                        adapter: a,
                        output: o,
                        adapter_name: name.clone(),
                        device: wstr(&d.DeviceName),
                        rect: Rect::ltrb(r.left, r.top, r.right, r.bottom),
                        rotation: d.Rotation.0,
                    });
                }
                o += 1;
            }
            a += 1;
        }
    }
    v
}

/// What one call to `next` brought.
#[derive(Debug)]
pub enum Next {
    /// Nothing changed within the timeout.
    Idle,
    /// Only the pointer moved (screen point, when visible).
    Pointer(Option<(i32, i32)>),
    /// Pixels changed: the mirror is updated; the rects are in display frame pixels.
    Frame { update: Update, protected: bool },
    /// The duplication is gone (mode change, desktop switch): reopen.
    Lost(String),
}

pub struct Dup {
    pub info: OutputInfo,
    _device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    /// Texture (unrotated) size.
    tw: i32,
    th: i32,
    /// Display-orientation mirror.
    pub mirror: Frame,
    /// Only this area (frame pixels) is copied and reported, when set.
    pub limit: Option<Rect>,
    /// Areas (frame pixels) never copied: skyclimb's own windows.
    pub exclude: Vec<Rect>,
    moves: Vec<DXGI_OUTDUPL_MOVE_RECT>,
    dirty: Vec<windows::Win32::Foundation::RECT>,
    first: bool,
    /// Time spent copying the last frame (after it arrived), microseconds.
    pub copy_us: u64,
}

impl Dup {
    /// Opens duplication of output `info` on its own adapter.
    pub fn open(info: &OutputInfo) -> Result<Dup, String> {
        // SAFETY: D3D11/DXGI calls with checked results.
        unsafe {
            let f = CreateDXGIFactory1::<IDXGIFactory1>().map_err(|e| e.to_string())?;
            let ad: IDXGIAdapter1 = f.EnumAdapters1(info.adapter).map_err(|e| e.to_string())?;
            let out = ad.EnumOutputs(info.output).map_err(|e| e.to_string())?;
            let out1: IDXGIOutput1 = out.cast().map_err(|e| e.to_string())?;
            let mut device = None;
            let mut ctx = None;
            D3D11CreateDevice(
                &ad,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
            let device = device.ok_or("no device")?;
            let ctx = ctx.ok_or("no context")?;
            let dup = out1.DuplicateOutput(&device).map_err(|e| format!("DuplicateOutput: {e}"))?;
            let desc = dup.GetDesc();
            let (tw, th) = (desc.ModeDesc.Width as i32, desc.ModeDesc.Height as i32);
            let td = D3D11_TEXTURE2D_DESC {
                Width: tw as u32,
                Height: th as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            device.CreateTexture2D(&td, None, Some(&mut staging)).map_err(|e| e.to_string())?;
            let rot = desc.Rotation;
            let (fw, fh) = if rot == DXGI_MODE_ROTATION_ROTATE90 || rot == DXGI_MODE_ROTATION_ROTATE270 {
                (th, tw)
            } else {
                (tw, th)
            };
            let mut info = info.clone();
            info.rotation = rot.0;
            Ok(Dup {
                info,
                _device: device,
                ctx,
                dup,
                staging: staging.ok_or("no staging texture")?,
                tw,
                th,
                mirror: Frame::new(fw, fh, 0xff00_0000),
                limit: None,
                exclude: Vec::new(),
                moves: Vec::new(),
                dirty: Vec::new(),
                first: true,
                copy_us: 0,
            })
        }
    }

    /// Texture rect to display-orientation rect.
    fn rot_rect(&self, r: Rect) -> Rect {
        let (w, h) = (self.tw, self.th);
        match self.info.rotation {
            x if x == DXGI_MODE_ROTATION_ROTATE90.0 => Rect::new(h - r.bottom(), r.x, r.h, r.w),
            x if x == DXGI_MODE_ROTATION_ROTATE180.0 => Rect::new(w - r.right(), h - r.bottom(), r.w, r.h),
            x if x == DXGI_MODE_ROTATION_ROTATE270.0 => Rect::new(r.y, w - r.right(), r.h, r.w),
            _ => r,
        }
    }

    fn rot_point(&self, x: i32, y: i32) -> (i32, i32) {
        let (w, h) = (self.tw, self.th);
        match self.info.rotation {
            r if r == DXGI_MODE_ROTATION_ROTATE90.0 => (h - 1 - y, x),
            r if r == DXGI_MODE_ROTATION_ROTATE180.0 => (w - 1 - x, h - 1 - y),
            r if r == DXGI_MODE_ROTATION_ROTATE270.0 => (y, w - 1 - x),
            _ => (x, y),
        }
    }

    /// Waits up to `timeout_ms` for a change.
    pub fn next(&mut self, timeout_ms: u32) -> Next {
        // SAFETY: the acquired frame is released on every path below.
        unsafe {
            let mut fi = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            if let Err(e) = self.dup.AcquireNextFrame(timeout_ms, &mut fi, &mut res) {
                if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return Next::Idle;
                }
                if e.code() == DXGI_ERROR_ACCESS_LOST {
                    return Next::Lost("access lost".into());
                }
                return Next::Lost(e.to_string());
            }
            let t = std::time::Instant::now();
            let out = self.take(&fi, res);
            self.copy_us = t.elapsed().as_micros() as u64;
            let _ = self.dup.ReleaseFrame();
            out
        }
    }

    unsafe fn take(&mut self, fi: &DXGI_OUTDUPL_FRAME_INFO, res: Option<IDXGIResource>) -> Next {
        if fi.LastPresentTime == 0 && !self.first {
            let p = fi.PointerPosition;
            let at = p
                .Visible
                .as_bool()
                .then(|| (self.info.rect.x + p.Position.x, self.info.rect.y + p.Position.y));
            return Next::Pointer(at);
        }
        let Some(res) = res else { return Next::Idle };
        let Ok(tex) = res.cast::<ID3D11Texture2D>() else {
            return Next::Lost("frame is not a texture".into());
        };
        // Metadata: moves, then dirty rects (texture coordinates).
        let mut moves: Vec<Move> = Vec::new();
        let mut dirty: Vec<Rect> = Vec::new();
        if self.first {
            dirty.push(Rect::new(0, 0, self.tw, self.th));
        } else if fi.TotalMetadataBufferSize > 0 {
            let cap = fi.TotalMetadataBufferSize as usize;
            self.moves
                .resize(cap / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>() + 1, Default::default());
            let mut need = 0u32;
            // SAFETY: buffers sized from TotalMetadataBufferSize.
            unsafe {
                if self
                    .dup
                    .GetFrameMoveRects(
                        (self.moves.len() * std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32,
                        self.moves.as_mut_ptr(),
                        &mut need,
                    )
                    .is_ok()
                {
                    let n = need as usize / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
                    for m in &self.moves[..n] {
                        let d = m.DestinationRect;
                        let dst = Rect::ltrb(d.left, d.top, d.right, d.bottom);
                        let src = Rect::new(m.SourcePoint.x, m.SourcePoint.y, dst.w, dst.h);
                        moves.push(Move {
                            src,
                            dx: dst.x - src.x,
                            dy: dst.y - src.y,
                        });
                    }
                }
                self.dirty.resize(
                    cap / std::mem::size_of::<windows::Win32::Foundation::RECT>() + 1,
                    Default::default(),
                );
                if self
                    .dup
                    .GetFrameDirtyRects(
                        (self.dirty.len() * std::mem::size_of::<windows::Win32::Foundation::RECT>()) as u32,
                        self.dirty.as_mut_ptr(),
                        &mut need,
                    )
                    .is_ok()
                {
                    let n = need as usize / std::mem::size_of::<windows::Win32::Foundation::RECT>();
                    for d in &self.dirty[..n] {
                        dirty.push(Rect::ltrb(d.left, d.top, d.right, d.bottom));
                    }
                }
            }
        }
        self.first = false;
        // Copy what changed (moved areas included) from the GPU, limited and minus exclusions.
        let mut copy: Vec<Rect> = dirty.clone();
        copy.extend(moves.iter().map(|m| m.dst()));
        let identity = self.info.rotation == DXGI_MODE_ROTATION_IDENTITY.0 || self.info.rotation == 0;
        let copy: Vec<Rect> = copy.into_iter().map(|r| if identity { r } else { self.rot_rect(r) }).collect();
        let dirty_f: Vec<Rect> = dirty.into_iter().map(|r| if identity { r } else { self.rot_rect(r) }).collect();
        let lim = self.limit;
        let excl = self.exclude.clone();
        let mut areas: Vec<Rect> = Vec::new();
        for fr in copy {
            let mut parts = match lim {
                Some(l) => fr.intersect(&l).into_iter().collect(),
                None => vec![fr],
            };
            parts = crate::geom::subtract_all(&parts, &excl);
            areas.extend(parts);
        }
        if areas.is_empty() {
            return Next::Idle;
        }
        for a in &areas {
            // Back to texture coordinates for the copy.
            let tr = if identity { *a } else { self.unrot_rect(*a) };
            let b = D3D11_BOX {
                left: tr.x.max(0) as u32,
                top: tr.y.max(0) as u32,
                front: 0,
                right: tr.right().min(self.tw) as u32,
                bottom: tr.bottom().min(self.th) as u32,
                back: 1,
            };
            if b.right <= b.left || b.bottom <= b.top {
                continue;
            }
            // SAFETY: both textures are BGRA of the duplication size.
            unsafe {
                self.ctx
                    .CopySubresourceRegion(&self.staging, 0, b.left, b.top, 0, &tex, 0, Some(&b));
            }
        }
        // Large dirty areas keep their old pixels so a scroll the compositor reported as a plain
        // redraw (browsers do) can still be found.
        let saved: Vec<(Rect, Frame)> = if identity {
            dirty_f
                .iter()
                .filter(|d| d.area() >= 60_000 && lim.is_none_or(|l| l.contains(d)))
                .map(|d| (*d, self.mirror.crop(*d)))
                .collect()
        } else {
            Vec::new()
        };
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the staging texture is CPU readable; rows are `RowPitch` apart.
        unsafe {
            if let Err(e) = self.ctx.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut map)) {
                return Next::Lost(format!("Map: {e}"));
            }
            let base = map.pData as *const u8;
            let pitch = map.RowPitch as usize;
            for a in &areas {
                let tr = if identity { *a } else { self.unrot_rect(*a) };
                let tr = tr.clip_to(&Rect::new(0, 0, self.tw, self.th));
                for y in tr.y..tr.bottom() {
                    let row = base.add(y as usize * pitch) as *const u32;
                    for x in tr.x..tr.right() {
                        let p = *row.add(x as usize) | 0xff00_0000;
                        let (fx, fy) = if identity { (x, y) } else { self.rot_point(x, y) };
                        if fx >= 0 && fy >= 0 && fx < self.mirror.w && fy < self.mirror.h {
                            self.mirror.set(fx, fy, p);
                        }
                    }
                }
            }
            self.ctx.Unmap(&self.staging, 0);
        }
        // Report in display orientation; moves on rotated outputs become dirty areas.
        let mut update = Update::default();
        if identity {
            for m in moves {
                let ok = lim.is_none_or(|l| l.contains(&m.src) && l.contains(&m.dst()));
                if ok {
                    update.moves.push(m);
                } else {
                    update.dirty.push(m.dst());
                }
            }
        } else {
            update.dirty.extend(moves.iter().map(|m| self.rot_rect(m.src.union(&m.dst()))));
        }
        for d in dirty_f {
            if let Some((_, old)) = saved.iter().find(|(r, _)| *r == d) {
                let cur = self.mirror.crop(d);
                if let Some((m, rest)) = crate::frame::split_scroll(old, &cur, old.bounds()) {
                    update.moves.push(Move {
                        src: m.src.translate(d.x, d.y),
                        dx: 0,
                        dy: m.dy,
                    });
                    update.dirty.extend(rest.iter().map(|r| r.translate(d.x, d.y)));
                    continue;
                }
            }
            match lim {
                Some(l) => update.dirty.extend(d.intersect(&l)),
                None => update.dirty.push(d),
            }
        }
        update.dirty = crate::geom::subtract_all(&update.dirty, &excl);
        Next::Frame {
            update,
            protected: fi.ProtectedContentMaskedOut.as_bool(),
        }
    }

    fn unrot_rect(&self, r: Rect) -> Rect {
        let (w, h) = (self.tw, self.th);
        match self.info.rotation {
            x if x == DXGI_MODE_ROTATION_ROTATE90.0 => Rect::new(r.y, h - r.right(), r.h, r.w),
            x if x == DXGI_MODE_ROTATION_ROTATE180.0 => Rect::new(w - r.right(), h - r.bottom(), r.w, r.h),
            x if x == DXGI_MODE_ROTATION_ROTATE270.0 => Rect::new(w - r.bottom(), r.x, r.h, r.w),
            _ => r,
        }
    }
}

/// GDI fallback: BitBlt and tile hashing.
pub struct Gdi {
    /// Screen rect copied (an output, or a limit inside it).
    pub rect: Rect,
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *const u32,
    prev: Option<Frame>,
    pub mirror: Frame,
}

// SAFETY: the DC and bitmap belong to this object and are used by one thread at a time.
unsafe impl Send for Gdi {}

impl Gdi {
    pub fn open(rect: Rect) -> Result<Gdi, String> {
        // SAFETY: a memory DC with a DIB section, freed in Drop.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: rect.w,
                    biHeight: -rect.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).map_err(|e| e.to_string())?;
            let old = SelectObject(dc, bmp.into());
            Ok(Gdi {
                rect,
                dc,
                bmp,
                old,
                bits: bits.cast(),
                prev: None,
                mirror: Frame::new(rect.w, rect.h, 0xff00_0000),
            })
        }
    }

    /// One poll: copies the rect and diffs it against the last copy.
    pub fn poll(&mut self) -> Next {
        // SAFETY: BitBlt from the screen DC into our DIB; the DIB holds w*h pixels.
        unsafe {
            let screen = GetDC(None);
            let ok = BitBlt(
                self.dc,
                0,
                0,
                self.rect.w,
                self.rect.h,
                Some(screen),
                self.rect.x,
                self.rect.y,
                SRCCOPY,
            );
            ReleaseDC(None, screen);
            if ok.is_err() {
                return Next::Lost("BitBlt failed".into());
            }
            let s = std::slice::from_raw_parts(self.bits, (self.rect.w * self.rect.h) as usize);
            for (d, p) in self.mirror.px.iter_mut().zip(s) {
                *d = p | 0xff00_0000;
            }
        }
        let mut update = Update::default();
        match &self.prev {
            None => update.dirty = vec![self.mirror.bounds()],
            Some(p) => update = scrolls(p, &self.mirror, tile_diff(p, &self.mirror, 32)),
        }
        if update.is_empty() {
            return Next::Idle;
        }
        match &mut self.prev {
            Some(p) => p.px.copy_from_slice(&self.mirror.px),
            None => self.prev = Some(self.mirror.clone()),
        }
        Next::Frame { update, protected: false }
    }
}

/// Dirty rects from a pixel diff, with large ones that scrolled turned into moves plus strips.
pub fn scrolls(prev: &Frame, cur: &Frame, dirty: Vec<Rect>) -> Update {
    let mut u = Update::default();
    // A scrolled list changes only where its text is, so its tiles come in columns: group
    // nearby tiles before looking for a shift.
    let mut groups = crate::geom::merge(dirty.clone(), 64);
    // Columns of one list side by side join into one area.
    loop {
        let mut joined = false;
        'outer: for i in 0..groups.len() {
            for j in i + 1..groups.len() {
                let (a, b) = (groups[i], groups[j]);
                let gap = (a.x.max(b.x) - a.right().min(b.right())).max(0);
                if gap < 400 && a.row_overlap(&b) > 0.5 {
                    groups[i] = a.union(&b);
                    groups.remove(j);
                    joined = true;
                    break 'outer;
                }
            }
        }
        if !joined {
            break;
        }
    }
    let mut scrolled: Vec<Rect> = Vec::new();
    for g in groups {
        if g.area() >= 60_000
            && let Some((m, rest)) = crate::frame::split_scroll(prev, cur, g)
        {
            u.moves.push(m);
            u.dirty.extend(rest);
            scrolled.push(g);
        }
    }
    u.dirty
        .extend(dirty.into_iter().filter(|d| !scrolled.iter().any(|g| g.contains(d))));
    u
}

impl Drop for Gdi {
    fn drop(&mut self) {
        // SAFETY: objects created in `open`.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}
