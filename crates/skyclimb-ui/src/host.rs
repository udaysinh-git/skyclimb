//! What the settings window needs from the program that opens it. The pop-up implements
//! [`Host`]; [`FakeHost`] stands in for the demo and the offscreen renders.
//!
//! Every method is called on the window's thread and must return quickly (no device opening,
//! no waiting). Live values (the microphone level) are pushed with
//! [`crate::window::SettingsHandle`] instead of being polled, so an idle window uses no CPU.

use crate::hotkey::Hotkey;

/// One capture device as Windows names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicInfo {
    /// Stable endpoint id (cpal `Device::id()` on WASAPI).
    pub id: String,
    pub name: String,
    /// Windows' default capture device now.
    pub is_default: bool,
    /// Plugged in and enabled.
    pub present: bool,
}

/// One reply voice from the speech engine's list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VoiceInfo {
    /// The value kept in the settings file (a Windows voice name or `neural:<model>/<id>`).
    pub name: String,
    pub language: String,
    pub natural: bool,
    /// What people call it ("Michael"). Empty: shown as `name`.
    pub label: String,
    /// Plain description ("American male, Kokoro").
    pub detail: String,
    /// "female", "male" or empty.
    pub gender: String,
    /// 0 light, 1 medium, 2 heavy (memory while speaking).
    pub weight: u8,
    /// The measured numbers behind the weight ("about 270 MB, first sound about 1 s").
    pub cost: String,
    /// Among the few shown first.
    pub recommended: bool,
}

impl VoiceInfo {
    pub fn shown(&self) -> &str {
        if self.label.is_empty() { &self.name } else { &self.label }
    }
}

/// One neural voice model in the gallery (Voice section).
#[derive(Debug, Clone, PartialEq)]
pub struct GalleryRow {
    pub id: String,
    pub title: String,
    /// What it sounds like and who speaks.
    pub summary: String,
    /// Measured cost: memory while speaking, delay to first sound, download size.
    pub cost: String,
    pub state: GalleryState,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GalleryState {
    Available,
    /// Downloading, checking or unpacking: done fraction and a short line ("41 of 85 MB").
    Installing {
        frac: f32,
        line: String,
    },
    Installed,
    /// The last install or remove failed; the row offers Install again.
    Failed(String),
}

/// Where voice enrolment is (Listening section).
#[derive(Debug, Clone, Default, PartialEq)]
pub enum EnrolPhase {
    #[default]
    Idle,
    /// Loading the voice model (or downloading it after the user asked).
    Preparing(String),
    /// Recording phrase `index` (0-based) of `of`; `test` is the check round after enrolment.
    Recording { index: usize, of: usize, text: String, test: bool },
}

/// What the enrolment panel shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EnrolView {
    /// A saved voice profile exists.
    pub enrolled: bool,
    pub phase: EnrolPhase,
    /// One line per phrase recorded in this round: accepted, and what was wrong if not.
    pub phrases: Vec<(bool, String)>,
    /// The last outcome ("Recognised you in 4 of 5 test phrases.") or why it stopped.
    pub result: Option<String>,
}

/// Whether a hotkey can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyStatus {
    Free,
    /// Held by skyclimb itself (the running pop-up or engine).
    Ours,
    /// Another program holds it.
    Taken,
}

/// A host action the user asked for. None of them changes settings; settings changes arrive
/// through the change callback.
#[derive(Debug, Clone, PartialEq)]
pub enum HostAction {
    /// Restart Claude Code and the engine with the current settings.
    RestartSession,
    /// Open Windows sound settings (ms-settings:sound).
    OpenSoundSettings,
    /// Speak a short sample with this voice and rate (None: default voice).
    PreviewVoice { voice: Option<String>, rate: f32 },
    /// Show the list of voice commands.
    WhatCanISay,
    /// Open a folder or file in Explorer.
    Reveal(std::path::PathBuf),
    /// Gallery: speak one sentence with this installed model's default voice.
    PreviewModel(String),
    /// Gallery: download, check and install this model (the user pressed Install).
    InstallVoice(String),
    /// Gallery: stop an install in progress (the partial download is kept for resuming).
    CancelInstall(String),
    /// Gallery: delete this installed model.
    RemoveVoice(String),
    /// Enrolment: start (or redo) recording the five phrases.
    EnrolStart,
    /// Enrolment: stop recording; nothing is saved.
    EnrolCancel,
    /// Enrolment: delete the saved voice profile.
    EnrolDelete,
}

