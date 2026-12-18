//! `skyclimb-voice shots [DIR]`: renders every pop-up state offscreen to PNG files, in dark and
//! light, at 100% and 150%. Nothing is shown on screen and no screen is captured: these are the
//! same frames the window would upload, painted over a plain backdrop.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::paint::{self, Rgba};
use crate::popup::GdiText;
use crate::settings::BarPlace;
use crate::ui::{self, Card, ErrKind, HAlign, Hit, Listen, MicRow, Panel, Theme, UiError, UiState, View, VoiceHint};

/// The states shown by `shots` and `--ui-demo`: (name, state, view).
pub fn states(now: Instant) -> Vec<(&'static str, UiState, View)> {
    let base = UiState {
        visible: true,
        listen: Listen::Listening,
        capturing: true,
        level: 2,
        hint: "Ctrl+Alt+Space".into(),
        type_key: "Ctrl+Alt+T".into(),
        stop_key: "Ctrl+Alt+Backspace".into(),
        voice_on: true,
        cues_on: true,
        mic_name: "Headset Microphone (Jabra Evolve2 65)".into(),
        mics: vec![
            MicRow {
                label: "Default (Microphone Array (Realtek Audio))".into(),
                present: true,
                chosen: false,
            },
            MicRow {
                label: "Headset Microphone (Jabra Evolve2 65)".into(),
                present: true,
                chosen: true,
            },
            MicRow {
                label: "Microphone Array (Realtek Audio)".into(),
                present: true,
                chosen: false,
            },
            MicRow {
                label: "Studio Mic (Focusrite USB Audio)".into(),
                present: false,
                chosen: false,
            },
        ],
        ..Default::default()
    };
    let rest = View {
        grow: 1.0,
        ..Default::default()
    };
    let hover = View {
        inside: true,
        grow: 1.0,
        ..Default::default()
    };
    let card = Card {
        question: "Click \"Send\" in Outlook? Shall I go ahead?".into(),
        verb: "click it".into(),
        expires: now + Duration::from_secs(47),
        total: Duration::from_secs(60),
        hint: VoiceHint::Now,
        code: "4 7".into(),
        voice_first: false,
        more: 0,
    };
    let long_card = Card {
        question: "Type \"Hi Priya, the numbers for March are in the shared sheet. Can you check rows 40 to 52 before the call\u{2026}\" (212 characters, shortened) into \"Message body\" in Outlook? Shall I go ahead?".into(),
        verb: "type it".into(),
        expires: now + Duration::from_secs(12),
        total: Duration::from_secs(60),
        hint: VoiceHint::Wait,
        code: "2 9".into(),
        voice_first: false,
        more: 1,
    };
    let with = |f: &dyn Fn(&mut UiState)| {
        let mut s = base.clone();
        f(&mut s);
        s
    };
    let v = |f: &dyn Fn(&mut View)| {
        let mut x = hover.clone();
        f(&mut x);
        x
    };
    vec![
        ("01-listening-rest", base.clone(), rest.clone()),
        ("02-listening-hover", base.clone(), hover.clone()),
        ("03-hover-mic", base.clone(), v(&|x| x.hover = Some(Hit::Mic))),
        ("04-hover-type", base.clone(), v(&|x| x.hover = Some(Hit::Type))),
        (
            "05-hearing",
            with(&|s| {
                s.hearing = true;
                s.level = 4;
                s.partial = "open the march report in excel and export it as a pdf to the shared folder".into();
            }),
            rest.clone(),
        ),
        (
            "06-thinking",
            with(&|s| {
                s.busy = true;
                s.thinking_since = Some(now - Duration::from_secs(5));
            }),
            rest.clone(),
        ),
        (
            "07-working-step",
            with(&|s| {
                s.busy = true;
                s.step = "Clicking \"Export\" in Excel".into();
                s.queued = 2;
            }),
            hover.clone(),
        ),
        ("08-stopping", with(&|s| s.stopped = Some(0)), rest.clone()),
        (
            "09-stopped",
            with(&|s| s.stopped = Some(3)),
            View {
                resume_armed: true,
                ..hover.clone()
            },
        ),
        (
            "10-asleep",
            with(&|s| {
                s.listen = Listen::Asleep;
                s.capturing = false;
            }),
            rest.clone(),
        ),
        (
            "11-mic-off",
            with(&|s| {
                s.listen = Listen::MicOff;
                s.capturing = false;
            }),
            rest.clone(),
        ),
        ("12-opening-mic", with(&|s| s.capturing = false), rest.clone()),
        (
            "13-error-mic-lost",
            with(&|s| {
                s.capturing = false;
                s.error = Some(UiError {
                    kind: ErrKind::MicLost,
                    text: "Headset Microphone (Jabra Evolve2 65) disconnected".into(),
                });
            }),
            rest.clone(),
        ),
        ("14-typing-empty", with(&|s| s.typing = true), rest.clone()),
        (
            "15-typing-text",
            with(&|s| {
                s.typing = true;
                s.typed = "rename the selected files to march-01, march-02 and so on".into();
            }),
            rest.clone(),
        ),
        (
            "16-menu",
            base.clone(),
            v(&|x| {
                x.panel = Panel::Menu;
                x.hover = Some(Hit::Menu(ui::MenuCmd::MicOff));
            }),
        ),
        (
            "17-mic-list",
            base.clone(),
            v(&|x| {
                x.panel = Panel::Mics;
                x.hover = Some(Hit::MicRow(2));
            }),
        ),
        (
            "18-card",
            with(&|s| {
                s.card = Some(card.clone());
                s.approval = Some(card.question.clone());
                s.approval_key = Some(("a7".into(), "n".into()));
            }),
            View {
                armed: true,
                ..rest.clone()
            },
        ),
        (
            "19-card-long-arming",
            with(&|s| {
                s.card = Some(long_card.clone());
                s.approval = Some(long_card.question.clone());
                s.approval_key = Some(("a8".into(), "n".into()));
            }),
            rest.clone(),
        ),
        (
            "20-card-top-right",
            with(&|s| {
                let mut c = card.clone();
                c.hint = VoiceHint::Repeat;
                s.card = Some(c);
                s.approval = Some(card.question.clone());
                s.approval_key = Some(("a9".into(), "n".into()));
            }),
            View {
                armed: true,
                top: true,
                align: HAlign::Right,
                ..rest.clone()
            },
        ),
        ("21-help", with(&|s| s.help = true), rest.clone()),
        ("22-mode-pending", with(&|s| s.mode_pending = true), rest.clone()),
        ("23-guide-hover-mode", with(&|s| s.guide = true), v(&|x| x.hover = Some(Hit::Mode))),
        (
            "24-notice",
            with(&|s| s.notice = "Using Headset Microphone (Jabra Evolve2 65)".into()),
            rest.clone(),
        ),
        ("25-quit-question", with(&|s| s.confirm_quit = true), rest.clone()),
        (
            "26-menu-top-left",
            with(&|s| {
                s.busy = true;
                s.stopped = None;
            }),
            View {
                panel: Panel::Menu,
                inside: true,
                top: true,
                align: HAlign::Left,
                grow: 1.0,
                ..Default::default()
            },
        ),
    ]
}

