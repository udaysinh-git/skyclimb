//! Annotations on the overlay thread. Each annotation owns a few layered windows sized to what it draws
//! (see [`draw::layout`]); a spotlight also owns one solid panel per dimmed monitor. Nothing is drawn
//! while nothing changes: fades only change a window's constant alpha, and frames are re-rendered only
//! for draw-on, marching dashes and `update` slides.

use std::time::{Duration, Instant};

use crate::anim;
use crate::draw::{self, IRect, Op};
use crate::raster::Rgb;
use crate::scene::{self, Look};
use crate::sys::{self, MonitorInfo, Panel, Surface};
use crate::text::GdiText;
use crate::{AnnotId, AnnotInfo, AnnotOptions, Clear, Color, Geom, HighlightStyle, Rect, Shape, Side};

/// Fade in.
pub const APPEAR_MS: f64 = 160.0;
/// Draw-on for circles, arrows, lines and strokes.
pub const DRAW_MS: f64 = 250.0;
/// Slide to new geometry after `update`.
pub const MOVE_MS: f64 = 100.0;
/// A reply card under the pointer is kept this much longer, again and again.
const PIN_MS: u64 = 800;
/// Fade out after a clear or ttl.
pub const CLEAR_MS: f64 = 150.0;
/// One breath of a pulsing highlight.
const BREATH_MS: f64 = 1600.0;
/// Marching dash speed, logical pixels per second.
const MARCH_PX_S: f64 = 24.0;
/// Pulse and marching run at 30 fps; one-off animations at the pointer's 60.
pub const AMBIENT_FRAME: Duration = Duration::from_millis(33);

pub fn palette(c: Color, accent: u32) -> (Rgb, Rgb) {
    let white = Rgb(1.0, 1.0, 1.0);
    match c {
        Color::Accent => (Rgb::from_u32(accent), white),
        Color::Success => (Rgb::from_u32(0x1E9E5A), white),
        Color::Warning => (Rgb::from_u32(0xE9A21A), scene::PANEL),
        Color::Danger => (Rgb::from_u32(0xD7263D), white),
        Color::Neutral => (Rgb::from_u32(0x5E6673), white),
    }
}

fn draws_on(s: &Shape) -> bool {
    matches!(
        s,
        Shape::Circle { .. } | Shape::Arrow { .. } | Shape::ArrowTo { .. } | Shape::Stroke { .. } | Shape::Line { .. }
    )
}

fn style(s: &Shape) -> Option<HighlightStyle> {
    match s {
        Shape::Highlight { style, .. } => Some(*style),
        _ => None,
    }
}

/// Fade in for this shape: hint tags and the grid answer a spoken command, so they come in faster.
fn appear_ms(s: &Shape) -> f64 {
    if crate::hints_draw::owns(s) {
        crate::hints_draw::APPEAR_MS
    } else {
        APPEAR_MS
    }
}

fn ms_since(a: Instant, b: Instant) -> f64 {
    b.saturating_duration_since(a).as_secs_f64() * 1000.0
}

struct Layer {
    surf: Surface,
    region: IRect,
}

/// What is on screen, to skip re-rendering identical frames.
#[derive(PartialEq)]
struct Drawn {
    shape: Shape,
    draw: u32,
    phase: i32,
    /// Quantised animation age while a guide shape is moving, else 0.
    age: u32,
    color: [u8; 3],
}

struct Item {
    id: AnnotId,
    group: Option<String>,
    shape: Shape,
    /// Sliding from this geometry since this instant.
    from: Option<(Shape, Instant)>,
    color: Rgb,
    ink: Rgb,
    created: Instant,
    sent: Instant,
    expires: Option<Instant>,
    closing: Option<Instant>,
    first_frame: Option<Instant>,
    update_sent: Option<Instant>,
    update_first_us: Option<u64>,
    last_frame_us: u64,
    layers: Vec<Layer>,
    panels: Vec<Panel>,
    drawn: Option<Drawn>,
    alpha: u8,
    /// A label keeps its side while it slides.
    side: Option<Side>,
    /// Pulses, scale in and shake count from here (reset by `replay`).
    anim_start: Instant,
    /// Text box drawn last frame, for keeping other labels clear of it.
    text_box: Option<IRect>,
}

/// Released windows kept for reuse: creating and first showing a window costs about a millisecond.
const POOL: usize = 16;

