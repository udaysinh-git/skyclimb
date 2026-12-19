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
    /// When the duplication was opened (a first image that never comes is filled by GDI).
    opened: std::time::Instant,
    /// The exclusions (frame pixels) the mirror was last brought up to date with: pixels under
    /// them are stale, and areas they no longer cover are copied again (see [`exposed`]).
    synced_excl: Vec<Rect>,
    synced_limit: Option<Rect>,
    /// Time spent copying the last frame (after it arrived), microseconds.
    pub copy_us: u64,
    /// When the last frame was handed over by `AcquireNextFrame`.
    pub arrived: Option<std::time::Instant>,
    /// How long before `arrived` the frame was presented (from `LastPresentTime`), microseconds.
    pub present_lag_us: u64,
}

impl Dup {
    /// When the last frame showed on screen: its present time, or its arrival when unknown.
    pub fn shown_at(&self) -> Option<std::time::Instant> {
        self.arrived
            .map(|a| a.checked_sub(std::time::Duration::from_micros(self.present_lag_us)).unwrap_or(a))
    }
}

/// Microseconds from QPC time `t` (as in `LastPresentTime`) to now, capped at 100 ms.
fn qpc_age_us(t: i64) -> u64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    if t <= 0 {
        return 0;
    }
    let (mut now, mut freq) = (0i64, 0i64);
    // SAFETY: plain out-parameter calls.
    unsafe {
        if QueryPerformanceCounter(&mut now).is_err() || QueryPerformanceFrequency(&mut freq).is_err() || freq <= 0 {
            return 0;
        }
    }
    let age = (now - t).max(0) as i128 * 1_000_000 / freq as i128;
    (age as u64).min(100_000)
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
                opened: std::time::Instant::now(),
                synced_excl: Vec::new(),
                synced_limit: None,
                copy_us: 0,
                arrived: None,
                present_lag_us: 0,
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
                    return self.fill_when_idle();
                }
                if e.code() == DXGI_ERROR_ACCESS_LOST {
                    return Next::Lost("access lost".into());
                }
                return Next::Lost(e.to_string());
            }
            let t = std::time::Instant::now();
            self.arrived = Some(t);
            self.present_lag_us = qpc_age_us(fi.LastPresentTime);
            let out = self.take(&fi, res);
            self.copy_us = t.elapsed().as_micros() as u64;
            let _ = self.dup.ReleaseFrame();
            out
        }
    }

    /// Display bounds in frame pixels.
    fn bounds(&self) -> Rect {
        self.mirror.bounds()
    }

    /// Areas (frame pixels) to copy again because the exclusions or the limit changed since the
    /// mirror was last brought up to date.
    fn exposed_now(&self) -> Vec<Rect> {
        if self.first {
            return Vec::new();
        }
        exposed(&self.synced_excl, self.synced_limit, &self.exclude, self.limit, self.bounds())
    }

    fn mark_synced(&mut self) {
        self.synced_excl = self.exclude.clone();
        self.synced_limit = self.limit;
    }

    /// Nothing arrived within the timeout. A first image that never came (the screen is still)
    /// and areas a mask uncovered are read with GDI so the mirror does not stay blank or stale.
    fn fill_when_idle(&mut self) -> Next {
        let areas: Vec<Rect> = if self.first {
            if self.opened.elapsed() < std::time::Duration::from_millis(150) {
                return Next::Idle;
            }
            let all = self.limit.map(|l| l.clip_to(&self.bounds())).unwrap_or(self.bounds());
            crate::geom::subtract_all(&[all], &self.exclude)
        } else {
            self.exposed_now()
        };
        if self.first {
            self.first = false;
        } else if areas.is_empty() {
            self.mark_synced();
            return Next::Idle;
        }
        let t = std::time::Instant::now();
        let ok = gdi_fill(&mut self.mirror, (self.info.rect.x, self.info.rect.y), &areas);
        self.mark_synced();
        if !ok {
            return Next::Idle;
        }
        self.arrived = Some(t);
        self.present_lag_us = 0;
        self.copy_us = t.elapsed().as_micros() as u64;
        Next::Frame {
            update: Update {
                moves: Vec::new(),
                dirty: areas,
            },
            protected: false,
        }
    }

    unsafe fn take(&mut self, fi: &DXGI_OUTDUPL_FRAME_INFO, res: Option<IDXGIResource>) -> Next {
        // The first image of a new duplication, before anything was presented, comes back black:
        // it is no first look. Wait for a present (or the GDI fill in `fill_when_idle`).
        if fi.LastPresentTime == 0 && self.first {
            return Next::Idle;
        }
        let exposed = self.exposed_now();
        if fi.LastPresentTime == 0 && exposed.is_empty() {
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
        } else if fi.LastPresentTime != 0 && fi.TotalMetadataBufferSize > 0 {
            let cap = fi.TotalMetadataBufferSize as usize;
            self.moves
                .resize(cap / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>() + 1, Default::default());
            let mut need = 0u32;
            let mut meta_ok = true;
            // SAFETY: buffers sized from TotalMetadataBufferSize.
            unsafe {
                if self
                    .dup
                    .GetFrameMoveRects(
                        (self.moves.len() * std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32,
                        self.moves.as_mut_ptr(),
                        &mut need,
                    )
                    .inspect_err(|_| meta_ok = false)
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
                    .inspect_err(|_| meta_ok = false)
                    .is_ok()
                {
                    let n = need as usize / std::mem::size_of::<windows::Win32::Foundation::RECT>();
                    for d in &self.dirty[..n] {
                        dirty.push(Rect::ltrb(d.left, d.top, d.right, d.bottom));
                    }
                }
            }
            if !meta_ok {
                // Without the rects nothing says what changed: copy everything once.
                moves.clear();
                dirty = vec![Rect::new(0, 0, self.tw, self.th)];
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
        // Areas a mask no longer covers hold pixels from before the mask: copy them now (they are
        // already limited and outside the exclusions) and report them as changed.
        areas.extend(exposed.iter().copied());
        self.mark_synced();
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
        update.dirty.extend(exposed);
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

/// What a mirror kept in sync over `bounds` minus `old_excl` (within `old_limit`) must copy again
/// once the exclusions are `new_excl` and the limit `new_limit`: the areas now wanted that were not
/// copied before. Pixels under an exclusion are never copied, so without this an area a mask
/// stops covering keeps pixels from before the mask, mixed with newer ones around it, until some
/// later dirty rect happens to cover it (and on a still part of the screen none does).
pub fn exposed(old_excl: &[Rect], old_limit: Option<Rect>, new_excl: &[Rect], new_limit: Option<Rect>, bounds: Rect) -> Vec<Rect> {
    let within = |l: Option<Rect>| l.map(|l| l.clip_to(&bounds)).unwrap_or(bounds);
    let was = crate::geom::subtract_all(&[within(old_limit)], old_excl);
    let now = crate::geom::subtract_all(&[within(new_limit)], new_excl);
    if was == now {
        return Vec::new();
    }
    crate::geom::subtract_all(&now, &was)
        .into_iter()
        .filter(|r| !r.is_empty())
        .collect()
}

/// Copies `areas` (frame pixels of the display whose top left is at screen `origin`) from the
/// screen into `mirror` with GDI. False when the screen could not be read.
fn gdi_fill(mirror: &mut Frame, origin: (i32, i32), areas: &[Rect]) -> bool {
    for a in areas {
        let a = a.clip_to(&mirror.bounds());
        if a.is_empty() {
            continue;
        }
        let Ok(g) = Gdi::open(a.translate(origin.0, origin.1)) else {
            return false;
        };
        // SAFETY: BitBlt from the screen DC into the DIB `g` owns, sized a.w x a.h.
        unsafe {
            let screen = GetDC(None);
            let ok = BitBlt(g.dc, 0, 0, a.w, a.h, Some(screen), origin.0 + a.x, origin.1 + a.y, SRCCOPY);
            ReleaseDC(None, screen);
            if ok.is_err() {
                return false;
            }
            let s = std::slice::from_raw_parts(g.bits, (a.w * a.h) as usize);
            for y in 0..a.h {
                for x in 0..a.w {
                    mirror.set(a.x + x, a.y + y, s[(y * a.w + x) as usize] | 0xff00_0000);
                }
            }
        }
        drop(g);
    }
    true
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::pack;

    const B: Rect = Rect::new(0, 0, 400, 300);

    fn area(v: &[Rect]) -> i64 {
        v.iter().map(|r| r.area()).sum()
    }

    #[test]
    fn nothing_exposed_when_masks_stay_or_grow() {
        let m = [Rect::new(10, 10, 50, 50)];
        assert!(exposed(&m, None, &m, None, B).is_empty());
        let bigger = [Rect::new(0, 0, 100, 100)];
        assert!(exposed(&m, None, &bigger, None, B).is_empty());
    }

    #[test]
    fn a_mask_that_moves_exposes_what_it_left() {
        let before = [Rect::new(100, 100, 80, 60)];
        let after = [Rect::new(140, 100, 80, 60)];
        let e = exposed(&before, None, &after, None, B);
        assert_eq!(area(&e), 40 * 60, "{e:?}");
        assert!(e.iter().all(|r| Rect::new(100, 100, 40, 60).contains(r)), "{e:?}");
        // Gone entirely.
        assert_eq!(area(&exposed(&before, None, &[], None, B)), 80 * 60);
    }

    #[test]
    fn allow_list_masks_and_limits() {
        // Allow-list masks: everything but a window, as `Store::masks` builds them.
        let all = Rect::new(-100_000, -100_000, 200_000, 200_000);
        let win = Rect::new(50, 50, 200, 100);
        let cover = Rect::new(150, 80, 60, 40);
        let old = crate::geom::subtract_all(&[all], &crate::geom::subtract_all(&[win], &[cover]));
        let new = crate::geom::subtract_all(&[all], &[win]);
        let e = exposed(&old, Some(win), &new, Some(win), B);
        assert_eq!(area(&e), cover.area(), "{e:?}");
        // A wider limit exposes the added strip.
        let e = exposed(&[], Some(Rect::new(0, 0, 100, 100)), &[], Some(Rect::new(0, 0, 120, 100)), B);
        assert_eq!(e, vec![Rect::new(100, 0, 20, 100)]);
    }

    /// The torture test's failure, replayed: a mirror kept from dirty rects under a mask that
    /// moves. Without the exposed areas the mirror mixes two frames; with them it equals the screen.
    #[test]
    fn replay_mask_move_keeps_the_mirror_whole() {
        let bg = pack(0x20, 0x21, 0x24);
        let ink = pack(0x53, 0x53, 0x53);
        let screen = |t: i32| {
            let mut f = Frame::new(200, 100, bg);
            // The still sprite: it does not move, but one frame of its animation (t >= 3)
            // differs, while a window covers it.
            f.fill(Rect::new(20, 40, 30, if t >= 3 { 34 } else { 30 }), ink);
            f.fill(Rect::new(180 - t * 10, 60, 10, 20), ink); // obstacle
            f
        };
        // Copies only `dirty` minus `excl`, as `Dup::take` does, plus `exposed` when `fix`.
        let run = |fix: bool| {
            let mut mirror = Frame::new(200, 100, 0xff00_0000);
            let mut synced: Vec<Rect> = Vec::new();
            let mut first = true;
            for t in 0..12 {
                let cur = screen(t);
                // A window over the sprite for t in 2..6 (a pop-up, say), then gone.
                let excl: Vec<Rect> = if (2..6).contains(&t) {
                    vec![Rect::new(10, 30, 60, 50)]
                } else {
                    vec![]
                };
                // Each frame redraws the obstacle's path (right of the sprite).
                let mut dirty = if first {
                    vec![cur.bounds()]
                } else {
                    vec![Rect::new(60, 60, 140, 20)]
                };
                // The window appears: the sprite is redrawn under it.
                if t == 2 || t == 6 {
                    dirty.push(Rect::new(10, 30, 60, 50));
                }
                if t == 3 {
                    dirty.push(Rect::new(10, 30, 60, 50));
                }
                // The mask lags the window by one frame: at t == 6 the window is gone but the
                // mask is still there, so that frame's dirty rect is not copied.
                let excl = if t == 6 { vec![Rect::new(10, 30, 60, 50)] } else { excl };
                let mut areas = crate::geom::subtract_all(&dirty, &excl);
                if fix && !first {
                    areas.extend(exposed(&synced, None, &excl, None, cur.bounds()));
                }
                for a in areas {
                    mirror.blit_from(&cur, a);
                }
                synced = excl;
                first = false;
            }
            mirror == screen(11)
        };
        assert!(!run(false), "the replay should show the stale area without the fix");
        assert!(run(true));
    }
}