/// Where `--ui-demo` moves the bar between states (scripted, no mouse).
pub fn demo_places() -> Vec<BarPlace> {
    vec![
        BarPlace::default(),
        BarPlace {
            align: HAlign::Right,
            top: true,
            fx: 1.0,
            fy: 0.0,
            monitor: String::new(),
        },
        BarPlace {
            align: HAlign::Left,
            top: false,
            fx: 0.0,
            fy: 1.0,
            monitor: String::new(),
        },
    ]
}

pub fn run(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut text = GdiText::new();
    let now = Instant::now();
    let mut n = 0;
    for (name, st, view) in states(now) {
        for (theme, tname, bg) in [
            (Theme::dark(), "dark", Rgba::hex(0x30343C)),
            (Theme::light(), "light", Rgba::hex(0xDCE0E6)),
        ] {
            text.dark = theme.dark;
            for (k, kname) in [(1.0f32, "100"), (1.5, "150")] {
                let f = ui::layout(&st, &view, k, &theme, &mut text, now);
                let c = ui::paint(&f, &mut text);
                let rgb = c.flatten_rgb(bg);
                let path = dir.join(format!("{name}-{tname}-{kname}.png"));
                std::fs::write(&path, paint::png(c.w, c.h, &rgb)).map_err(|e| format!("{}: {e}", path.display()))?;
                n += 1;
                // 400% crops of the text, to judge glyph edges pixel by pixel.
                if ZOOMED.iter().any(|z| name.starts_with(z)) {
                    let (w, h, z) = zoom(&rgb, c.w, c.h, text_crop(f.card.unwrap_or(f.pill), k), 4);
                    let path = dir.join(format!("zoom-{name}-{tname}-{kname}.png"));
                    std::fs::write(&path, paint::png(w, h, &z)).map_err(|e| format!("{}: {e}", path.display()))?;
                    n += 1;
                }
            }
        }
    }
    // The classic look the `font` setting allows: Tahoma and MS Sans Serif without smoothing.
    for (face, tag) in [("Tahoma", "tahoma"), ("MS Sans Serif", "ms-sans-serif")] {
        let mut classic = GdiText::with(Some(face), None);
        let (_, st, view) = states(now).into_iter().nth(1).ok_or("no hover state")?;
        for (theme, tname, bg) in [
            (Theme::dark(), "dark", Rgba::hex(0x30343C)),
            (Theme::light(), "light", Rgba::hex(0xDCE0E6)),
        ] {
            classic.dark = theme.dark;
            let f = ui::layout(&st, &view, 1.0, &theme, &mut classic, now);
            let c = ui::paint(&f, &mut classic);
            let rgb = c.flatten_rgb(bg);
            let (w, h, z) = zoom(&rgb, c.w, c.h, text_crop(f.pill, 1.0), 4);
            let path = dir.join(format!("zoom-font-{tag}-{tname}-100.png"));
            std::fs::write(&path, paint::png(w, h, &z)).map_err(|e| format!("{}: {e}", path.display()))?;
            n += 1;
        }
    }
    n += crate::popup::hover_shots(&dir.join("hover"))?;
    println!("{n} images in {}", dir.display());
    Ok(())
}