/// Monitors, text and window settings shared by every annotation.
struct Ctx {
    mons: Vec<MonitorInfo>,
    screen: IRect,
    text: GdiText,
    pointer: isize,
    exclude: bool,
    accent: u32,
    tok: crate::tokens::Tokens,
    /// Hidden windows with no pixel memory, ready to reuse.
    pool: Vec<Surface>,
}

impl Ctx {
    fn surface(&mut self) -> Option<Surface> {
        if let Some(s) = self.pool.pop() {
            return Some(s);
        }
        let s = Surface::new_below(self.pointer).ok()?;
        if self.exclude {
            s.set_capture_excluded(true);
        }
        Some(s)
    }

    fn recycle(&mut self, mut s: Surface) {
        if self.pool.len() < POOL {
            s.release();
            self.pool.push(s);
        }
    }
}

pub struct Annots {
    items: Vec<Item>,
    ctx: Ctx,
    visible: bool,
    last_frame: Instant,
    last_ambient: Instant,
    /// Annotation frames put on screen.
    pub frames: u64,
}

impl Annots {
    pub fn new(pointer: isize, exclude: bool, accent: u32) -> Annots {
        let now = Instant::now();
        Annots {
            items: Vec::new(),
            ctx: Ctx {
                mons: Vec::new(),
                screen: IRect::default(),
                text: GdiText::default(),
                pointer,
                exclude,
                accent,
                tok: crate::tokens::Tokens::system(accent),
                pool: Vec::new(),
            },
            visible: true,
            last_frame: now,
            last_ambient: now,
            frames: 0,
        }
    }

    fn refresh_monitors(&mut self) {
        self.ctx.mons = sys::monitors();
        self.ctx.screen = self
            .ctx
            .mons
            .iter()
            .map(|m| IRect::new(m.rect.left, m.rect.top, m.rect.right, m.rect.bottom))
            .reduce(|a, b| a.union(&b))
            .unwrap_or(IRect::new(-32768, -32768, 32767, 32767));
        self.ctx.tok = crate::tokens::Tokens::system(self.ctx.accent);
    }

    /// Play an annotation's entrance pulses again.
    pub fn replay(&mut self, id: AnnotId) {
        if let Some(it) = self.items.iter_mut().find(|i| i.id == id && i.closing.is_none()) {
            it.anim_start = Instant::now();
            it.drawn = None;
        }
    }

    pub fn recolor(&mut self, id: AnnotId, c: Color) {
        let (color, ink) = palette(c, self.ctx.accent);
        if let Some(it) = self.items.iter_mut().find(|i| i.id == id && i.closing.is_none()) {
            it.color = color;
            it.ink = ink;
            it.drawn = None;
        }
    }

    pub fn add(&mut self, id: AnnotId, shape: Shape, opts: AnnotOptions, sent: Instant) {
        self.refresh_monitors();
        let now = Instant::now() + Duration::from_millis(opts.delay_ms.unwrap_or(0).min(5000) as u64);
        let (color, ink) = palette(opts.color, self.ctx.accent);
        let color = if opts.color == Color::Accent && self.ctx.tok.is_high_contrast() {
            self.ctx.tok.accent
        } else {
            color
        };
        self.items.push(Item {
            id,
            group: opts.group,
            shape,
            from: None,
            color,
            ink,
            created: now,
            sent,
            expires: opts.ttl_ms.map(|ms| now + Duration::from_millis(ms as u64)),
            closing: None,
            first_frame: None,
            update_sent: None,
            update_first_us: None,
            last_frame_us: 0,
            layers: Vec::new(),
            panels: Vec::new(),
            drawn: None,
            alpha: 0,
            side: None,
            anim_start: now,
            text_box: None,
        });
    }

