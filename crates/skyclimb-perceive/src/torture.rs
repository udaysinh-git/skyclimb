//! `skyclimb-perceive torture`: a capture torture test on a window of our own on the second
//! display (x >= 2560), at most 640x240, a few seconds per run.
//!
//! The window shows a dark page (#202124) with a stationary sprite (#535353) at a known place,
//! three obstacles (#535353) moving left at 360 to 780 px/s, a pulsing square and a frame-number
//! bar code. It is drawn at the display rate through a DXGI flip-model swap chain (or GDI with
//! `--gdi`). The real capture runs against it (DXGI duplication limited to the window, allow-list
//! mode, only our window allowed) and every evaluation of a watched region over the window is
//! compared with what was drawn in the frame the bar code names:
//!
//! - the stationary sprite's blob box against its known box, every frame;
//! - each obstacle's blob box against the box drawn in that frame, and against where the
//!   obstacle was at the frame's capture time (error in frames of motion);
//! - the sprite tracker's box for the stationary sprite (the window is fed as a canvas).
//!
//! Options: `--partial` presents with dirty rects (what a browser does), `--gdi` draws with GDI,
//! `--overlap` puts a second window of ours over part of the obstacle lane (masked: only the
//! test window is allowed), `--odd` places the window at an odd physical position (a fractional
//! logical position when scaling is above 100%), `--secs N` (default 6, at most 12).
//!
//! Pixels stay in memory only while one evaluation is checked; nothing is saved or printed.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use skyclimb_perceive::feed::{FeedEvent, UiaWindow};
use skyclimb_perceive::live::WakeKind;
use skyclimb_perceive::perceive::Perceiver;
use skyclimb_perceive::store::Store;
use skyclimb_perceive::{ColourQuery, Rect, RegionSpec, Settings};

use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_PRESENT, DXGI_PRESENT_PARAMETERS, DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory1, IDXGIFactory2, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, DIB_RGB_COLORS, EndPaint, FillRect, GetDC, GetStockObject, HBRUSH,
    MONITOR_DEFAULTTONEAREST, MonitorFromPoint, PAINTSTRUCT, ReleaseDC, SetDIBitsToDevice, WHITE_BRUSH,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

// ---- The picture --------------------------------------------------------------------------------

pub const W: i32 = 640;
pub const H: i32 = 240;
const BG: u32 = 0xff20_2124;
const INK: u32 = 0xff53_5353;
const BAR: u32 = 0xffe8_eaed;

/// The stationary sprite: a small dinosaur, as rects relative to its top left (4-connected).
const STILL_AT: (i32, i32) = (60, 110);
const STILL_PARTS: &[(i32, i32, i32, i32)] = &[
    (22, 0, 20, 14), // head
    (6, 12, 30, 22), // body
    (0, 16, 8, 6),   // tail
    (12, 34, 6, 10), // legs
    (26, 34, 6, 10),
];

fn still_box() -> Rect {
    let mut r = Rect::default();
    for p in STILL_PARTS {
        r = r.union(&Rect::new(STILL_AT.0 + p.0, STILL_AT.1 + p.1, p.2, p.3));
    }
    r
}

/// Obstacles: width, height, speed px/s, phase px. They sit on a lane whose bottom is y = 214.
const OBST: &[(i32, i32, f64, f64)] = &[(16, 34, 360.0, 0.0), (24, 40, 570.0, 260.0), (12, 28, 780.0, 480.0)];
const LANE_BOTTOM: i32 = 214;
/// Bar code: 16 bits of the frame number at y 4..12, their complement at y 14..22.
const BITS: i32 = 16;
const PULSE: Rect = Rect::new(600, 8, 24, 24);

/// Where obstacle `k` is at `t` seconds (client x, fractional), wrapping around the window.
pub fn obst_x(k: usize, t: f64) -> f64 {
    let (w, _, v, phase) = OBST[k];
    let period = (W + w + 40) as f64;
    let travelled = (v * t + phase).rem_euclid(period);
    W as f64 + 20.0 - travelled
}

pub fn obst_rect(k: usize, x: i32) -> Rect {
    let (w, h, _, _) = OBST[k];
    Rect::new(x, LANE_BOTTOM - h, w, h)
}

