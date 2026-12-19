//! A stand-in for Chrome's offline dinosaur runner, opened by the test window with
//! `SKYCLIMB_TEST_DINO=1` as "skyclimb test dino". Same geometry, speeds and rules as Chromium's
//! `offline.js` (600x150 canvas at `SKYCLIMB_TEST_DINO_SCALE`, default 1; T-rex 44x47 at x 50,
//! ducking 59x25; cacti 17x35 and 25x50 in groups of up to three; pterodactyls 46x40 at y 100, 75
//! or 50 from speed 8.5; speed 6 rising by 0.001 a drawn frame to 13; gaps `width * speed + minGap * 0.6`
//! up to 1.5 times that; jump velocity -10 - speed / 10, gravity 0.6, max jump height 30, letting
//! go above the minimum height ends the rise, Down while jumping drops and a drop that lands
//! ducks until Down is let go, the T-rex moves whole pixels per update; colours invert for 12 s
//! every 700 points). Driven
//! by elapsed time, painted double-buffered about 64 times a second.
//!
//! Space or Up jumps, Down ducks; after a crash, Space restarts after 1.2 s. `Results` (a read-only
//! edit) says `score S | best B | crashes C | top N s | speed X | night 0|1 | jumps J | ducks D`,
//! where `top` is the longest stretch survived at top speed. Environment: `SKYCLIMB_TEST_DINO_SEED`
//! (obstacles), `SKYCLIMB_TEST_DINO_SPEED` (starting speed, 6 to 13), `SKYCLIMB_TEST_DINO_HZ`
//! (the display rate whose frames the speed rises by, default 60).

use std::sync::Mutex;
use std::time::Instant;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DeleteDC, DeleteObject, EndPaint, FillRect, HGDIOBJ, InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetDlgItem, GetParent, HMENU, RegisterClassW, SW_SHOWNOACTIVATE, SendMessageW, SetDlgItemTextW,
    SetTimer, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_GETDLGCODE, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_PAINT, WM_TIMER,
    WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_TOPMOST, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

pub const DINO_TITLE: &str = "skyclimb test dino";
pub const DINO_CLASS: &str = "SkyclimbTestDinoMain";
/// The game's canvas, in game pixels (times the scale on screen).
pub const W: i32 = 600;
pub const H: i32 = 150;
const ID_GAME: i32 = 420;
const ID_RESULTS: i32 = 421;
const TIMER: usize = 51;
const MS_PER_FRAME: f64 = 1000.0 / 60.0;
const GROUND_Y: f64 = (H - 47 - 10) as f64; // 93
const TREX_X: f64 = 50.0;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Small,
    Large,
    Bird,
}

#[derive(Clone, Copy)]
struct Obstacle {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    speed_offset: f64,
    gap: f64,
}

struct Game {
    rng: u64,
    scale: i32,
    start_speed: f64,
    speed: f64,
    hz: f64,
    distance: f64,
    y: f64,
    vy: f64,
    jumping: bool,
    reached_min: bool,
    speed_drop: bool,
    ducking: bool,
    jump_held: bool,
    obstacles: Vec<Obstacle>,
    history: Vec<Kind>,
    crashed: Option<Instant>,
    /// Waits for the first Space or Up, as the real game does.
    started: bool,
    last: Option<Instant>,
    best: u32,
    crashes: u32,
    top_since: Option<Instant>,
    top_best: f64,
    invert_since: Option<Instant>,
    invert_at: u32,
    jumps: u32,
    ducks: u32,
    /// Gap from the T-rex's front to the nearest obstacle at each jump press (game pixels).
    gaps: Vec<i32>,
    /// What the last crash was: the T-rex's y, ducking, and the obstacle's box.
    last_crash: String,
    events: Vec<String>,
}

static GAME: Mutex<Option<Game>> = Mutex::new(None);

fn game<R>(f: impl FnOnce(&mut Game) -> R) -> Option<R> {
    let mut g = GAME.lock().unwrap_or_else(|e| e.into_inner());
    g.as_mut().map(f)
}