    pub fn update(&mut self, id: AnnotId, g: &Geom, sent: Instant) -> Result<(), String> {
        self.refresh_monitors();
        let now = Instant::now();
        let it = self
            .items
            .iter_mut()
            .find(|i| i.id == id && i.closing.is_none())
            .ok_or_else(|| format!("no annotation {id}"))?;
        let next = it.shape.with_geom(g)?;
        next.validate()?;
        let current = match &it.from {
            Some((from, start)) => scene::lerp(from, &it.shape, anim::ease_out(ms_since(*start, now) / MOVE_MS) as f32),
            None => it.shape.clone(),
        };
        it.side = None;
        if let Shape::Label { placement, .. } = &next
            && *placement == Side::Auto
        {
            // Choose the side for where it ends up, and keep it during the slide.
            let look = Look::still(it.color, it.ink);
            it.side = scene::build(&next, &look, &self.ctx.mons, &mut self.ctx.text).facts.side;
        }
        // Start one frame into the slide so the frame drawn right away already shows movement.
        it.from = Some((current, now - Duration::from_micros(16_667)));
        // A reply that grows as the model writes stays long enough to read what it says now.
        if let (Shape::Reply { text, .. }, Some(e)) = (&next, it.expires) {
            it.expires = Some(e.max(now + Duration::from_millis(crate::reply::read_ms(text) as u64)));
        }
        it.shape = next;
        it.update_sent = Some(sent);
        it.update_first_us = None;
        Ok(())
    }

    /// Start fading out the matching annotations. Returns how many matched.
    pub fn clear(&mut self, which: &Clear) -> usize {
        let now = Instant::now();
        let mut n = 0;
        for it in &mut self.items {
            let hit = match which {
                Clear::All => true,
                Clear::Id(id) => it.id == *id,
                Clear::Group(g) => it.group.as_deref() == Some(g.as_str()),
            };
            if hit && it.closing.is_none() {
                it.closing = Some(now);
                n += 1;
            }
        }
        n
    }

    pub fn list(&self) -> Vec<AnnotInfo> {
        self.items
            .iter()
            .map(|it| {
                let bounds = it
                    .layers
                    .iter()
                    .map(|l| l.region)
                    .chain(it.panels.iter().map(|p| {
                        let a = p.area();
                        IRect::new(a.left, a.top, a.right, a.bottom)
                    }))
                    .reduce(|a, b| a.union(&b));
                AnnotInfo {
                    id: it.id,
                    kind: it.shape.kind(),
                    group: it.group.clone(),
                    bounds: bounds.map(|b| Rect {
                        left: b.l,
                        top: b.t,
                        right: b.r,
                        bottom: b.b,
                    }),
                    windows: it.layers.len() + it.panels.len(),
                    first_frame_us: it.first_frame.map(|f| f.saturating_duration_since(it.sent).as_micros() as u64),
                    update_first_frame_us: it.update_first_us,
                    last_frame_us: it.last_frame_us,
                    closing: it.closing.is_some(),
                }
            })
            .collect()
    }

    pub fn set_visible(&mut self, on: bool) {
        if on == self.visible {
            return;
        }
        self.visible = on;
        for it in &mut self.items {
            if !on {
                for l in &mut it.layers {
                    l.surf.hide();
                }
                for p in &mut it.panels {
                    p.hide();
                }
            }
            it.drawn = None;
        }
    }

    pub fn set_capture_excluded(&mut self, on: bool) -> bool {
        self.ctx.exclude = on;
        let mut ok = true;
        for s in &self.ctx.pool {
            ok &= s.set_capture_excluded(on);
        }
        for it in &self.items {
            for l in &it.layers {
                ok &= l.surf.set_capture_excluded(on);
            }
            for p in &it.panels {
                ok &= p.set_capture_excluded(on);
            }
        }
        ok
    }