/// Draws frame `id` with obstacles at `xs` (client pixels) into `px` (W x H, 0xAARRGGBB).
pub fn draw(px: &mut [u32], id: u32, xs: &[i32]) {
    px.fill(BG);
    let mut fill = |r: Rect, c: u32| {
        let r = r.clip_to(&Rect::new(0, 0, W, H));
        for y in r.y..r.bottom() {
            let a = (y * W + r.x) as usize;
            px[a..a + r.w as usize].fill(c);
        }
    };
    for p in STILL_PARTS {
        fill(Rect::new(STILL_AT.0 + p.0, STILL_AT.1 + p.1, p.2, p.3), INK);
    }
    for (k, x) in xs.iter().enumerate() {
        fill(obst_rect(k, *x), INK);
    }
    for i in 0..BITS {
        let on = id >> i & 1 == 1;
        fill(Rect::new(8 + i * 8, 4, 8, 8), if on { BAR } else { BG });
        fill(Rect::new(8 + i * 8, 14, 8, 8), if on { BG } else { BAR });
    }
    // The pulsing square: a colour far from the ink.
    let phase = (id % 30) * 8;
    fill(PULSE, 0xff00_0000 | (40 + phase) << 8 | 0xc0);
}

/// The frame number in a region's pixels (`rw` wide, the window at `off` inside the region), or
/// None when the bar code is torn (two frames mixed) or unreadable.
pub fn read_id(px: &[u32], rw: i32, off: (i32, i32)) -> Option<u32> {
    let at = |x: i32, y: i32| -> Option<bool> {
        let (x, y) = (x + off.0, y + off.1);
        let p = *px.get((y * rw + x) as usize)?;
        let l = ((p >> 16 & 255) + (p >> 8 & 255) + (p & 255)) / 3;
        Some(l > 128)
    };
    let mut id = 0u32;
    for i in 0..BITS {
        let a = at(12 + i * 8, 8)?;
        let b = at(12 + i * 8, 18)?;
        if a == b {
            return None;
        }
        if a {
            id |= 1 << i;
        }
    }
    Some(id)
}

/// Box error: the largest difference of any edge, in pixels.
pub fn box_err(a: Rect, b: Rect) -> i32 {
    (a.x - b.x)
        .abs()
        .max((a.y - b.y).abs())
        .max((a.right() - b.right()).abs())
        .max((a.bottom() - b.bottom()).abs())
}

// ---- Windows ------------------------------------------------------------------------------------

extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: standard window procedure. The test window is drawn by its painter; the overlapping
    // window is plain white.
    unsafe {
        if m == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            if GetPropW(h, w!("skyclimb-overlap")).0 as usize == 1 {
                let mut r = RECT::default();
                let _ = GetClientRect(h, &mut r);
                FillRect(dc, &r, HBRUSH(GetStockObject(WHITE_BRUSH).0));
            }
            let _ = EndPaint(h, &ps);
            return LRESULT(0);
        }
        if m == WM_ERASEBKGND {
            return LRESULT(1);
        }
        DefWindowProcW(h, m, wp, lp)
    }
}

fn create(x: i32, y: i32, w: i32, h: i32, overlap: bool) -> Result<HWND, String> {
    // SAFETY: plain topmost tool windows that never take focus.
    unsafe {
        let inst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: inst.into(),
            lpszClassName: w!("SkyclimbPerceiveTorture"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let h = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            w!("SkyclimbPerceiveTorture"),
            if overlap {
                w!("skyclimb-perceive torture overlap")
            } else {
                w!("skyclimb-perceive torture")
            },
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(inst.into()),
            None,
        )
        .map_err(|e| e.to_string())?;
        if overlap {
            let _ = SetPropW(h, w!("skyclimb-overlap"), Some(windows::Win32::Foundation::HANDLE(1 as _)));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, true);
        }
        Ok(h)
    }
}