/// States whose text gets a 400% crop.
const ZOOMED: &[&str] = &["02-", "07-", "18-"];

/// `r` (clamped to the image) scaled up `by` times with whole pixels kept square.
fn zoom(rgb: &[u8], w: usize, h: usize, r: paint::Rect, by: usize) -> (usize, usize, Vec<u8>) {
    let x0 = (r.x.floor().max(0.0) as usize).min(w);
    let y0 = (r.y.floor().max(0.0) as usize).min(h);
    let x1 = (r.right().ceil() as usize).clamp(x0, w);
    let y1 = (r.bottom().ceil() as usize).clamp(y0, h);
    let (cw, ch) = (x1 - x0, y1 - y0);
    let mut out = Vec::with_capacity(cw * ch * by * by * 3);
    for y in 0..ch * by {
        for x in 0..cw * by {
            let i = ((y0 + y / by) * w + x0 + x / by) * 3;
            out.extend_from_slice(&rgb[i..i + 3]);
        }
    }
    (cw * by, ch * by, out)
}

/// The part of a pill or card where its first text sits, small enough that a 400% crop is shown
/// at its real size: past the mic control, 220 pixels wide, at most 64 high.
fn text_crop(r: paint::Rect, k: f32) -> paint::Rect {
    let skip = if r.h <= 48.0 * k { 64.0 * k } else { 8.0 * k };
    paint::Rect::new(r.x + skip, r.y, 220.0, r.h.min(64.0))
}