    /// Advance every annotation to `now`, drawing what changed.
    pub fn step(&mut self, now: Instant) {
        let mut restack = false;
        let mut drew = false;
        let visible = self.visible;
        let ambient_due = now >= self.last_ambient + AMBIENT_FRAME;
        // A reply card stays while the pointer rests on it, so it can be read to the end.
        let mut cursor = None;
        for it in &mut self.items {
            if it.closing.is_none() && it.expires.is_some_and(|e| now >= e) {
                if matches!(it.shape, Shape::Reply { .. })
                    && let Some(b) = it.text_box
                    && let Some((x, y)) = *cursor.get_or_insert_with(sys::cursor_pos)
                    && x >= b.l
                    && x < b.r
                    && y >= b.t
                    && y < b.b
                {
                    it.expires = Some(now + Duration::from_millis(PIN_MS));
                    continue;
                }
                it.closing = Some(now);
            }
        }
        let (gone, kept): (Vec<Item>, Vec<Item>) = std::mem::take(&mut self.items)
            .into_iter()
            .partition(|it| it.closing.is_some_and(|c| ms_since(c, now) >= CLEAR_MS));
        self.items = kept;
        // Windows go back to the pool; spotlight panels are destroyed with their item.
        for it in gone {
            for l in it.layers {
                self.ctx.recycle(l.surf);
            }
        }
        if !visible {
            return;
        }
        let tok = self.ctx.tok;
        let boxes: Vec<(AnnotId, IRect)> = self
            .items
            .iter()
            .filter(|i| i.closing.is_none() && i.shape.is_text_box())
            .filter_map(|i| i.text_box.map(|b| (i.id, b)))
            .collect();
        for it in &mut self.items {
            let age = ms_since(it.created, now);
            let mut a = anim::ease_in_out(age / appear_ms(&it.shape));
            if let Some(c) = it.closing {
                a *= 1.0 - anim::ease_in_out(ms_since(c, now) / CLEAR_MS);
            }
            let st = style(&it.shape);
            if st == Some(HighlightStyle::Pulse) {
                let t = age / BREATH_MS * std::f64::consts::TAU;
                a *= 0.6 + 0.4 * (0.5 + 0.5 * t.cos());
            }
            let draw = if draws_on(&it.shape) {
                anim::ease_out(age / DRAW_MS) as f32
            } else {
                1.0
            };
            // Marching dashes move only on ambient frames, so a fast animation elsewhere does not speed them up.
            let phase = if st == Some(HighlightStyle::Marching) {
                let held = it.drawn.as_ref().map(|d| d.phase as f32 / 4.0);
                match held {
                    Some(p) if !ambient_due => p,
                    _ => (age / 1000.0 * MARCH_PX_S) as f32,
                }
            } else {
                0.0
            };
            let shape_now = match &it.from {
                Some((from, start)) => {
                    let t = ms_since(*start, now) / MOVE_MS;
                    if t >= 1.0 {
                        it.from = None;
                        it.shape.clone()
                    } else {
                        scene::lerp(from, &it.shape, anim::ease_out(t) as f32)
                    }
                }
                None => it.shape.clone(),
            };
            let anim_age = ms_since(it.anim_start, now);
            let (pulses, shakes) = guide_motion(&it.shape);
            let moving = (pulses || shakes) && crate::tokens::moving(anim_age, tok.motion(), pulses, shakes);
            let key = Drawn {
                shape: shape_now,
                draw: (draw * 1000.0) as u32,
                phase: (phase * 4.0).round() as i32,
                age: if moving { (anim_age / 8.0) as u32 + 1 } else { 0 },
                color: [(it.color.0 * 255.0) as u8, (it.color.1 * 255.0) as u8, (it.color.2 * 255.0) as u8],
            };
            let alpha = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
            let t0 = Instant::now();
            if it.drawn.as_ref() != Some(&key) {
                let look = Look {
                    color: it.color,
                    ink: it.ink,
                    draw,
                    phase,
                    side: it.side,
                    tok,
                    age: if moving { anim_age as f32 } else { 1.0e6 },
                };
                let avoid: Vec<IRect> = if it.shape.is_text_box() {
                    boxes.iter().filter(|(id, _)| *id != it.id).map(|(_, b)| *b).collect()
                } else {
                    Vec::new()
                };
                restack |= render(it, &key.shape, &look, &mut self.ctx, alpha, &avoid);
                it.drawn = Some(key);
                it.alpha = alpha;
                drew = true;
            } else if it.alpha != alpha {
                for l in &mut it.layers {
                    l.surf.reposition(l.region.l, l.region.t, alpha);
                }
                let sa = scrim_alpha(alpha);
                for p in &mut it.panels {
                    p.set_alpha(sa);
                }
                it.alpha = alpha;
                drew = true;
            } else {
                continue;
            }
            let done = Instant::now();
            it.last_frame_us = done.duration_since(t0).as_micros() as u64;
            if it.first_frame.is_none() {
                it.first_frame = Some(done);
            }
            if let Some(u) = it.update_sent
                && it.update_first_us.is_none()
            {
                it.update_first_us = Some(done.duration_since(u).as_micros() as u64);
            }
        }
        if restack {
            // A new spotlight panel went in just below the pointer; lift every annotation window above it.
            for it in &self.items {
                for l in &it.layers {
                    l.surf.restack();
                }
            }
        }
        if drew {
            self.frames += 1;
        }
        self.last_frame = now;
        if ambient_due {
            self.last_ambient = now;
        }
    }