/// The windows the store is fed: the test window (`w1`, the only one allowed), the overlapping
/// window (`w2`) and every other visible top-level window above them as a mask, so whatever
/// comes over the test window is never read (others get no title or app). Also whether a window
/// not ours lies over the test window (a run then stops: the owner is using the screen there).
/// `phantom`: a masked window listed on top that is not on screen (a pop-up that has closed but
/// is still in the last list the store got).
fn window_list_and(hwnd: HWND, ov: Option<HWND>, phantom: Option<Rect>) -> (Vec<UiaWindow>, bool) {
    let win = screen_rect(hwnd);
    let mut above: Vec<HWND> = Vec::new();
    // SAFETY: z-order walk and plain queries.
    unsafe {
        let mut h = hwnd;
        while let Ok(prev) = GetWindow(h, GW_HWNDPREV) {
            if prev.is_invalid() || above.len() > 4096 {
                break;
            }
            above.push(prev);
            h = prev;
        }
    }
    above.reverse(); // top first
    let mut out = Vec::new();
    let mut z = 0u32;
    let mut foreign = false;
    if let Some(r) = phantom {
        out.push(UiaWindow {
            n: 999,
            rect: r,
            own: true,
            z,
            ..UiaWindow::default()
        });
        z += 1;
    }
    for h in above {
        // SAFETY: plain query.
        if !unsafe { IsWindowVisible(h) }.as_bool() {
            continue;
        }
        let r = screen_rect(h);
        let mine = Some(h) == ov;
        foreign |= !mine && r.overlaps(&win);
        out.push(UiaWindow {
            n: if mine { 2 } else { 1000 + z },
            hwnd: h.0 as isize,
            pid: if mine { std::process::id() } else { 0 },
            title: if mine {
                "skyclimb-perceive torture overlap".into()
            } else {
                String::new()
            },
            app: if mine { "skyclimb-perceive.exe".into() } else { String::new() },
            rect: r,
            own: !mine,
            z,
            minimized: false,
        });
        z += 1;
    }
    out.push(UiaWindow {
        n: 1,
        hwnd: hwnd.0 as isize,
        pid: std::process::id(),
        title: "skyclimb-perceive torture".into(),
        app: "skyclimb-perceive.exe".into(),
        rect: screen_rect(hwnd),
        own: false,
        z,
        minimized: false,
    });
    (out, foreign)
}