pub trait Host {
    /// Capture devices, Windows default first or flagged. Absent remembered devices are added by
    /// the window itself.
    fn microphones(&mut self) -> Vec<MicInfo>;
    /// Start or stop level updates for one device (None: stop). The host pushes levels with
    /// `SettingsHandle::set_level` while a device is metered. The window asks only while the
    /// Microphone section is on screen.
    fn meter(&mut self, device: Option<&crate::settings::MicChoice>);
    fn voices(&mut self) -> Vec<VoiceInfo>;
    fn hotkey_status(&mut self, key: Hotkey) -> HotkeyStatus;
    /// Memory of skyclimb's processes now, as a short line ("Pop-up 92 MB, engine 16 MB").
    fn memory_now(&mut self) -> String;
    /// (name, value) lines for About: versions, model files, folders.
    fn about(&mut self) -> Vec<(String, String)>;
    /// A task is running; Restart now is disabled meanwhile.
    fn busy(&mut self) -> bool;
    /// Mic is off: the level meter says so instead of opening a stream.
    fn mic_off(&mut self) -> bool;
    fn action(&mut self, a: HostAction);
    /// Neural voice models that can be installed, with their state.
    fn gallery(&mut self) -> Vec<GalleryRow> {
        Vec::new()
    }
    /// The enrolment panel's state.
    fn enrol(&mut self) -> EnrolView {
        EnrolView::default()
    }
}

/// Canned data for the demo and the renders. Opens nothing and plays nothing.
#[derive(Debug, Clone)]
pub struct FakeHost {
    pub mics: Vec<MicInfo>,
    pub voices: Vec<VoiceInfo>,
    pub taken: Vec<Hotkey>,
    pub busy: bool,
    pub mic_off: bool,
    pub actions: Vec<HostAction>,
    pub metering: Option<crate::settings::MicChoice>,
    pub gallery: Vec<GalleryRow>,
    pub enrol: EnrolView,
}

/// Sample reply voices for the demo and the renders: the Windows ones first (as the speech
/// engine lists them), then described neural voices.
fn sample_voices(plain: &dyn Fn(&str, &str, bool) -> VoiceInfo) -> Vec<VoiceInfo> {
    let mut v = vec![
        plain("Microsoft Neerja Online (Natural)", "en-IN", true),
        plain("Microsoft Heera", "en-IN", false),
        plain("Microsoft Sonia Online (Natural)", "en-GB", true),
        plain("Microsoft Aria Online (Natural)", "en-US", true),
        plain("Microsoft Zira", "en-US", false),
    ];
    let n = |id: &str, label: &str, detail: &str, gender: &str, weight: u8, cost: &str, rec: bool| VoiceInfo {
        name: format!("neural:{id}"),
        language: String::new(),
        natural: true,
        label: label.into(),
        detail: detail.into(),
        gender: gender.into(),
        weight,
        cost: cost.into(),
        recommended: rec,
    };
    v.extend([
        n(
            "phonon-31m-en/NIWIOv5vTi5eRMj8",
            "Juniper",
            "American woman, warm and conversational (Phonon)",
            "female",
            2,
            "about 250 MB while speaking, first sound about 140 ms",
            true,
        ),
        n(
            "phonon-31m-en/Rvx7upiOiOQ1q1mC",
            "Siddharth",
            "Indian man, friendly (Phonon)",
            "male",
            2,
            "about 250 MB while speaking, first sound about 140 ms",
            true,
        ),
        n(
            "supertonic-2-int8/f2",
            "Supertonic F2",
            "Woman, clear read-aloud voice (Supertonic 2)",
            "female",
            0,
            "about 91 MB while speaking, first sound about 130 ms",
            true,
        ),
        n(
            "kokoro-int8-multi-lang-v1_0/am_michael",
            "Michael",
            "American man (Kokoro)",
            "male",
            2,
            "about 270 MB while speaking, first sound about 1 s",
            false,
        ),
    ]);
    for x in v.iter_mut().take(5) {
        x.label = x.name.trim_start_matches("Microsoft ").replace(" Online (Natural)", "");
        x.detail = format!("Windows voice, {}", if x.natural { "natural" } else { "basic" });
        x.recommended = x.label == "Neerja";
        x.gender = if matches!(x.label.as_str(), "Neerja" | "Heera" | "Sonia" | "Aria" | "Zira") {
            "female".into()
        } else {
            String::new()
        };
        x.cost = "built into Windows".into();
    }
    v
}

