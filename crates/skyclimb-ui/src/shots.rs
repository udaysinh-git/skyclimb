//! Offscreen renders of the settings window: every section and the interesting widget states,
//! in dark and light at 100% and 150%. Nothing is shown on screen and no screen is read.
//!
//! States are reached by feeding the same events a user would (clicks, keys), marked real, so
//! the renders also exercise the input paths.

use std::path::Path;

use crate::canvas::{Fonts, Rect, Surface, write_png};
use crate::host::{EnrolPhase, EnrolView, FakeHost};
use crate::settings::{MicChoice, Settings};
use crate::theme::Palette;
use crate::ui::{Ctl, Input, Kind, Section, Ui};

struct Rig {
    ui: Ui,
    host: FakeHost,
    fonts: Fonts,
}

impl Rig {
    fn new(dark: bool, scale: f32, size: (i32, i32), host: FakeHost, settings: Settings) -> Rig {
        let fonts = Fonts::new(scale).expect("fonts");
        let px = ((size.0 as f32 * scale) as i32, (size.1 as f32 * scale) as i32);
        let pal = if dark { Palette::dark() } else { Palette::light() };
        let mut seq = 472u32;
        let mut ui = Ui::new(
            settings,
            pal,
            scale,
            px,
            Box::new(move || {
                seq = seq.wrapping_mul(7).wrapping_add(13);
                seq
            }),
        );
        let mut host = host;
        ui.settings_path = Some(crate::settings::default_path());
        ui.refresh(&mut host);
        Rig { ui, host, fonts }
    }

    fn go(&mut self, s: Section) {
        self.ui.go_to(s, &mut self.host);
    }

    fn ev(&mut self, e: Input) {
        self.ui.input(e, true, &self.fonts, &mut self.host);
    }

    fn rect(&self, id: Ctl) -> Rect {
        self.ui.layout(&self.fonts).widget(id).map(|w| w.rect).unwrap_or_default()
    }

    fn click(&mut self, id: Ctl) {
        let r = self.rect(id);
        let (x, y) = (r.x + r.w / 2, r.cy());
        self.ev(Input::Down { x, y });
        self.ev(Input::Up { x, y });
    }

    fn hover(&mut self, id: Ctl) {
        let r = self.rect(id);
        self.ev(Input::Move {
            x: r.x + r.w / 2,
            y: r.cy(),
        });
    }

    fn key(&mut self, vk: u32) {
        self.ev(Input::Key { vk, mods: 0 });
    }

    fn typed(&mut self, s: &str) {
        for c in s.chars() {
            let vk = if c == ' ' { 0x20 } else { c.to_ascii_uppercase() as u32 };
            self.key(vk);
            self.ev(Input::Char(c));
        }
    }