fn pump() {
    // SAFETY: message loop of this thread.
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn screen_rect(h: HWND) -> Rect {
    let mut r = RECT::default();
    // SAFETY: our own window.
    unsafe {
        let _ = GetWindowRect(h, &mut r);
    }
    Rect::ltrb(r.left, r.top, r.right, r.bottom)
}

/// True when every sampled point of `r` shows one of `ours` (nothing else covers the window).
fn only_ours(r: Rect, ours: &[HWND]) -> bool {
    for gy in 0..6 {
        for gx in 0..16 {
            let p = POINT {
                x: r.x + 2 + gx * (r.w - 4) / 15,
                y: r.y + 2 + gy * (r.h - 4) / 5,
            };
            // SAFETY: plain query.
            let h = unsafe { WindowFromPoint(p) };
            if !ours.contains(&h) {
                return false;
            }
        }
    }
    true
}

// ---- Renderers ----------------------------------------------------------------------------------

enum Painter {
    Dxgi {
        _dev: ID3D11Device,
        ctx: ID3D11DeviceContext,
        swap: IDXGISwapChain1,
    },
    Gdi,
}

impl Painter {
    fn dxgi(h: HWND, adapter: u32) -> Result<Painter, String> {
        // SAFETY: D3D11/DXGI calls with checked results.
        unsafe {
            let f1 = CreateDXGIFactory1::<IDXGIFactory1>().map_err(|e| e.to_string())?;
            let ad = f1.EnumAdapters1(adapter).map_err(|e| e.to_string())?;
            let mut dev = None;
            let mut ctx = None;
            D3D11CreateDevice(
                &ad,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
            let dev: ID3D11Device = dev.ok_or("no device")?;
            let ctx = ctx.ok_or("no context")?;
            // One frame in flight: what is drawn shows at the next refresh.
            if let Ok(d1) = windows::core::Interface::cast::<windows::Win32::Graphics::Dxgi::IDXGIDevice1>(&dev) {
                let _ = d1.SetMaximumFrameLatency(1);
            }
            let f2: IDXGIFactory2 = f1.cast_to()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: W as u32,
                Height: H as u32,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_NONE,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            let swap = f2
                .CreateSwapChainForHwnd(&dev, h, &desc, None, None)
                .map_err(|e| format!("CreateSwapChainForHwnd: {e}"))?;
            Ok(Painter::Dxgi { _dev: dev, ctx, swap })
        }
    }

    /// Shows `px`; `dirty` (client rects) are passed to the compositor when not empty.
    fn show(&self, h: HWND, px: &[u32], dirty: &[Rect]) -> Result<(), String> {
        match self {
            Painter::Dxgi { ctx, swap, .. } => {
                // SAFETY: the back buffer is W x H BGRA; px holds W*H pixels.
                unsafe {
                    let bb: ID3D11Texture2D = swap.GetBuffer(0).map_err(|e| e.to_string())?;
                    ctx.UpdateSubresource(&bb, 0, None, px.as_ptr().cast(), (W * 4) as u32, 0);
                    if dirty.is_empty() {
                        swap.Present(1, DXGI_PRESENT(0)).ok().map_err(|e| e.to_string())?;
                    } else {
                        let mut rs: Vec<RECT> = dirty
                            .iter()
                            .map(|r| r.clip_to(&Rect::new(0, 0, W, H)))
                            .filter(|r| !r.is_empty())
                            .map(|r| RECT {
                                left: r.x,
                                top: r.y,
                                right: r.right(),
                                bottom: r.bottom(),
                            })
                            .collect();
                        let pp = DXGI_PRESENT_PARAMETERS {
                            DirtyRectsCount: rs.len() as u32,
                            pDirtyRects: rs.as_mut_ptr(),
                            pScrollRect: std::ptr::null_mut(),
                            pScrollOffset: std::ptr::null_mut(),
                        };
                        swap.Present1(1, DXGI_PRESENT(0), &pp).ok().map_err(|e| e.to_string())?;
                    }
                }
                Ok(())
            }
            Painter::Gdi => {
                // SAFETY: a DIB blit into our own window.
                unsafe {
                    let dc = GetDC(Some(h));
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: W,
                            biHeight: -H,
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    SetDIBitsToDevice(
                        dc,
                        0,
                        0,
                        W as u32,
                        H as u32,
                        0,
                        0,
                        0,
                        H as u32,
                        px.as_ptr().cast(),
                        &bmi,
                        DIB_RGB_COLORS,
                    );
                    ReleaseDC(Some(h), dc);
                }
                Ok(())
            }
        }
    }
}

trait CastTo {
    fn cast_to<T: windows::core::Interface>(&self) -> Result<T, String>;
}

impl CastTo for IDXGIFactory1 {
    fn cast_to<T: windows::core::Interface>(&self) -> Result<T, String> {
        windows::core::Interface::cast(self).map_err(|e| e.to_string())
    }
}

// ---- The run ------------------------------------------------------------------------------------

#[derive(Default)]
struct Opts {
    partial: bool,
    gdi: bool,
    overlap: bool,
    odd: bool,
    phantom: bool,
    secs: u64,
}

/// Where the overlapping window goes (client pixels of the test window), 1.2 s each, then it
/// hides for 1.2 s: over the right half of the stationary sprite, then over the obstacle lane.
const OV_PLACES: [Rect; 2] = [Rect::new(82, 96, 110, 80), Rect::new(400, 150, 120, 90)];
const OV_PHASE_S: f64 = 1.2;
/// How often the window list goes to the store.
const FEED_MS: u64 = 500;
/// After the overlapping window moves, what it covered stays masked until the next feed: checks
/// skip this long after a move.
const MASK_LAG_US: u64 = (FEED_MS + 150) * 1000;

/// The overlapping window's screen rect at `t_us` (None: hidden), from its history.
fn ov_during(hist: &[(u64, Option<Rect>)], from_us: u64, to_us: u64) -> Vec<Rect> {
    let mut out = Vec::new();
    let mut at_start = None;
    for (t, r) in hist {
        if *t <= from_us {
            at_start = *r;
        } else if *t <= to_us
            && let Some(r) = r
        {
            out.push(*r);
        }
    }
    out.extend(at_start);
    out
}

/// One evaluation of the watched region.
struct Rec {
    cap_us: u64,
    id: Option<u32>,
    blobs: Vec<Rect>,
}

#[derive(Default)]
struct Shared {
    recs: Vec<Rec>,
    /// (capture time, the sprite tracker's box of the stationary sprite).
    sprites: Vec<(u64, Option<Rect>)>,
}

fn pctl(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    if v.is_empty() {
        0.0
    } else {
        v[((v.len() - 1) as f64 * p).round() as usize]
    }
}

fn line(name: &str, v: &mut [f64], unit: &str) {
    let over = v.iter().filter(|e| **e > 1.0).count();
    let (p99, max) = (pctl(v, 0.99), pctl(v, 1.0));
    println!(
        "  {name:<44} n {:5}  p99 {p99:6.2} {unit}  max {max:6.2} {unit}  frames > 1: {over}",
        v.len()
    );
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut o = Opts {
        secs: 6,
        ..Default::default()
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--partial" => o.partial = true,
            "--gdi" => o.gdi = true,
            "--overlap" => o.overlap = true,
            "--odd" => o.odd = true,
            "--phantom" => o.phantom = true,
            "--secs" => {
                i += 1;
                o.secs = args.get(i).and_then(|s| s.parse().ok()).ok_or("--secs N")?;
            }
            x => return Err(format!("unknown option {x}")),
        }
        i += 1;
    }
    o.secs = o.secs.clamp(1, 12);

    let outs = skyclimb_perceive::capture::outputs();
    let second = outs
        .iter()
        .find(|o| o.rect.x >= 2560)
        .cloned()
        .ok_or("no display at x >= 2560: torture test skipped")?;
    // SAFETY: plain query.
    let dpi = unsafe {
        let m = MonitorFromPoint(
            POINT {
                x: second.rect.x + 10,
                y: second.rect.y + 10,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        dx
    };
    let mut x = second.rect.right() - W - 40;
    let y = second.rect.y + 160;
    if o.odd {
        // Odd physical pixels: at 125% or 150% the logical position is fractional.
        x |= 1;
        x += 2;
    } else {
        x &= !7;
    }
    let y = if o.odd { y | 1 } else { y & !7 };
    let scale = dpi as f64 / 96.0;
    println!(
        "torture: output {} at {:?}, scaling {:.0}%, window {}x{} at ({x},{y}) (logical {:.2},{:.2}), {} {}{}, {} s",
        second.device,
        second.rect,
        scale * 100.0,
        W,
        H,
        (x - second.rect.x) as f64 / scale,
        (y - second.rect.y) as f64 / scale,
        if o.gdi { "GDI" } else { "DXGI flip swap chain" },
        if o.partial { "with dirty rects" } else { "full presents" },
        if o.overlap { ", overlapped" } else { "" },
        o.secs
    );

    let hwnd = create(x, y, W, H, false)?;
    let mut ours = vec![hwnd];
    let ov = if o.overlap {
        let c = OV_PLACES[0];
        let h = create(x + c.x, y + c.y, c.w, c.h, true)?;
        ours.push(h);
        Some(h)
    } else {
        None
    };
    let result = run_with(&o, hwnd, ov, &ours, &second);
    // SAFETY: our own windows.
    unsafe {
        if let Some(h) = ov {
            let _ = DestroyWindow(h);
        }
        let _ = DestroyWindow(hwnd);
    }
    pump();
    result
}

fn run_with(o: &Opts, hwnd: HWND, ov: Option<HWND>, ours: &[HWND], second: &skyclimb_perceive::capture::OutputInfo) -> Result<(), String> {
    let painter = if o.gdi {
        Painter::Gdi
    } else {
        Painter::dxgi(hwnd, second.adapter)?
    };
    let mut px = vec![BG; (W * H) as usize];
    let t_start = Instant::now();
    // A few frames before capture starts.
    let xs0: Vec<i32> = (0..OBST.len()).map(|k| obst_x(k, 0.0).round() as i32).collect();
    draw(&mut px, 0, &xs0);
    for _ in 0..10 {
        pump();
        painter.show(hwnd, &px, &[])?;
        std::thread::sleep(Duration::from_millis(16));
    }
    let win = screen_rect(hwnd);
    if win.w != W || win.h != H {
        return Err(format!("window came out {win:?}"));
    }
    if !only_ours(win, ours) || window_list_and(hwnd, ov, None).1 {
        return Err("another window is over the test window: run skipped, nothing captured; retry later".into());
    }
    // The overlapping window's places over time (store clock), for the checks.
    let mut ov_hist: Vec<(u64, Option<Rect>)> = Vec::new();

    // The store, in allow-list mode with only the test window allowed.
    let settings = Settings {
        detector: false,
        ocr: false,
        ..Settings::default()
    };
    let mut p = Perceiver::new(Store::new(settings));
    p.set_allow(Some(vec![1]));
    let phantom0 = o.phantom.then(|| OV_PLACES[0].translate(win.x, win.y));
    p.feed(FeedEvent::Windows(window_list_and(hwnd, ov, phantom0).0));
    p.feed(FeedEvent::Foreground(1));
    p.feed(FeedEvent::Canvas { win: 1, rect: Some(win) });
    let live = p.live();
    if std::env::var_os("SKYCLIMB_TORTURE_DEBUG").is_some() {
        // What the first frames of a fresh duplication hold in our window (counts only).
        let o_partial = o.partial;
        let mut d = skyclimb_perceive::capture::Dup::open(second)?;
        let o = (second.rect.x, second.rect.y);
        d.limit = Some(win.translate(-o.0, -o.1));
        d.exclude = live.masks().iter().map(|m| m.translate(-o.0, -o.1)).collect();
        let fr = win.translate(-o.0, -o.1);
        for n in 0..6 {
            let what = match d.next(100) {
                skyclimb_perceive::capture::Next::Frame { update, .. } => format!(
                    "frame, {} dirty, {} px, {} moves",
                    update.dirty.len(),
                    update.dirty.iter().map(|r| r.area()).sum::<i64>(),
                    update.moves.len()
                ),
                x => format!("{x:?}"),
            };
            let mut black = 0;
            for y in fr.y..fr.bottom() {
                for x in fr.x..fr.right() {
                    black += (d.mirror.at(x, y) & 0xffffff == 0) as u32;
                }
            }
            eprintln!(
                "debug: probe {n}: {what}, present lag {} us, black pixels in our window {black}",
                d.present_lag_us
            );
            pump();
            // Only the pulsing square changes, and with --partial only it is presented as dirty.
            draw(&mut px, 0, &xs0);
            let pulse = (n as u32 + 1) * 8;
            for y in PULSE.y..PULSE.bottom() {
                for x in PULSE.x..PULSE.right() {
                    px[(y * W + x) as usize] = 0xff00_0000 | (40 + pulse) << 8 | 0xc0;
                }
            }
            painter.show(hwnd, &px, if o_partial { &[PULSE] } else { &[] })?;
        }
        // The mask goes: how long until the mirror shows what is under it?
        d.exclude.retain(|m| !m.overlaps(&fr));
        let lifted = Instant::now();
        let mut healed = None;
        while lifted.elapsed() < Duration::from_secs(2) {
            let _ = d.next(20);
            let mut black = 0;
            for y in fr.y..fr.bottom() {
                for x in fr.x..fr.right() {
                    black += (d.mirror.at(x, y) & 0xffffff == 0) as u32;
                }
            }
            if black == 0 {
                healed = Some(lifted.elapsed());
                break;
            }
            pump();
            painter.show(hwnd, &px, if o_partial { &[PULSE] } else { &[] })?;
        }
        eprintln!("debug: probe: mask lifted, mirror right after {healed:?} (None: still stale after 2 s)");
    }
    let still = still_box().translate(win.x, win.y);
    let watch = live.watch_region(RegionSpec::screen(win).colour(ColourQuery::new(0x535353, 10).min(30)).with_pixels());
    let shared = Arc::new(Mutex::new(Shared::default()));
    let sub = {
        let (watch, shared, live2) = (watch.clone(), shared.clone(), live.clone());
        let last = Mutex::new(0u64);
        live.subscribe(move |wk| match wk.kind {
            WakeKind::Regions => {
                let Some(fe) = watch.features() else { return };
                let mut l = last.lock().unwrap_or_else(|e| e.into_inner());
                if fe.evals == *l {
                    return;
                }
                *l = fe.evals;
                let id = fe
                    .pixels
                    .as_ref()
                    .and_then(|px| read_id(px, fe.rect.w, (win.x - fe.rect.x, win.y - fe.rect.y)));
                let blobs = fe
                    .colours
                    .first()
                    .map(|c| c.blobs.iter().map(|b| b.rect).collect())
                    .unwrap_or_default();
                if let Ok(mut s) = shared.lock() {
                    s.recs.push(Rec {
                        cap_us: fe.capture_us,
                        id,
                        blobs,
                    });
                }
            }
            WakeKind::Sprites => {
                let sn = live2.sprites();
                let r = sn
                    .sprites
                    .iter()
                    .filter(|s| s.rect.overlaps(&still))
                    .map(|s| s.rect)
                    .max_by_key(|r| r.area());
                if let Ok(mut s) = shared.lock() {
                    if std::env::var_os("SKYCLIMB_TORTURE_DEBUG").is_some() && s.sprites.len() < 4 {
                        let v: Vec<Rect> = sn.sprites.iter().map(|s| s.rect.translate(-win.x, -win.y)).collect();
                        eprintln!("debug: sprites (window pixels) {v:?}");
                    }
                    s.sprites.push((sn.capture_us, r));
                }
            }
            _ => {}
        })
    };
    let pm = Arc::new(Mutex::new(p));
    let svc = skyclimb_perceive::service::Service::start(
        pm.clone(),
        skyclimb_perceive::service::Options {
            limit: Some(win),
            ..Default::default()
        },
    );

    // Draw at the display rate; frame n's obstacle positions are kept as the truth.
    let mut truth: Vec<(u64, Vec<i32>)> = Vec::new();
    let t0 = Instant::now();
    let t0_us = live.us_at(t0);
    let mut prev: Vec<Rect> = Vec::new();
    let mut id: u32 = 1;
    let mut covered = false;
    let mut next_check = Instant::now() + Duration::from_secs(1);
    let mut ov_phase = usize::MAX;
    let mut next_feed = Instant::now() + Duration::from_millis(FEED_MS);
    if o.phantom {
        ov_hist.push((t0_us, Some(OV_PLACES[0].translate(win.x, win.y))));
        ov_hist.push((t0_us + (OV_PHASE_S * 1e6) as u64, None));
    }
    if let Some(h) = ov {
        ov_hist.push((t0_us, Some(screen_rect(h))));
        ov_phase = 0;
    }
    while t0.elapsed() < Duration::from_secs(o.secs) {
        pump();
        let tn = Instant::now();
        let t = tn.duration_since(t0).as_secs_f64();
        // The overlapping window moves on (or hides) every OV_PHASE_S seconds.
        if let Some(h) = ov {
            let phase = (t / OV_PHASE_S) as usize % 3;
            if phase != ov_phase {
                ov_phase = phase;
                // SAFETY: our own window.
                unsafe {
                    if let Some(c) = OV_PLACES.get(phase) {
                        let _ = SetWindowPos(
                            h,
                            Some(HWND_TOPMOST),
                            win.x + c.x,
                            win.y + c.y,
                            c.w,
                            c.h,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                    } else {
                        let _ = ShowWindow(h, SW_HIDE);
                    }
                }
                pump();
                // SAFETY: plain query.
                let shown = unsafe { IsWindowVisible(h) }.as_bool();
                ov_hist.push((live.now_us(), shown.then(|| screen_rect(h))));
            }
        }
        let xs: Vec<i32> = (0..OBST.len()).map(|k| obst_x(k, t).round() as i32).collect();
        draw(&mut px, id, &xs);
        let now_rects: Vec<Rect> = xs.iter().enumerate().map(|(k, x)| obst_rect(k, *x)).collect();
        let dirty: Vec<Rect> = if o.partial {
            let mut d: Vec<Rect> = now_rects.iter().chain(prev.iter()).copied().collect();
            d.push(Rect::new(8, 4, BITS * 8, 18));
            d.push(PULSE);
            d
        } else {
            Vec::new()
        };
        prev = now_rects;
        truth.push((live.us_at(tn), xs));
        painter.show(hwnd, &px, &dirty)?;
        if o.gdi {
            let next = tn + Duration::from_micros(16_667);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        id += 1;
        // The window list goes to the store twice a second, as the engine feeds it: masks follow
        // a window that moved up to FEED_MS late.
        if tn >= next_feed {
            next_feed = tn + Duration::from_millis(FEED_MS);
            // The phantom mask stays listed for the first OV_PHASE_S seconds, then goes.
            let phantom = (o.phantom && t < OV_PHASE_S).then(|| OV_PLACES[0].translate(win.x, win.y));
            let (list, foreign) = window_list_and(hwnd, ov, phantom);
            if foreign {
                covered = true;
                break;
            }
            if let Ok(mut p) = pm.lock() {
                p.feed(FeedEvent::Windows(list));
            }
            if std::env::var_os("SKYCLIMB_TORTURE_DEBUG").is_some() {
                let m: Vec<Rect> = live
                    .masks()
                    .iter()
                    .filter_map(|m| m.intersect(&win))
                    .map(|m| m.translate(-win.x, -win.y))
                    .collect();
                eprintln!("debug: t {:.2} s, masks in our window {m:?}", t);
            }
        }
        if Instant::now() >= next_check {
            next_check += Duration::from_secs(1);
            if !only_ours(win, ours) {
                covered = true;
                break;
            }
        }
    }
    let drawn = id - 1;
    std::thread::sleep(Duration::from_millis(100));
    let c = svc.counters.clone();
    svc.stop();
    live.unsubscribe(sub);
    drop(watch);
    if covered {
        return Err("another window came over the test window: run stopped, results dropped".into());
    }
    let gdi = c.gdi.load(Ordering::Relaxed);
    let sh = shared.lock().map_err(|e| e.to_string())?;

    // ---- Checks ----
    let mut e_still = Vec::new();
    let mut e_obst = Vec::new();
    let mut e_time = Vec::new();
    let mut e_time_frames = Vec::new();
    let mut lag = Vec::new();
    let (mut torn, mut missing_still, mut missing_obst) = (0, 0, 0);
    let mut id_of_cap: std::collections::HashMap<u64, u32> = std::collections::HashMap::new();
    let mut under_ov = 0;
    for r in &sh.recs {
        // Where the overlapping window was shortly before and at this capture: what it covered
        // is masked (legitimately cut) until the store hears the window moved.
        let ovs = ov_during(&ov_hist, r.cap_us.saturating_sub(MASK_LAG_US), r.cap_us + 20_000);
        let hidden = |t: &Rect| ovs.iter().any(|o| o.inflate(2, 2).overlaps(t));
        // The stationary sprite: the blob overlapping its box most.
        if hidden(&still) {
            under_ov += 1;
        } else {
            match r
                .blobs
                .iter()
                .filter(|b| b.overlaps(&still))
                .max_by_key(|b| b.intersect(&still).map(|i| i.area()).unwrap_or(0))
            {
                Some(b) => e_still.push(box_err(*b, still) as f64),
                None => missing_still += 1,
            }
        }
        let Some(fid) = r.id else {
            torn += 1;
            continue;
        };
        let Some((t_draw, xs)) = truth.get(fid as usize - 1).filter(|_| fid >= 1) else {
            torn += 1;
            continue;
        };
        id_of_cap.insert(r.cap_us, fid);
        lag.push(r.cap_us.saturating_sub(*t_draw) as f64 / 1000.0);
        for (k, x) in xs.iter().enumerate() {
            let tr = obst_rect(k, *x).translate(win.x, win.y);
            // Only obstacles fully in view, clear of the overlapping window and of each other
            // (they run at different speeds and pass one another).
            let crossing = xs
                .iter()
                .enumerate()
                .any(|(j, xj)| j != k && obst_rect(j, *xj).translate(win.x, win.y).inflate(48, 0).overlaps(&tr));
            if crossing || !win.inflate(-2, -2).contains(&tr) || hidden(&tr) {
                continue;
            }
            let Some(b) = r
                .blobs
                .iter()
                .filter(|b| b.overlaps(&tr.inflate(40, 0)))
                .min_by_key(|b| box_err(**b, tr))
            else {
                missing_obst += 1;
                continue;
            };
            e_obst.push(box_err(*b, tr) as f64);
            if box_err(*b, tr) > 1 && std::env::var_os("SKYCLIMB_TORTURE_DEBUG").is_some() {
                let prev = truth.get(fid as usize - 2).map(|p| obst_rect(k, p.1[k]));
                let next = truth.get(fid as usize).map(|p| obst_rect(k, p.1[k]));
                eprintln!(
                    "debug: frame {fid} obstacle {k}: drawn {:?}, found {:?}, drawn in frame before {prev:?}, after {next:?}",
                    obst_rect(k, *x),
                    b.translate(-win.x, -win.y)
                );
            }
            // Against where it was at the frame's capture time.
            let t_cap = (r.cap_us as f64 - t0_us as f64) / 1e6;
            let want = obst_x(k, t_cap) + win.x as f64;
            let jump = (obst_x(k, t_cap) - *x as f64).abs();
            if jump < 200.0 {
                let e = (b.x as f64 - want).abs();
                e_time.push(e);
                e_time_frames.push(e / (OBST[k].2 / 60.0));
            }
        }
    }
    let mut e_sprite = Vec::new();
    let mut missing_sprite = 0;
    for (cap, r) in &sh.sprites {
        let ovs = ov_during(&ov_hist, cap.saturating_sub(MASK_LAG_US), cap + 20_000);
        if !id_of_cap.contains_key(cap) || ovs.iter().any(|o| o.inflate(2, 2).overlaps(&still)) {
            continue;
        }
        match r {
            Some(r) => e_sprite.push(box_err(*r, still) as f64),
            None => missing_sprite += 1,
        }
    }
    let frames = c.frames.load(Ordering::Relaxed);
    println!(
        "  capture {} ({} reopened): {} frames drawn, {} captured, {} region evaluations, {} with a torn or unreadable bar code",
        if gdi { "GDI fallback" } else { "DXGI duplication" },
        c.lost.load(Ordering::Relaxed),
        drawn,
        frames,
        sh.recs.len(),
        torn
    );
    line("stationary sprite, region blob box error", &mut e_still, "px");
    println!("  {:<44} {missing_still}", "evaluations without the stationary sprite");
    if ov.is_some() {
        println!("  {:<44} {under_ov}", "evaluations with our window over it (skipped)");
    }
    line("stationary sprite, sprite tracker box error", &mut e_sprite, "px");
    println!("  {:<44} {missing_sprite}", "sprite snapshots without it");
    line("obstacles vs the frame the bar code names", &mut e_obst, "px");
    println!("  {:<44} {missing_obst}", "obstacles in view but not found");
    line("obstacles vs their place at capture time", &mut e_time, "px");
    let mut f2 = e_time_frames.clone();
    println!(
        "  {:<44} p50 {:.2}  p99 {:.2}  max {:.2} frames",
        "same, in frames of motion",
        pctl(&mut f2.clone(), 0.5),
        pctl(&mut f2.clone(), 0.99),
        pctl(&mut f2, 1.0)
    );
    println!(
        "  capture time minus draw time: p50 {:.1} ms, p99 {:.1} ms",
        pctl(&mut lag.clone(), 0.5),
        pctl(&mut lag, 0.99)
    );
    println!("  took {:.1} s; no pixels were saved or printed", t_start.elapsed().as_secs_f64());
    Ok(())
}