/// Sample gallery rows for the demo and the renders (one of each state).
pub fn sample_gallery() -> Vec<GalleryRow> {
    let row = |id: &str, title: &str, summary: &str, cost: &str, state: GalleryState| GalleryRow {
        id: id.into(),
        title: title.into(),
        summary: summary.into(),
        cost: cost.into(),
        state,
    };
    vec![
        row(
            "phonon-31m-en",
            "Phonon",
            "Conversational voices: Juniper, Easton, Maeve, and Shreya and Siddharth with an Indian accent.",
            "About 250 MB while speaking, first sound about 140 ms, 66 MB download.",
            GalleryState::Installed,
        ),
        row(
            "supertonic-2-int8",
            "Supertonic 2",
            "Clear read-aloud voice, ten speakers.",
            "About 91 MB while speaking, first sound about 130 ms, 85 MB download.",
            GalleryState::Installing {
                frac: 0.42,
                line: "36 of 85 MB".into(),
            },
        ),
        row(
            "kokoro-int8-multi-lang-v1_0",
            "Kokoro",
            "Many American, British and Hindi-accented speakers.",
            "About 270 MB while speaking, first sound about 1 s, 132 MB download. Large: over 200 MB while speaking.",
            GalleryState::Available,
        ),
        row(
            "pocket-tts-int8",
            "Pocket TTS",
            "Two reference voices.",
            "About 240 MB while speaking, first sound about 220 ms, 98 MB download.",
            GalleryState::Failed("The download stopped: no connection. Press Install to resume.".into()),
        ),
    ]
}

impl Default for FakeHost {
    fn default() -> FakeHost {
        let mic = |id: &str, name: &str, d: bool| MicInfo {
            id: id.into(),
            name: name.into(),
            is_default: d,
            present: true,
        };
        let voice = |n: &str, l: &str, nat: bool| VoiceInfo {
            name: n.into(),
            language: l.into(),
            natural: nat,
            ..VoiceInfo::default()
        };
        FakeHost {
            mics: vec![
                mic("{0.0.1.00000000}.{a1}", "Microphone Array (Realtek Audio)", true),
                mic("{0.0.1.00000000}.{b2}", "Headset Microphone (Jabra Evolve2 65)", false),
                mic("{0.0.1.00000000}.{c3}", "Microphone (USB Audio Device)", false),
            ],
            voices: sample_voices(&voice),
            taken: vec![Hotkey::parse("Ctrl+Alt+T").expect("valid")],
            busy: false,
            mic_off: false,
            actions: Vec::new(),
            metering: None,
            gallery: sample_gallery(),
            enrol: EnrolView::default(),
        }
    }
}

impl Host for FakeHost {
    fn microphones(&mut self) -> Vec<MicInfo> {
        self.mics.clone()
    }
    fn meter(&mut self, device: Option<&crate::settings::MicChoice>) {
        self.metering = device.cloned();
    }
    fn voices(&mut self) -> Vec<VoiceInfo> {
        self.voices.clone()
    }
    fn hotkey_status(&mut self, key: Hotkey) -> HotkeyStatus {
        if self.taken.contains(&key) {
            HotkeyStatus::Taken
        } else {
            HotkeyStatus::Free
        }
    }
    fn memory_now(&mut self) -> String {
        let me = crate::sys::working_set().map_or("unknown".to_string(), |b| format!("{:.1} MB", b as f64 / 1_048_576.0));
        format!("This window's process {me}")
    }
    fn about(&mut self) -> Vec<(String, String)> {
        vec![
            ("Version".into(), format!("skyclimb-ui {}", env!("CARGO_PKG_VERSION"))),
            ("Speech model".into(), "Parakeet, 108 MB".into()),
        ]
    }
    fn busy(&mut self) -> bool {
        self.busy
    }
    fn mic_off(&mut self) -> bool {
        self.mic_off
    }
    fn action(&mut self, a: HostAction) {
        self.actions.push(a);
    }
    fn gallery(&mut self) -> Vec<GalleryRow> {
        self.gallery.clone()
    }
    fn enrol(&mut self) -> EnrolView {
        self.enrol.clone()
    }
}