    fn save(&mut self, path: &Path) -> Result<(), String> {
        let (w, h) = self.ui.size;
        let frame = self.ui.layout(&self.fonts);
        let mut sf = Surface::new(Rect::new(0, 0, w, h)).ok_or("surface")?;
        self.ui.paint(&frame, &mut sf, &self.fonts);
        write_png(path, w as usize, h as usize, &sf.rgb_bytes()).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// One named state: a function that brings a fresh rig into it.
type Setup = fn(&mut Rig);

fn states() -> Vec<(&'static str, Setup)> {
    let mut v: Vec<(&'static str, Setup)> = Vec::new();
    v.push(("01-microphone", |r| {
        r.ui.level = Some(0.42);
    }));
    v.push(("02-listening", |r| r.go(Section::Listening)));
    v.push(("03-voice", |r| r.go(Section::Voice)));
    v.push(("04-agent", |r| r.go(Section::Agent)));
    v.push(("05-safety", |r| r.go(Section::Safety)));
    v.push(("06-hotkeys", |r| r.go(Section::Hotkeys)));
    v.push(("07-bar", |r| r.go(Section::Bar)));
    v.push(("08-startup", |r| r.go(Section::Startup)));
    v.push(("09-about", |r| r.go(Section::About)));
    v.push(("10-mic-dropdown-open", |r| {
        r.ui.level = Some(0.42);
        r.click(Ctl::MicDevice);
        // Highlight the second device.
        let f = r.ui.layout(&r.fonts);
        if let Some((lr, ih, _)) = r.ui.list_rect(&f) {
            let y = lr.y + (4.0 * r.ui.scale) as i32 + ih * 2 + ih / 2;
            r.ev(Input::Move { x: lr.x + 40, y });
        }
    }));
    v.push(("11-confirm-row", |r| {
        r.go(Section::Safety);
        r.click(Ctl::Drag);
        r.typed("1");
    }));
    v.push(("12-confirm-wrong-code", |r| {
        r.go(Section::Safety);
        let parts = match r.ui.layout(&r.fonts).widget(Ctl::Approvals).map(|w| w.kind.clone()) {
            Some(Kind::Seg { parts, .. }) => parts,
            _ => Vec::new(),
        };
        if let Some(p) = parts.get(2) {
            let (x, y) = (p.x + p.w / 2, p.cy());
            r.ev(Input::Down { x, y });
            r.ev(Input::Up { x, y });
        }
        r.typed("000");
    }));
    v.push(("13-keyboard-focus", |r| {
        r.go(Section::Voice);
        for _ in 0..5 {
            r.key(0x09);
        }
    }));
    v.push(("14-focus-on-sections", |r| {
        r.key(0x09);
        r.key(0x28);
        r.key(0x28);
    }));
    v.push(("15-hotkey-capture", |r| {
        r.go(Section::Hotkeys);
        r.click(Ctl::HkStop);
    }));
    v.push(("16-hotkey-taken", |r| {
        r.ui.settings.hotkey_type = "Ctrl+Alt+T".into();
        r.go(Section::Hotkeys);
        r.click(Ctl::HkStop);
        r.ev(Input::Key { vk: 0x20, mods: 3 });
    }));
    v.push(("17-wake-phrase-editing", |r| {
        r.go(Section::Listening);
        r.click(Ctl::WakePhrase);
        // Clear "okay sky", then type another phrase.
        for _ in 0.."okay sky".len() {
            r.key(0x08);
        }
        r.typed("sky wake up");
    }));
    v.push(("18-restart-banner", |r| {
        r.go(Section::Agent);
        r.click(Ctl::QueueFile);
        r.hover(Ctl::Restart);
    }));
    v.push(("19-restart-banner-busy", |r| {
        r.host.busy = true;
        r.ui.refresh(&mut r.host);
        r.go(Section::Agent);
        r.click(Ctl::Perceive);
    }));
    v.push(("20-hover-states", |r| {
        r.go(Section::Bar);
        r.hover(Ctl::BarReset);
    }));
    v.push(("21-mic-off", |r| {
        r.host.mic_off = true;
        r.ui.settings.mic = MicChoice::Device {
            id: "{gone}".into(),
            name: "Studio Mic".into(),
        };
        r.ui.refresh(&mut r.host);
    }));
    v.push(("22-voice-picker", |r| {
        r.go(Section::Voice);
        r.ev(Input::Wheel { delta: -120 * 8 });
        r.hover(Ctl::VoicePreview(1));
    }));
    v.push(("23-dropdown-opens-upward", |r| {
        r.go(Section::Safety);
        r.ev(Input::Wheel { delta: -120 * 20 });
        r.click(Ctl::Pointer);
    }));
    v.push(("24-bypass-on", |r| {
        r.go(Section::Safety);
        r.ui.settings.approvals = crate::settings::Approvals::Bypass;
        r.ui.settings.drag = true;
    }));
    v.push(("26-voice-gallery", |r| {
        r.go(Section::Voice);
        r.ev(Input::Wheel { delta: -120 * 30 });
    }));
    v.push(("27-voice-gallery-hover-install", |r| {
        r.go(Section::Voice);
        r.ev(Input::Wheel { delta: -120 * 30 });
        r.hover(Ctl::GalleryAction(2));
    }));
    v.push(("28-enrol-start", |r| {
        r.go(Section::Listening);
        r.ev(Input::Wheel { delta: -120 * 30 });
    }));
    v.push(("29-enrol-recording", |r| {
        r.host.enrol = EnrolView {
            enrolled: false,
            phase: EnrolPhase::Recording {
                index: 2,
                of: 5,
                text: "Open my calendar and show me what is on this afternoon.".into(),
                test: false,
            },
            phrases: vec![
                (true, "Good: 2.8 s of speech.".into()),
                (
                    false,
                    "Too quiet. Speak a little louder or move closer to the microphone, then say it again.".into(),
                ),
            ],
            result: None,
        };
        r.ui.refresh(&mut r.host);
        r.go(Section::Listening);
        r.ui.level = Some(0.55);
        r.ev(Input::Wheel { delta: -120 * 30 });
    }));
    v.push(("30-enrol-done", |r| {
        r.host.enrol = EnrolView {
            enrolled: true,
            phase: EnrolPhase::Idle,
            phrases: Vec::new(),
            result: Some("Recognised you in 4 of 5 test phrases. A short yes still needs the code.".into()),
        };
        r.ui.refresh(&mut r.host);
        r.go(Section::Listening);
        r.ev(Input::Wheel { delta: -120 * 30 });
    }));
    v
}

/// Writes every state to `dir` as `<theme>-<scale>-<state>.png`. Returns the file names.
pub fn render_all(dir: &Path) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut names = Vec::new();
    for dark in [true, false] {
        for scale in [1.0f32, 1.5] {
            for (name, setup) in states() {
                let mut r = Rig::new(dark, scale, (860, 600), FakeHost::default(), Settings::default());
                setup(&mut r);
                let file = format!("{}-{}-{name}.png", if dark { "dark" } else { "light" }, (scale * 100.0) as u32);
                r.save(&dir.join(&file))?;
                names.push(file);
            }
            // A small window: the page scrolls.
            let mut r = Rig::new(dark, scale, (640, 440), FakeHost::default(), Settings::default());
            r.go(Section::Safety);
            r.ev(Input::Wheel { delta: -240 });
            let file = format!(
                "{}-{}-25-small-window-scrolled.png",
                if dark { "dark" } else { "light" },
                (scale * 100.0) as u32
            );
            r.save(&dir.join(&file))?;
            names.push(file);
        }
    }
    Ok(names)
}