    /// When the overlay thread next needs to wake for annotations, if at all.
    pub fn next_due(&self, now: Instant) -> Option<Instant> {
        let frame = self.last_frame + Duration::from_micros(16_667);
        let mut due: Option<Instant> = None;
        let mut at = |t: Instant| due = Some(due.map_or(t, |d| d.min(t)));
        for it in &self.items {
            if let Some(c) = it.closing {
                at(if self.visible {
                    frame
                } else {
                    c + Duration::from_secs_f64(CLEAR_MS / 1000.0)
                });
                continue;
            }
            if let Some(e) = it.expires {
                at(e);
            }
            if !self.visible {
                continue;
            }
            let age = ms_since(it.created, now);
            let (pulses, shakes) = guide_motion(&it.shape);
            let moving = (pulses || shakes) && crate::tokens::moving(ms_since(it.anim_start, now), self.ctx.tok.motion(), pulses, shakes);
            let busy =
                age < appear_ms(&it.shape) || moving || (draws_on(&it.shape) && age < DRAW_MS) || it.from.is_some() || it.drawn.is_none();
            if busy {
                at(frame);
            } else if style(&it.shape).is_some_and(|s| s != HighlightStyle::Outline) {
                at(self.last_ambient + AMBIENT_FRAME);
            }
        }
        due
    }
}

/// (pulses, shakes) for guide target rings.
fn guide_motion(s: &Shape) -> (bool, bool) {
    match s {
        Shape::Target { state, .. } => (
            matches!(state, crate::TargetState::Active | crate::TargetState::Done),
            *state == crate::TargetState::Wrong,
        ),
        _ => (false, false),
    }
}

fn scrim_alpha(alpha: u8) -> u8 {
    (scene::SCRIM_ALPHA * alpha as f32).round() as u8
}

/// Draw one frame into the item's windows. Returns true when a spotlight panel was newly shown, so the
/// other annotation windows must be raised above it.
fn render(it: &mut Item, shape: &Shape, look: &Look, ctx: &mut Ctx, alpha: u8, avoid: &[IRect]) -> bool {
    let sc = scene::build_avoiding(shape, look, &ctx.mons, &mut ctx.text, avoid);
    it.text_box = sc.facts.text_box;
    // Lay out windows for the finished drawing so they do not change while it draws on.
    let full;
    let for_layout = if look.draw < 1.0 {
        full = scene::build_avoiding(shape, &Look { draw: 1.0, ..*look }, &ctx.mons, &mut ctx.text, avoid);
        &full.ops
    } else {
        &sc.ops
    };
    let regions = if crate::hints_draw::owns(shape) {
        crate::hints_draw::windows(shape, for_layout, ctx.screen)
    } else {
        draw::layout(for_layout, ctx.screen)
    };
    while it.layers.len() > regions.len() {
        if let Some(l) = it.layers.pop() {
            ctx.recycle(l.surf);
        }
    }
    for (i, region) in regions.iter().enumerate() {
        if i == it.layers.len() {
            let Some(surf) = ctx.surface() else { break };
            it.layers.push(Layer { surf, region: *region });
        }
        let l = &mut it.layers[i];
        l.region = *region;
        let (w, h) = (region.w().max(0) as usize, region.h().max(0) as usize);
        l.surf
            .present_with(w, h, region.l, region.t, alpha, |px| draw::render_into(&sc.ops, *region, px));
    }
    let scrims: Vec<(IRect, Vec<IRect>)> = sc
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::Scrim { area, holes, .. } => Some((*area, holes.iter().map(|h| h.0).collect())),
            _ => None,
        })
        .collect();
    let mut fresh = false;
    while it.panels.len() > scrims.len() {
        it.panels.pop();
    }
    for (i, (area, holes)) in scrims.iter().enumerate() {
        if i == it.panels.len() {
            let Ok(p) = Panel::new(scene::SCRIM_RGB, ctx.pointer) else { break };
            if ctx.exclude {
                p.set_capture_excluded(true);
            }
            it.panels.push(p);
            fresh = true;
        }
        let to = |r: &IRect| Rect {
            left: r.l,
            top: r.t,
            right: r.r,
            bottom: r.b,
        };
        let holes: Vec<Rect> = holes.iter().map(|h| to(&h.intersect(area))).filter(|r| r.width() > 0).collect();
        it.panels[i].set(to(area), &holes, scrim_alpha(alpha));
    }
    fresh
}