impl Game {
    fn new(seed: u64, scale: i32, start_speed: f64) -> Game {
        Game {
            rng: seed.max(1),
            scale,
            start_speed,
            speed: start_speed,
            hz: std::env::var("SKYCLIMB_TEST_DINO_HZ")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(60.0),
            distance: 0.0,
            y: GROUND_Y,
            vy: 0.0,
            jumping: false,
            reached_min: false,
            speed_drop: false,
            ducking: false,
            jump_held: false,
            obstacles: Vec::new(),
            history: Vec::new(),
            crashed: None,
            started: false,
            last: None,
            best: 0,
            crashes: 0,
            top_since: None,
            top_best: 0.0,
            invert_since: None,
            invert_at: 700,
            jumps: 0,
            ducks: 0,
            gaps: Vec::new(),
            last_crash: String::new(),
            events: Vec::new(),
        }
    }

    fn rand(&mut self) -> f64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 11) as f64 / (1u64 << 53) as f64
    }

    fn score(&self) -> u32 {
        (self.distance * 0.025).floor() as u32
    }

    fn restart(&mut self) {
        self.speed = self.start_speed;
        self.distance = 0.0;
        self.y = GROUND_Y;
        self.vy = 0.0;
        self.jumping = false;
        self.ducking = false;
        self.speed_drop = false;
        self.obstacles.clear();
        self.history.clear();
        self.crashed = None;
        self.top_since = None;
        self.invert_since = None;
        self.invert_at = 700;
    }

    fn spawn(&mut self) {
        let mut kinds = vec![Kind::Small, Kind::Large];
        if self.speed >= 8.5 {
            kinds.push(Kind::Bird);
        }
        // At most two of a kind in a row.
        let mut kind = kinds[(self.rand() * kinds.len() as f64) as usize % kinds.len()];
        if self.history.len() >= 2 && self.history[self.history.len() - 2..].iter().all(|k| *k == kind) {
            kind = if kind == Kind::Small { Kind::Large } else { Kind::Small };
        }
        let (w, h, y, multiple, min_gap) = match kind {
            Kind::Small => (17.0, 35.0, 105.0, 4.0, 120.0),
            Kind::Large => (25.0, 50.0, 90.0, 7.0, 120.0),
            Kind::Bird => {
                let ys = [100.0, 75.0, 50.0];
                let y = ys[(self.rand() * 3.0) as usize % 3];
                (46.0, 40.0, y, 999.0, 150.0)
            }
        };
        let size = if self.speed > multiple {
            1 + (self.rand() * 3.0) as usize % 3
        } else {
            1
        };
        let width = w * size as f64;
        let gap_min = (width * self.speed + min_gap * 0.6).round();
        let gap = gap_min + (self.rand() * (gap_min * 1.5 - gap_min)).round();
        let speed_offset = if kind == Kind::Bird {
            if self.rand() > 0.5 { 0.8 } else { -0.8 }
        } else {
            0.0
        };
        self.obstacles.push(Obstacle {
            x: W as f64,
            y,
            w: width,
            h,
            speed_offset,
            gap,
        });
        self.history.push(kind);
    }

    /// The T-rex's collision box (inset like the game's boxes).
    fn trex_box(&self) -> (f64, f64, f64, f64) {
        if self.ducking && !self.jumping {
            (TREX_X + 2.0, GROUND_Y + 22.0 + 4.0, 55.0, 17.0)
        } else {
            (TREX_X + 8.0, self.y + 4.0, 28.0, 41.0)
        }
    }

    fn step(&mut self, now: Instant) {
        let dt = self
            .last
            .map_or(MS_PER_FRAME, |l| now.duration_since(l).as_secs_f64() * 1000.0)
            .min(100.0);
        self.last = Some(now);
        if self.crashed.is_some() || !self.started {
            return;
        }
        let frames = dt / MS_PER_FRAME;
        // The T-rex.
        if self.jumping {
            let v = if self.speed_drop { self.vy * 3.0 } else { self.vy };
            // Whole pixels per update, as Chrome moves it: near the top the move rounds to 0
            // and the T-rex hangs there for a few updates.
            self.y += (v * frames).round();
            self.vy += 0.6 * frames;
            if self.y < GROUND_Y - 30.0 || self.speed_drop {
                self.reached_min = true;
            }
            // Released after the minimum height, or the maximum height reached: fall.
            // At the maximum height the rise slows to the drop speed (Chrome's endJump).
            if self.y < 30.0 || self.speed_drop {
                self.vy = self.vy.max(-5.0);
            }
            if self.y >= GROUND_Y {
                self.y = GROUND_Y;
                self.jumping = false;
                // Chrome turns a fast drop that lands into a duck, until Down is let go.
                if self.speed_drop {
                    self.ducking = true;
                }
                self.speed_drop = false;
                self.vy = 0.0;
            }
        }
        // Obstacles.
        for o in &mut self.obstacles {
            o.x -= (self.speed + o.speed_offset) * frames;
        }
        self.obstacles.retain(|o| o.x + o.w > 0.0);
        let need = match self.obstacles.last() {
            None => true,
            Some(o) => o.x + o.w + o.gap < W as f64,
        };
        if need && self.obstacles.len() < 4 {
            self.spawn();
        }
        // Collision.
        let (tx, ty, tw, th) = self.trex_box();
        let hit = self.obstacles.iter().find(|o| {
            let (ox, oy, ow, oh) = (o.x + 2.0, o.y + 2.0, o.w - 4.0, o.h - 4.0);
            tx < ox + ow && ox < tx + tw && ty < oy + oh && oy < ty + th
        });
        if let Some(o) = hit {
            self.last_crash = format!(
                "y {:.0} {} obstacle x {:.0} y {:.0} {:.0}x{:.0} speed {:.1}",
                self.y,
                if self.ducking {
                    "ducking"
                } else if self.jumping {
                    "jumping"
                } else {
                    "running"
                },
                o.x,
                o.y,
                o.w,
                o.h,
                self.speed
            );
            self.crashed = Some(now);
            self.crashes += 1;
            self.best = self.best.max(self.score());
            self.top_since = None;
            self.last_crash.push_str(&format!(" | keys {}", self.events.join(" ")));
            return;
        }
        // Speed, distance, night mode, time at top speed.
        self.distance += self.speed * frames;
        if self.speed < 13.0 {
            // Chrome adds 0.001 on every drawn frame: on a 240 Hz display four times as fast as
            // at 60 Hz. `SKYCLIMB_TEST_DINO_HZ` (default 60) sets the display rate copied.
            self.speed = (self.speed + 0.001 * frames * self.hz / 60.0).min(13.0);
        }
        if self.speed >= 12.99 {
            let t = *self.top_since.get_or_insert(now);
            self.top_best = self.top_best.max(now.duration_since(t).as_secs_f64());
        }
        if self.score() >= self.invert_at {
            self.invert_at += 700;
            self.invert_since = Some(now);
        }
        if self.invert_since.is_some_and(|t| now.duration_since(t).as_secs_f64() > 12.0) {
            self.invert_since = None;
        }
    }

    fn results(&self) -> String {
        format!(
            "score {} | best {} | crashes {} | top {:.1} s | speed {:.2} | night {} | jumps {} | ducks {} | gaps {:?} | crash {} | keys {}",
            self.score(),
            self.best.max(self.score()),
            self.crashes,
            self.top_best,
            self.speed,
            u8::from(self.invert_since.is_some()),
            self.jumps,
            self.ducks,
            &self.gaps[self.gaps.len().saturating_sub(8)..],
            self.last_crash,
            self.events.join(" ")
        )
    }

    fn key(&mut self, vk: usize, down: bool) {
        if self.started && self.crashed.is_none() {
            let front = TREX_X + 44.0;
            let gap = self
                .obstacles
                .iter()
                .filter(|o| o.x + o.w > front)
                .map(|o| o.x - front)
                .fold(9999.0, f64::min);
            let state = if self.jumping {
                "j"
            } else if self.ducking {
                "d"
            } else {
                "r"
            };
            let k = match vk {
                0x20 | 0x26 => "S",
                0x28 => "D",
                _ => "?",
            };
            self.events.push(format!("{k}{}{state}{gap:.0}", if down { "v" } else { "^" }));
            if self.events.len() > 10 {
                self.events.remove(0);
            }
        }
        match (vk, down) {
            (0x20 | 0x26, true) => {
                self.jump_held = true;
                self.started = true;
                if let Some(t) = self.crashed {
                    if t.elapsed().as_millis() >= 1200 {
                        self.restart();
                    }
                } else if !self.jumping && !self.ducking {
                    self.jumping = true;
                    self.reached_min = false;
                    self.vy = -10.0 - self.speed / 10.0;
                    self.jumps += 1;
                    let front = TREX_X + 44.0;
                    let gap = self
                        .obstacles
                        .iter()
                        .filter(|o| o.x + o.w > front)
                        .map(|o| o.x - front)
                        .fold(f64::MAX, f64::min);
                    self.gaps.push(if gap == f64::MAX { -999 } else { gap as i32 });
                }
            }
            // Chrome ends a jump early only when Space is let go above the minimum height.
            (0x20 | 0x26, false) => {
                self.jump_held = false;
                if self.jumping && self.reached_min {
                    self.vy = self.vy.max(-5.0);
                }
            }
            (0x28, true) => {
                if self.jumping {
                    self.speed_drop = true;
                } else if !self.ducking {
                    self.ducking = true;
                    self.ducks += 1;
                }
            }
            (0x28, false) => {
                self.ducking = false;
                self.speed_drop = false;
            }
            _ => {}
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Paints the game into `dc` (WM_PAINT, or a PrintWindow's WM_PRINTCLIENT).
fn paint_to(dc: windows::Win32::Graphics::Gdi::HDC) {
    let Some((scale, night, trex, obs, text, over)) = game(|g| {
        let (tx, ty, tw, th) = if g.ducking && !g.jumping {
            (TREX_X, GROUND_Y + 22.0, 59.0, 25.0)
        } else {
            (TREX_X, g.y, 44.0, 47.0)
        };
        let obs: Vec<(f64, f64, f64, f64)> = g.obstacles.iter().map(|o| (o.x, o.y, o.w, o.h)).collect();
        let best = g.best.max(g.score());
        (
            g.scale,
            g.invert_since.is_some(),
            (tx, ty, tw, th),
            obs,
            format!("HI {best:05}  {:05}", g.score()),
            g.crashed.is_some(),
        )
    }) else {
        return;
    };
    unsafe {
        let (cw, ch) = (W * scale, H * scale);
        let mem = CreateCompatibleDC(Some(dc));
        let bmp = CreateCompatibleBitmap(dc, cw, ch);
        let old_bmp = SelectObject(mem, HGDIOBJ(bmp.0));
        // Day: #535353 on #f7f7f7. Night: the page's invert filter.
        let (bg, fg) = if night {
            (0x0008_0808, 0x00ac_acac)
        } else {
            (0x00f7_f7f7, 0x0053_5353)
        };
        let fill = |r: (f64, f64, f64, f64), c: u32| {
            let b = CreateSolidBrush(COLORREF(c));
            let rc = RECT {
                left: (r.0 * scale as f64) as i32,
                top: (r.1 * scale as f64) as i32,
                right: ((r.0 + r.2) * scale as f64) as i32,
                bottom: ((r.1 + r.3) * scale as f64) as i32,
            };
            FillRect(mem, &rc, b);
            let _ = DeleteObject(HGDIOBJ(b.0));
        };
        fill((0.0, 0.0, W as f64, H as f64), bg);
        // The ground line.
        fill((0.0, 139.0, W as f64, 1.0), fg);
        fill(trex, fg);
        for o in obs {
            fill(o, fg);
        }
        let font = CreateFontW(
            -13 * scale,
            0,
            0,
            0,
            700,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Consolas"),
        );
        let old_font = SelectObject(mem, HGDIOBJ(font.0));
        let _ = SetBkMode(mem, TRANSPARENT);
        let _ = SetTextColor(mem, COLORREF(fg));
        let t: Vec<u16> = text.encode_utf16().collect();
        let _ = TextOutW(mem, (W - 150) * scale, 5 * scale, &t);
        if over {
            let t: Vec<u16> = "G A M E  O V E R".encode_utf16().collect();
            // Where Chrome draws it: centred, 11 px tall at y 42.
            let _ = TextOutW(mem, 225 * scale, 40 * scale, &t);
        }
        SelectObject(mem, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = BitBlt(dc, 0, 0, cw, ch, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
    }
}

fn paint(h: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(h, &mut ps);
        paint_to(dc);
        let _ = EndPaint(h, &ps);
    }
}

extern "system" fn game_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_LBUTTONDOWN => {
                let _ = SetFocus(Some(h));
                LRESULT(0)
            }
            WM_GETDLGCODE => LRESULT(0x0004),
            WM_KEYDOWN | WM_KEYUP => {
                // Auto-repeat of a held key is not a new press.
                let repeat = msg == WM_KEYDOWN && (lp.0 >> 30) & 1 == 1;
                if !repeat {
                    game(|g| g.key(wp.0, msg == WM_KEYDOWN));
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER => {
                let now = Instant::now();
                let line = game(|g| {
                    g.step(now);
                    g.results()
                });
                let _ = InvalidateRect(Some(h), None, false);
                if let (Some(line), Ok(p)) = (line, GetParent(h)) {
                    let t = wide(&line);
                    let _ = SetDlgItemTextW(p, ID_RESULTS, PCWSTR(t.as_ptr()));
                }
                LRESULT(0)
            }
            WM_PAINT => {
                paint(h);
                LRESULT(0)
            }
            // WM_PRINTCLIENT: a picture of the window (PrintWindow) gets the game too.
            0x0318 => {
                paint_to(windows::Win32::Graphics::Gdi::HDC(wp.0 as *mut core::ffi::c_void));
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

extern "system" fn main_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, msg, wp, lp) }
}

/// Opens the dino window beside `near` (the test window's rect: left, top, right, bottom).
pub fn open(inst: windows::Win32::Foundation::HINSTANCE, near: RECT) -> Result<(), String> {
    let num = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<f64>().ok());
    let scale = num("SKYCLIMB_TEST_DINO_SCALE").map_or(1, |v| v.clamp(1.0, 3.0) as i32);
    let seed = num("SKYCLIMB_TEST_DINO_SEED").map_or(1, |v| v as u64);
    let speed = num("SKYCLIMB_TEST_DINO_SPEED").map_or(6.0, |v| v.clamp(6.0, 13.0));
    *GAME.lock().unwrap_or_else(|e| e.into_inner()) = Some(Game::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, scale, speed));
    unsafe {
        let class = wide(DINO_CLASS);
        for (name, proc_, brush) in [
            (
                PCWSTR(class.as_ptr()),
                main_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                16isize,
            ),
            (w!("SkyclimbTestDinoGame"), game_proc, 0),
        ] {
            let c = WNDCLASSW {
                lpfnWndProc: Some(proc_),
                hInstance: inst,
                lpszClassName: name,
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(brush as *mut core::ffi::c_void),
                ..Default::default()
            };
            if RegisterClassW(&c) == 0 {
                return Err("RegisterClassW (dino) failed".into());
            }
        }
        let title = wide(DINO_TITLE);
        let (cw, ch) = (W * scale, H * scale);
        // Topmost: nothing of the owner's can cover it while it is read.
        let h = CreateWindowExW(
            WS_EX_TOPMOST,
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_CAPTION | WS_SYSMENU,
            near.right + 8,
            near.top,
            cw + 40,
            ch + 140,
            None,
            None,
            Some(inst),
            None,
        )
        .map_err(|e| e.to_string())?;
        let child = |class: PCWSTR, text: &str, style: u32, id: i32, r: (i32, i32, i32, i32)| {
            let t = wide(text);
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(t.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                r.0,
                r.1,
                r.2,
                r.3,
                Some(h),
                Some(HMENU(id as isize as *mut core::ffi::c_void)),
                None,
                None,
            );
        };
        child(w!("SkyclimbTestDinoGame"), "Game", 0, ID_GAME, (10, 10, cw, ch));
        // ES_MULTILINE | ES_READONLY
        child(w!("EDIT"), "", 0x0004 | 0x0800 | WS_BORDER.0, ID_RESULTS, (10, ch + 20, cw, 48));
        if let Ok(g) = GetDlgItem(Some(h), ID_GAME) {
            SetTimer(Some(g), TIMER, 10, None);
        }
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        Ok(())
    }
}

/// The dino window of test process `pid`, its game area's screen rect (left, top, right,
/// bottom) and its results line (read from another process).
pub fn probe(pid: u32) -> Result<(isize, [i32; 4], String), String> {
    let w = super::win32::top_level_windows()
        .into_iter()
        .find(|&w| super::win32::window_pid(w) == pid && super::win32::class_name(w) == DINO_CLASS)
        .ok_or("no dino window for that process (start the test window with SKYCLIMB_TEST_DINO=1)")?;
    let h = HWND(w as *mut core::ffi::c_void);
    let game = unsafe { GetDlgItem(Some(h), ID_GAME) }.map_err(|_| "no game area")?;
    let r = super::win32::window_rect(game.0 as isize).ok_or("no game rect")?;
    let res = unsafe { GetDlgItem(Some(h), ID_RESULTS) }.map_err(|_| "no results")?;
    let mut buf = [0u16; 512];
    let n = unsafe {
        SendMessageW(
            res,
            windows::Win32::UI::WindowsAndMessaging::WM_GETTEXT,
            Some(WPARAM(buf.len())),
            Some(LPARAM(buf.as_mut_ptr() as isize)),
        )
    }
    .0
    .clamp(0, buf.len() as isize) as usize;
    Ok((w, r, String::from_utf16_lossy(&buf[..n])))
}
