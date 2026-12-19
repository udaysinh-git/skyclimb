//! The settings window's model: sections, layout, hit-testing, keyboard navigation and the
//! real-input rules. Pure apart from painting, so all of it is testable without a window.
//!
//! Input arrives as [`Input`] events with a `real` flag the window computes per message
//! (hardware source, not skyclimb's injection signature). Events that are not real are dropped
//! before they touch any state; a typed character also needs a real key press behind it, as in
//! the pop-up's text box.

use std::collections::BTreeSet;
use std::time::Instant;

use crate::canvas::{FontKind, Fonts, Measure, Rect, Surface};
use crate::confirm::{self, Code, Verdict};
use crate::host::{EnrolPhase, EnrolView, GalleryRow, GalleryState, Host, HostAction, HotkeyStatus, MicInfo, VoiceInfo};
use crate::hotkey::{self, Hotkey};
use crate::settings::*;
use crate::theme::{Palette, mix};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    Microphone,
    Listening,
    Voice,
    Agent,
    Safety,
    Hotkeys,
    Bar,
    Startup,
    Words,
    About,
}

impl Section {
    pub const ALL: [Section; 10] = [
        Section::Microphone,
        Section::Listening,
        Section::Voice,
        Section::Agent,
        Section::Safety,
        Section::Hotkeys,
        Section::Bar,
        Section::Startup,
        Section::Words,
        Section::About,
    ];
    pub fn title(self) -> &'static str {
        match self {
            Section::Microphone => "Microphone",
            Section::Listening => "Listening",
            Section::Voice => "Voice",
            Section::Agent => "Agent",
            Section::Safety => "Safety",
            Section::Hotkeys => "Hotkeys",
            Section::Bar => "Bar",
            Section::Startup => "Startup",
            Section::Words => "My words",
            Section::About => "About",
        }
    }
    fn index(self) -> usize {
        Section::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }
    /// From a spoken or typed name ("microphone settings", "safety").
    pub fn parse(s: &str) -> Option<Section> {
        let s = s.to_ascii_lowercase();
        Section::ALL.into_iter().find(|x| s.contains(&x.title().to_ascii_lowercase()))
    }
}

/// Every control in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ctl {
    MicDevice,
    Level,
    SoundSettings,
    ListenMode,
    WakePhrase,
    WakeSensitivity,
    AutoSleep,
    AddressWordOnly,
    CarefulWithMedia,
    RecogniseVoice,
    Replies,
    Voice,
    PreviewVoice,
    SpeechRate,
    ReadBack,
    EyesFree,
    Sounds,
    SoundVolume,
    Stt,
    SpeechModel,
    ClaudeModel,
    Mode,
    Perceive,
    ScreenReading,
    UnloadAfter,
    QueueFile,
    Approvals,
    Drag,
    Images,
    PasteTyping,
    Notes,
    UnpairedControl,
    AuditNames,
    Pointer,
    PointerInCapture,
    HotkeysOn,
    HkTalk,
    HkType,
    HkStop,
    BarFollowCursor,
    BarHoverExpand,
    BarShowTranscript,
    BarHideFullscreen,
    BarReset,
    StartWithWindows,
    StartIn,
    ShowBarAtStart,
    RevealSettings,
    WhatCanISay,
    Restart,
    ConfirmCode,
    ConfirmCancel,
    /// Voice picker: which voices are listed (not a setting).
    VoiceFilter,
    /// Voice picker row n (of the filtered list): Preview.
    VoicePreview(u16),
    /// Voice picker row n: Use this voice.
    VoiceUse(u16),
    /// Gallery row n: Preview.
    GalleryPreview(u8),
    /// Gallery row n: Install, Remove or Cancel, by the row's state.
    GalleryAction(u8),
    /// Gallery row n: the install progress bar.
    GalleryProgress(u8),
    /// Enrolment: Learn my voice / Enrol again.
    EnrolStart,
    /// Enrolment: Stop while recording.
    EnrolCancel,
    /// Enrolment: Forget my voice.
    EnrolDelete,
    /// My words: the new entry being typed.
    WordAdd,
    /// My words: Remove on row n.
    WordRemove(u16),
    /// My words: bias the recogniser (hot words).
    Hotwords,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Opt {
    pub label: String,
    pub dim: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Toggle(bool),
    Seg {
        opts: Vec<String>,
        sel: usize,
        parts: Vec<Rect>,
    },
    Drop {
        opts: Vec<Opt>,
        sel: usize,
    },
    Slider {
        frac: f32,
    },
    Text {
        text: String,
        placeholder: String,
    },
    Key {
        label: String,
    },
    Button {
        label: String,
        primary: bool,
    },
    Link {
        label: String,
    },
    Meter(Option<f32>),
    Code {
        typed: String,
    },
    /// A thin bar filled to this fraction.
    Progress(f32),
}

impl Kind {
    fn focusable(&self) -> bool {
        !matches!(self, Kind::Meter(_) | Kind::Progress(_))
    }
    fn radius(&self) -> f32 {
        match self {
            Kind::Toggle(_) => 10.0,
            Kind::Slider { .. } => 10.0,
            Kind::Link { .. } => 3.0,
            _ => 6.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Widget {
    pub id: Ctl,
    pub rect: Rect,
    pub kind: Kind,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Text {
        x: i32,
        y: i32,
        s: String,
        k: FontKind,
        color: u32,
    },
    Fill {
        r: Rect,
        radius: f32,
        color: u32,
    },
    Border {
        r: Rect,
        radius: f32,
        color: u32,
    },
}

/// One laid-out frame: what to paint and what can be hit.
#[derive(Debug, Clone, Default)]
pub struct Frame {
    pub nav: Vec<(Section, Rect)>,
    /// The scrolling content area.
    pub view: Rect,
    /// Fixed parts (sidebar footer).
    pub chrome: Vec<Item>,
    /// Content, already shifted by the scroll offset.
    pub items: Vec<Item>,
    pub widgets: Vec<Widget>,
    pub content_h: i32,
    pub scroll: i32,
}

impl Frame {
    pub fn widget(&self, id: Ctl) -> Option<&Widget> {
        self.widgets.iter().find(|w| w.id == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Nav,
    Ctl(Ctl),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Nav(Section),
    Ctl(Ctl, usize),
    /// An item of the open dropdown list.
    ListItem(usize),
    /// Inside the open list but not on an item, or outside it while it is open.
    ListOther,
}

/// Input events in window pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Input {
    Down {
        x: i32,
        y: i32,
    },
    Up {
        x: i32,
        y: i32,
    },
    Move {
        x: i32,
        y: i32,
    },
    Leave,
    Wheel {
        delta: i32,
    },
    /// A key went down. `mods` uses the hotkey MOD_* bits.
    Key {
        vk: u32,
        mods: u32,
    },
    Char(char),
}

/// What an event changed.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Out {
    pub repaint: bool,
    pub changed: Vec<Field>,
}

/// A change waiting for its code.
#[derive(Debug, Clone)]
pub struct Pending {
    pub ctl: Ctl,
    pub val: Val,
    pub code: Code,
    pub typed: String,
    pub note: Option<String>,
    pub question: &'static str,
    pub detail: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Bool(bool),
    Index(usize),
    Frac(f32),
}

/// Data from the host, cached so painting never calls out.
#[derive(Debug, Clone, Default)]
pub struct HostData {
    pub mics: Vec<MicInfo>,
    pub voices: Vec<VoiceInfo>,
    pub about: Vec<(String, String)>,
    pub memory: String,
    pub busy: bool,
    pub mic_off: bool,
    pub hk: [Option<HotkeyStatus>; 3],
    pub gallery: Vec<GalleryRow>,
    pub enrol: EnrolView,
}

pub struct Ui {
    pub settings: Settings,
    pub section: Section,
    pub palette: Palette,
    pub scale: f32,
    pub size: (i32, i32),
    pub data: HostData,
    pub level: Option<f32>,
    pub settings_path: Option<std::path::PathBuf>,
    scroll: i32,
    pub focus: Option<Focus>,
    /// Focus rings show after keyboard use and hide on a click.
    pub kbd: bool,
    pub hover: Option<Hit>,
    pressed: Option<Hit>,
    dragging: Option<Ctl>,
    /// The open dropdown and its highlighted item.
    pub open: Option<(Ctl, usize)>,
    /// The hotkey being captured.
    pub capture: Option<Ctl>,
    /// The text being edited, and which field it belongs to (the wake phrase or a new word).
    pub edit: Option<String>,
    pub edit_for: Ctl,
    credits: u32,
    injected: bool,
    pub confirm: Option<Pending>,
    /// Restart-only changes made since the window opened (cleared by Restart now).
    pub restart_needed: BTreeSet<Field>,
    /// A short message under a control.
    pub note: Option<(Ctl, String)>,
    random: Box<dyn FnMut() -> u32>,
    /// Changes made on the side (an edit committed by a focus move), reported with the next Out.
    deferred: Vec<Field>,
    /// The voice picker's filter: index into `VOICE_FILTERS`.
    pub voice_filter: usize,
}

/// The voice picker's filters.
const VOICE_FILTERS: [&str; 5] = ["Suggested", "All", "Women", "Men", "Light"];

/// Memory while speaking as a plain word.
fn weight_word(w: u8) -> &'static str {
    match w {
        0 => "Light",
        1 => "Medium",
        _ => "Heavy",
    }
}

const SIDEBAR: f32 = 200.0;
const PAD: f32 = 32.0;
const MAX_W: f32 = 680.0;
const RATE_STEPS: (f32, f32, f32) = (0.5, 2.0, 0.1);
const AUTO_SLEEP: [u32; 5] = [0, 1, 2, 5, 15];
const UNLOAD: [u32; 5] = [0, 60, 120, 300, 600];
const MODELS: [&str; 3] = ["sonnet", "opus", "haiku"];

/// The approvals level in the owner's words.
pub fn approvals_word(a: Approvals) -> &'static str {
    match a {
        Approvals::Strict => "Always",
        Approvals::Ask => "Only the dangerous ones",
        Approvals::Bypass => "Never (bypass)",
    }
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

impl Ui {
    pub fn new(settings: Settings, palette: Palette, scale: f32, size: (i32, i32), random: Box<dyn FnMut() -> u32>) -> Ui {
        Ui {
            settings,
            section: Section::Microphone,
            palette,
            scale,
            size,
            data: HostData::default(),
            level: None,
            settings_path: None,
            scroll: 0,
            focus: None,
            kbd: false,
            hover: None,
            pressed: None,
            dragging: None,
            open: None,
            capture: None,
            edit: None,
            edit_for: Ctl::WakePhrase,
            credits: 0,
            injected: false,
            confirm: None,
            restart_needed: BTreeSet::new(),
            note: None,
            random,
            deferred: Vec::new(),
            voice_filter: 0,
        }
    }

    /// The voices the picker lists under its filter, with the current one always included.
    pub fn voice_list(&self) -> Vec<&VoiceInfo> {
        let cur = self.settings.voice.as_deref();
        let keep = |v: &VoiceInfo| match self.voice_filter {
            0 => v.recommended,
            2 => v.gender == "female",
            3 => v.gender == "male",
            4 => v.weight == 0,
            _ => true,
        };
        let mut v: Vec<&VoiceInfo> = self
            .data
            .voices
            .iter()
            .filter(|v| keep(v) || Some(v.name.as_str()) == cur)
            .collect();
        // The filter "Suggested" shows nothing when no voice is marked: show them all then.
        if v.is_empty() {
            v = self.data.voices.iter().collect();
        }
        v
    }

    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    /// Reads everything the host provides. Called at open and when the host says data changed.
    pub fn refresh(&mut self, host: &mut dyn Host) {
        self.data.mics = host.microphones();
        self.data.voices = host.voices();
        self.data.about = host.about();
        self.data.memory = host.memory_now();
        self.data.busy = host.busy();
        self.data.mic_off = host.mic_off();
        self.data.gallery = host.gallery();
        self.data.enrol = host.enrol();
        self.refresh_hotkeys(host);
    }

    fn refresh_hotkeys(&mut self, host: &mut dyn Host) {
        let s = &self.settings;
        let keys = [s.hotkey_talk.clone(), s.hotkey_type.clone(), s.hotkey_stop.clone()];
        for (i, k) in keys.iter().enumerate() {
            self.data.hk[i] = Hotkey::parse(k).ok().map(|h| host.hotkey_status(h));
        }
    }

    fn show(&mut self, s: Section, host: &mut dyn Host) {
        if s == self.section {
            return;
        }
        if self.section == Section::Microphone {
            host.meter(None);
            self.level = None;
        }
        self.section = s;
        self.scroll = 0;
        self.open = None;
        self.capture = None;
        self.commit_edit();
        self.note = None;
        if s == Section::Microphone {
            host.meter(Some(&self.settings.mic));
        }
        if s == Section::About {
            self.data.memory = host.memory_now();
        }
    }

    // ------------------------------------------------------------------ option lists

    fn mic_options(&self) -> (Vec<(MicChoice, Opt)>, usize) {
        let def = self.data.mics.iter().find(|m| m.is_default).map(|m| m.name.clone());
        let mut v = vec![(
            MicChoice::Default,
            Opt {
                label: match def {
                    Some(n) => format!("Windows default: {n}"),
                    None => "Windows default".into(),
                },
                dim: false,
            },
        )];
        for m in self.data.mics.iter().filter(|m| m.present) {
            v.push((
                MicChoice::Device {
                    id: m.id.clone(),
                    name: m.name.clone(),
                },
                Opt {
                    label: m.name.clone(),
                    dim: false,
                },
            ));
        }
        if let MicChoice::Device { id, name } = &self.settings.mic
            && !v.iter().any(|(c, _)| matches!(c, MicChoice::Device { id: i, .. } if i == id))
        {
            v.push((
                self.settings.mic.clone(),
                Opt {
                    label: format!("{name} (not connected)"),
                    dim: true,
                },
            ));
        }
        let sel = v.iter().position(|(c, _)| match (c, &self.settings.mic) {
            (MicChoice::Default, MicChoice::Default) => true,
            (MicChoice::Device { id: a, .. }, MicChoice::Device { id: b, .. }) => a == b,
            _ => false,
        });
        (v, sel.unwrap_or(0))
    }

    fn voice_options(&self) -> (Vec<(Option<String>, Opt)>, usize) {
        let mut v = vec![(
            None,
            Opt {
                label: "Windows default voice".into(),
                dim: false,
            },
        )];
        for x in &self.data.voices {
            v.push((
                Some(x.name.clone()),
                Opt {
                    label: format!("{} ({})", x.name, x.language),
                    dim: false,
                },
            ));
        }
        if let Some(n) = &self.settings.voice
            && !v.iter().any(|(c, _)| c.as_ref() == Some(n))
        {
            v.push((
                Some(n.clone()),
                Opt {
                    label: format!("{n} (not installed)"),
                    dim: true,
                },
            ));
        }
        let sel = v.iter().position(|(c, _)| *c == self.settings.voice).unwrap_or(0);
        (v, sel)
    }

    fn model_options(&self) -> Vec<String> {
        let mut v: Vec<String> = MODELS.iter().map(|s| s.to_string()).collect();
        if !v.contains(&self.settings.claude_model) {
            v.push(self.settings.claude_model.clone());
        }
        v
    }

    fn minutes(v: u32) -> String {
        match v {
            0 => "Never".into(),
            1 => "1 minute".into(),
            n => format!("{n} minutes"),
        }
    }

    fn list_with(cur: u32, base: &[u32]) -> Vec<u32> {
        let mut v = base.to_vec();
        if !v.contains(&cur) {
            v.push(cur);
            v.sort_unstable();
        }
        v
    }

    /// The options of a dropdown and the selected index.
    fn drop_opts(&self, id: Ctl) -> (Vec<Opt>, usize) {
        let plain = |v: Vec<String>, sel: usize| (v.into_iter().map(|label| Opt { label, dim: false }).collect(), sel);
        let s = &self.settings;
        match id {
            Ctl::MicDevice => {
                let (v, sel) = self.mic_options();
                (v.into_iter().map(|x| x.1).collect(), sel)
            }
            Ctl::Voice => {
                let (v, sel) = self.voice_options();
                (v.into_iter().map(|x| x.1).collect(), sel)
            }
            Ctl::ClaudeModel => {
                let v = self.model_options();
                let sel = v.iter().position(|m| *m == s.claude_model).unwrap_or(0);
                plain(v.iter().map(|m| cap(m)).collect(), sel)
            }
            Ctl::AutoSleep => {
                let v = Self::list_with(s.auto_sleep_min, &AUTO_SLEEP);
                let sel = v.iter().position(|m| *m == s.auto_sleep_min).unwrap_or(0);
                plain(v.into_iter().map(Self::minutes).collect(), sel)
            }
            Ctl::UnloadAfter => {
                let v = Self::list_with(s.unload_after_secs, &UNLOAD);
                let sel = v.iter().position(|m| *m == s.unload_after_secs).unwrap_or(0);
                plain(
                    v.into_iter()
                        .map(|x| match x {
                            0 => "Never".to_string(),
                            x if x % 60 == 0 => Self::minutes(x / 60),
                            x => format!("{x} seconds"),
                        })
                        .collect(),
                    sel,
                )
            }
            Ctl::Pointer => plain(Pointer::ALL.iter().map(|p| cap(p.as_str())).collect(), s.pointer.index()),
            _ => (Vec::new(), 0),
        }
    }

    fn seg_opts(&self, id: Ctl) -> (Vec<&'static str>, usize) {
        let s = &self.settings;
        match id {
            Ctl::ListenMode => (vec!["Always listening", "Wake phrase", "Hold to talk"], s.listen_mode.index()),
            Ctl::Replies => (vec!["On screen", "Brief", "Full"], s.replies.index()),
            Ctl::Stt => (vec!["On this PC", "ElevenLabs"], s.stt.index()),
            Ctl::SpeechModel => (vec!["Parakeet", "Kroko"], s.speech_model.index()),
            Ctl::Mode => (vec!["Act", "Guide"], s.mode.index()),
            Ctl::Approvals => (Approvals::ALL.iter().map(|a| approvals_word(*a)).collect(), s.approvals.index()),
            Ctl::StartIn => (vec!["Listening", "Asleep", "Mic off"], s.start_in.index()),
            Ctl::VoiceFilter => (VOICE_FILTERS.to_vec(), self.voice_filter),
            _ => (Vec::new(), 0),
        }
    }

    /// (min, max, step, value)
    fn slider(&self, id: Ctl) -> (f32, f32, f32, f32) {
        let s = &self.settings;
        match id {
            Ctl::WakeSensitivity => (0.0, 1.0, 0.05, s.wake_sensitivity),
            Ctl::SpeechRate => (RATE_STEPS.0, RATE_STEPS.1, RATE_STEPS.2, s.speech_rate),
            Ctl::SoundVolume => (0.0, 100.0, 5.0, s.sound_volume as f32),
            _ => (0.0, 1.0, 0.1, 0.0),
        }
    }

    fn slider_label(&self, id: Ctl) -> String {
        let s = &self.settings;
        match id {
            Ctl::WakeSensitivity => format!("{}%", (s.wake_sensitivity * 100.0).round()),
            Ctl::SpeechRate => format!("{:.1}x", s.speech_rate),
            Ctl::SoundVolume => format!("{}%", s.sound_volume),
            _ => String::new(),
        }
    }

    fn toggle_value(&self, id: Ctl) -> bool {
        let s = &self.settings;
        match id {
            Ctl::AddressWordOnly => s.address_word_only,
            Ctl::CarefulWithMedia => s.careful_with_media,
            Ctl::RecogniseVoice => s.recognise_voice,
            Ctl::ReadBack => s.read_back,
            Ctl::EyesFree => s.eyes_free,
            Ctl::Sounds => s.sounds,
            Ctl::Perceive => s.perceive,
            Ctl::ScreenReading => s.screen_reading,
            Ctl::QueueFile => s.queue_file,
            Ctl::Drag => s.drag,
            Ctl::Images => s.images,
            Ctl::PasteTyping => s.paste_typing,
            Ctl::Notes => s.notes,
            Ctl::UnpairedControl => s.unpaired_control,
            Ctl::AuditNames => s.audit_names,
            Ctl::PointerInCapture => s.pointer_in_capture,
            Ctl::HotkeysOn => s.hotkeys_on,
            Ctl::BarFollowCursor => s.bar_follow_cursor,
            Ctl::BarHoverExpand => s.bar_hover_expand,
            Ctl::BarShowTranscript => s.bar_show_transcript,
            Ctl::BarHideFullscreen => s.bar_hide_fullscreen,
            Ctl::StartWithWindows => s.start_with_windows,
            Ctl::ShowBarAtStart => s.show_bar_at_start,
            Ctl::Hotwords => s.hotwords,
            _ => false,
        }
    }

    fn hk_index(id: Ctl) -> Option<usize> {
        match id {
            Ctl::HkTalk => Some(0),
            Ctl::HkType => Some(1),
            Ctl::HkStop => Some(2),
            _ => None,
        }
    }

    fn hk_value(&self, i: usize) -> &str {
        match i {
            0 => &self.settings.hotkey_talk,
            1 => &self.settings.hotkey_type,
            _ => &self.settings.hotkey_stop,
        }
    }

    // ------------------------------------------------------------------ changing settings

    /// Applies a change: every option is a plain toggle (the owner's decision, no typed code).
    fn request(&mut self, id: Ctl, v: Val, out: &mut Out, host: &mut dyn Host) {
        out.repaint = true;
        if let (Ctl::VoiceFilter, Val::Index(i)) = (id, &v) {
            // A view choice, not a setting.
            self.voice_filter = (*i).min(VOICE_FILTERS.len() - 1);
            return;
        }
        self.apply(id, v, out, host);
    }

    fn apply(&mut self, id: Ctl, v: Val, out: &mut Out, host: &mut dyn Host) {
        let before = self.settings.clone();
        let s = &mut self.settings;
        match (id, v) {
            (Ctl::MicDevice, Val::Index(i)) => {
                if let Some((c, _)) = self.mic_options().0.into_iter().nth(i) {
                    self.settings.mic = c;
                    if self.section == Section::Microphone {
                        host.meter(Some(&self.settings.mic));
                    }
                }
            }
            (Ctl::Voice, Val::Index(i)) => {
                if let Some((c, _)) = self.voice_options().0.into_iter().nth(i) {
                    self.settings.voice = c;
                }
            }
            (Ctl::ClaudeModel, Val::Index(i)) => {
                if let Some(m) = self.model_options().into_iter().nth(i) {
                    self.settings.claude_model = m;
                }
            }
            (Ctl::AutoSleep, Val::Index(i)) => {
                if let Some(m) = Self::list_with(s.auto_sleep_min, &AUTO_SLEEP).get(i) {
                    s.auto_sleep_min = *m;
                }
            }
            (Ctl::UnloadAfter, Val::Index(i)) => {
                if let Some(m) = Self::list_with(s.unload_after_secs, &UNLOAD).get(i) {
                    s.unload_after_secs = *m;
                }
            }
            (Ctl::Pointer, Val::Index(i)) => s.pointer = *Pointer::ALL.get(i).unwrap_or(&s.pointer),
            (Ctl::ListenMode, Val::Index(i)) => s.listen_mode = *ListenMode::ALL.get(i).unwrap_or(&s.listen_mode),
            (Ctl::Replies, Val::Index(i)) => s.replies = *Replies::ALL.get(i).unwrap_or(&s.replies),
            (Ctl::Stt, Val::Index(i)) => s.stt = *Stt::ALL.get(i).unwrap_or(&s.stt),
            (Ctl::SpeechModel, Val::Index(i)) => s.speech_model = *SpeechModel::ALL.get(i).unwrap_or(&s.speech_model),
            (Ctl::Mode, Val::Index(i)) => s.mode = *AgentMode::ALL.get(i).unwrap_or(&s.mode),
            (Ctl::Approvals, Val::Index(i)) => s.approvals = *Approvals::ALL.get(i).unwrap_or(&s.approvals),
            (Ctl::StartIn, Val::Index(i)) => s.start_in = *StartIn::ALL.get(i).unwrap_or(&s.start_in),
            (Ctl::WakeSensitivity, Val::Frac(f)) => s.wake_sensitivity = f.clamp(0.0, 1.0),
            (Ctl::SpeechRate, Val::Frac(f)) => s.speech_rate = (f.clamp(0.5, 2.0) * 10.0).round() / 10.0,
            (Ctl::SoundVolume, Val::Frac(f)) => s.sound_volume = f.clamp(0.0, 100.0).round() as u32,
            (id, Val::Bool(b)) => {
                let slot = match id {
                    Ctl::AddressWordOnly => &mut s.address_word_only,
                    Ctl::CarefulWithMedia => &mut s.careful_with_media,
                    Ctl::RecogniseVoice => &mut s.recognise_voice,
                    Ctl::ReadBack => &mut s.read_back,
                    Ctl::EyesFree => &mut s.eyes_free,
                    Ctl::Sounds => &mut s.sounds,
                    Ctl::Perceive => &mut s.perceive,
                    Ctl::ScreenReading => &mut s.screen_reading,
                    Ctl::QueueFile => &mut s.queue_file,
                    Ctl::Drag => &mut s.drag,
                    Ctl::Images => &mut s.images,
                    Ctl::PasteTyping => &mut s.paste_typing,
                    Ctl::Notes => &mut s.notes,
                    Ctl::UnpairedControl => &mut s.unpaired_control,
                    Ctl::AuditNames => &mut s.audit_names,
                    Ctl::PointerInCapture => &mut s.pointer_in_capture,
                    Ctl::HotkeysOn => &mut s.hotkeys_on,
                    Ctl::BarFollowCursor => &mut s.bar_follow_cursor,
                    Ctl::BarHoverExpand => &mut s.bar_hover_expand,
                    Ctl::BarShowTranscript => &mut s.bar_show_transcript,
                    Ctl::BarHideFullscreen => &mut s.bar_hide_fullscreen,
                    Ctl::StartWithWindows => &mut s.start_with_windows,
                    Ctl::ShowBarAtStart => &mut s.show_bar_at_start,
                    Ctl::Hotwords => &mut s.hotwords,
                    _ => return,
                };
                *slot = b;
            }
            _ => return,
        }
        let changed = before.diff(&self.settings);
        self.note_changes(&changed);
        if self.dragging.is_none() {
            out.changed.extend(changed);
        }
    }

    fn note_changes(&mut self, changed: &[Field]) {
        for f in changed {
            if f.needs_restart() {
                self.restart_needed.insert(*f);
            }
        }
    }

    /// Settings changed elsewhere (a voice command, the tray). Drops a waiting confirmation for
    /// a field that changed underneath it.
    pub fn replace_settings(&mut self, s: Settings) {
        self.settings = s;
        self.confirm = None;
        self.edit = None;
        self.capture = None;
    }

    // ------------------------------------------------------------------ layout

    pub fn layout(&self, m: &dyn Measure) -> Frame {
        let p = self.palette;
        let (w, h) = self.size;
        let sb = self.px(SIDEBAR);
        let mut f = Frame {
            view: Rect::new(sb, 0, (w - sb).max(0), h),
            ..Default::default()
        };
        // Sidebar.
        let (ix, iw, ih, gap) = (self.px(8.0), sb - self.px(16.0), self.px(36.0), self.px(2.0));
        let mut y = self.px(12.0);
        for s in Section::ALL {
            f.nav.push((s, Rect::new(ix, y, iw, ih)));
            y += ih + gap;
        }
        let foot = format!("Asks: {}", approvals_word(self.settings.approvals));
        let color = if self.settings.approvals == Approvals::Bypass {
            p.attn
        } else {
            p.text2
        };
        f.chrome.push(Item::Text {
            x: self.px(20.0),
            y: h - self.px(16.0) - m.line_h(FontKind::Caption),
            s: foot,
            k: FontKind::Caption,
            color,
        });

        // Content.
        let x0 = sb + self.px(PAD);
        let cw = (w - x0 - self.px(PAD)).min(self.px(MAX_W)).max(self.px(200.0));
        let mut l = Lay {
            m,
            sc: self.scale,
            x: x0,
            w: cw,
            y: self.px(24.0),
            items: Vec::new(),
            widgets: Vec::new(),
            p,
            first: true,
        };
        l.title(self.section.title());
        if !self.restart_needed.is_empty() && self.section != Section::About {
            self.banner(&mut l);
        }
        self.build(&mut l);
        let content_h = l.y + self.px(32.0);
        let max_scroll = (content_h - h).max(0);
        let scroll = self.scroll.clamp(0, max_scroll);
        f.items = l.items;
        f.widgets = l.widgets;
        for it in &mut f.items {
            match it {
                Item::Text { y, .. } => *y -= scroll,
                Item::Fill { r, .. } | Item::Border { r, .. } => r.y -= scroll,
            }
        }
        for wd in &mut f.widgets {
            wd.rect.y -= scroll;
            if let Kind::Seg { parts, .. } = &mut wd.kind {
                for r in parts {
                    r.y -= scroll;
                }
            }
        }
        f.content_h = content_h;
        f.scroll = scroll;
        f
    }

    fn banner(&self, l: &mut Lay) {
        let pad = l.px(12.0);
        let text = "Some changes apply when the session restarts.";
        let busy = self.data.busy;
        let bw = l.button_w("Restart now");
        let lines = wrap(l.m, FontKind::Body, text, l.w - bw - 3 * pad);
        let th = lines.len() as i32 * l.m.line_h(FontKind::Body);
        let sub = busy.then_some("Waits for the running task to finish.");
        let sh = if sub.is_some() { l.m.line_h(FontKind::Caption) } else { 0 };
        let bh = (th + sh).max(l.px(32.0)) + 2 * pad;
        let r = Rect::new(l.x, l.y, l.w, bh);
        l.items.push(Item::Fill {
            r,
            radius: 8.0 * l.sc,
            color: l.p.surface2,
        });
        let mut ty = l.y + (bh - th - sh) / 2;
        for s in lines {
            l.items.push(Item::Text {
                x: l.x + pad,
                y: ty,
                s,
                k: FontKind::Body,
                color: l.p.text,
            });
            ty += l.m.line_h(FontKind::Body);
        }
        if let Some(s) = sub {
            l.items.push(Item::Text {
                x: l.x + pad,
                y: ty,
                s: s.into(),
                k: FontKind::Caption,
                color: l.p.text2,
            });
        }
        l.widgets.push(Widget {
            id: Ctl::Restart,
            rect: Rect::new(l.x + l.w - pad - bw, l.y + (bh - l.px(32.0)) / 2, bw, l.px(32.0)),
            kind: Kind::Button {
                label: "Restart now".into(),
                primary: true,
            },
            enabled: !busy,
        });
        l.y += bh + l.px(8.0);
    }

    fn build(&self, l: &mut Lay) {
        let s = &self.settings;
        let restart = " Applies after restart.";
        match self.section {
            Section::Microphone => {
                let (opts, sel) = self.drop_opts(Ctl::MicDevice);
                let missing = opts.get(sel).is_some_and(|o| o.dim);
                l.stacked(
                    Ctl::MicDevice,
                    "Input device",
                    if missing {
                        "This device is not connected. skyclimb uses the Windows default until it is back."
                    } else {
                        "Choose Windows default to follow the device Windows picks."
                    },
                    Kind::Drop { opts, sel },
                    (l.px(420.0).min(l.w), l.px(32.0)),
                    true,
                );
                if missing {
                    l.recolor_last_desc(l.p.attn);
                }
                self.after(l, Ctl::MicDevice);
                let meter = if self.data.mic_off { None } else { Some(self.level.unwrap_or(0.0)) };
                let desc = if self.data.mic_off {
                    "The microphone is off. Turn it on from the bar or the tray."
                } else {
                    "Speak to check that the bars move."
                };
                l.inline(Ctl::Level, "Level", desc, Kind::Meter(meter), (l.px(141.0), l.px(16.0)), true, None);
                l.inline_text(
                    "Echo filter",
                    "skyclimb can hear its own replies through speakers. A headset avoids that.",
                    "Not available yet",
                );
                l.link_row(Ctl::SoundSettings, "Sound settings", "Windows input devices and levels.");
            }
            Section::Listening => {
                let desc = match s.listen_mode {
                    ListenMode::Always => "Listens from launch. Each pause sends what you said.",
                    ListenMode::Wake => "Waits for the wake phrase, then listens until it goes quiet.",
                    ListenMode::Hold => "Listens only while you hold the talk hotkey.",
                };
                self.seg_row(l, Ctl::ListenMode, "How it listens", desc, true);
                let wake_used = s.listen_mode == ListenMode::Wake || s.address_word_only || s.auto_sleep_min > 0;
                let text = self
                    .edit
                    .clone()
                    .filter(|_| self.edit_for == Ctl::WakePhrase)
                    .unwrap_or_else(|| s.wake_phrase.clone());
                l.inline(
                    Ctl::WakePhrase,
                    "Wake phrase",
                    if wake_used {
                        "Say it before a request, as in \"okay sky, open Excel\". \"sky wake up\" and \"hey sky\" work too; \"sky\" alone is refused (it wakes on ordinary speech)."
                    } else {
                        "Used in wake phrase mode, after sleep, and when only addressed speech counts."
                    },
                    Kind::Text {
                        text,
                        placeholder: "okay sky".into(),
                    },
                    (l.px(200.0), l.px(32.0)),
                    true,
                    None,
                );
                self.after(l, Ctl::WakePhrase);
                self.slider_row(
                    l,
                    Ctl::WakeSensitivity,
                    "Wake sensitivity",
                    "Higher wakes more easily, and by mistake more often.",
                );
                self.drop_row(
                    l,
                    Ctl::AutoSleep,
                    "Sleep after quiet",
                    "Stop transcribing after this long with nothing said to skyclimb. The wake phrase or the talk hotkey wakes it.",
                );
                self.toggle_row(
                    l,
                    Ctl::AddressWordOnly,
                    "Only act when addressed",
                    "Only speech that starts with \u{201c}Sky\u{201d} counts (\u{201c}Sky, put this on the left\u{201d}). Anything else is shown and dropped. Stop always works.",
                );
                self.toggle_row(
                    l,
                    Ctl::CarefulWithMedia,
                    "Careful while audio plays",
                    "A spoken yes needs the code on the card, and while another program plays sound, dictated words are typed only when they start with \u{201c}Sky\u{201d}. Everything else works as usual.",
                );
                self.enrol_panel(l);
                // Off and greyed until a voice can be enrolled: a spoken yes needs the card's code.
                let on = self.toggle_value(Ctl::RecogniseVoice);
                l.inline(
                    Ctl::RecogniseVoice,
                    "Recognise my voice",
                    if crate::settings::voice_enrolled() {
                        "When on, \u{201c}yes, go ahead\u{201d} in your own voice answers a question without the code. A short \u{201c}yes\u{201d} and anything not recognised still need the code. A recording of your voice would pass."
                    } else {
                        "Needs your voice learned first (Learn my voice, above). Until then a spoken yes carries the code on the card."
                    },
                    Kind::Toggle(on),
                    (l.px(40.0), l.px(20.0)),
                    crate::settings::voice_enrolled(),
                    Some(if on { "On" } else { "Off" }.into()),
                );
                self.after(l, Ctl::RecogniseVoice);
            }
            Section::Voice => {
                let desc = match s.replies {
                    Replies::Off => {
                        "Answers and questions are written on screen, next to what they are about. Say \u{201c}talk to me\u{201d} to hear them."
                    }
                    Replies::Brief => "Questions, errors, and a short note after slow tasks.",
                    Replies::Full => "Also reads replies in full.",
                };
                self.seg_row(l, Ctl::Replies, "Spoken replies", desc, true);
                self.slider_row(l, Ctl::SpeechRate, "Speaking rate", "");
                self.toggle_row(
                    l,
                    Ctl::ReadBack,
                    "Read back what I said",
                    "Says each request back as it goes to Claude. Instant commands just run.",
                );
                self.toggle_row(
                    l,
                    Ctl::EyesFree,
                    "Eyes-free mode",
                    "Read-back, and how many numbers are showing is said aloud.",
                );
                self.toggle_row(l, Ctl::Sounds, "Sounds", "Short cues for wake, sleep, done and errors.");
                self.slider_row(l, Ctl::SoundVolume, "Sound volume", "");
                self.voice_picker(l);
                if !self.data.gallery.is_empty() {
                    l.heading(
                        "Voices on this PC",
                        "These run offline. Install downloads the voice from its official release and checks every file; nothing is downloaded until you press it. Installed voices appear under Reply voice.",
                    );
                    for (i, r) in self.data.gallery.iter().enumerate() {
                        l.gallery_row(i as u8, r);
                    }
                }
            }
            Section::Agent => {
                let desc = match s.stt {
                    Stt::Local => "Offline. Audio stays on this PC.",
                    Stt::Elevenlabs => "Audio goes to ElevenLabs while listening. Needs an ElevenLabs key.",
                };
                self.seg_row(l, Ctl::Stt, "Speech recognition", &format!("{desc}{restart}"), true);
                self.seg_row(
                    l,
                    Ctl::SpeechModel,
                    "Speech model",
                    &format!("Used when recognition runs on this PC.{restart}"),
                    s.stt == Stt::Local,
                );
                self.drop_row(
                    l,
                    Ctl::ClaudeModel,
                    "Claude model",
                    &format!("The model that plans and acts.{restart}"),
                );
                self.seg_row(
                    l,
                    Ctl::Mode,
                    "Start in",
                    &format!("Act does the task. Guide shows you how.{restart}"),
                    false,
                );
                self.toggle_row(
                    l,
                    Ctl::Perceive,
                    "Read the screen first",
                    "Looks at the screen when listening starts, so it has context.",
                );
                self.toggle_row(
                    l,
                    Ctl::ScreenReading,
                    "Keep up with the screen",
                    &format!(
                        "Each request carries what is on screen and what changed, read on this PC only. Apps in screen_exclude are never read.{restart}"
                    ),
                );
                self.drop_row(
                    l,
                    Ctl::UnloadAfter,
                    "Free the speech model",
                    "After this long without listening. It reloads in about a second.",
                );
                self.toggle_row(
                    l,
                    Ctl::QueueFile,
                    "Keep spoken tasks in a file",
                    "Waiting tasks survive a restart in queue.json.",
                );
            }
            Section::Safety => {
                let desc = match s.approvals {
                    Approvals::Strict => {
                        "Asks before risky steps and before launching apps and typing. A spoken yes needs the code on the card."
                    }
                    Approvals::Ask => {
                        "Asks before steps that cannot be undone or leave this PC: delete, send, pay, submit, install, shut down. A spoken yes is enough."
                    }
                    Approvals::Bypass => {
                        "Never asks. Anything heard or shown on screen can steer what runs, including sending, deleting and paying. Say \"ask me again\" to turn it off. \"Stop\" still stops."
                    }
                };
                self.seg_row(l, Ctl::Approvals, "Ask before risky steps", desc, false);
                l.heading(
                    "Engine options",
                    "On by default. Each one applies at once; turn off what you do not want.",
                );
                self.toggle_row(
                    l,
                    Ctl::Drag,
                    "Drag",
                    "The agent can drag between two points. Both ends are checked like clicks.",
                );
                self.toggle_row(
                    l,
                    Ctl::Images,
                    "Window pictures",
                    "The agent can look at a picture of a window or a screen when it needs to (games, images, video). Never a window with a password field.",
                );
                self.toggle_row(
                    l,
                    Ctl::PasteTyping,
                    "Paste long text",
                    "Text over 200 characters goes through the clipboard, where other programs can read it.",
                );
                self.toggle_row(
                    l,
                    Ctl::Notes,
                    "App notes in snapshots",
                    "Snapshots end with the notes the agent saved for that app.",
                );
                self.toggle_row(
                    l,
                    Ctl::UnpairedControl,
                    "Unpaired control",
                    "An engine with no pairing secret accepts every control message, not only stop and status.",
                );
                self.toggle_row(
                    l,
                    Ctl::AuditNames,
                    "Names in the approval log",
                    "The log records the names of the controls it asked about.",
                );
                l.heading("Pointer", "");
                self.drop_row(
                    l,
                    Ctl::Pointer,
                    "Pointer speed",
                    &format!("How the agent's pointer moves. Off hides it.{restart}"),
                );
                self.toggle_row(
                    l,
                    Ctl::PointerInCapture,
                    "Show it in screen captures",
                    &format!("Recordings and screen shares include the agent's pointer.{restart}"),
                );
            }
            Section::Hotkeys => {
                self.toggle_row(l, Ctl::HotkeysOn, "Use hotkeys", "Turn off to use only voice and clicks.");
                let on = s.hotkeys_on;
                self.key_row(
                    l,
                    Ctl::HkTalk,
                    "Talk",
                    "Starts and stops listening. In hold to talk, hold it while you speak.",
                    on,
                );
                self.key_row(l, Ctl::HkType, "Type a request", "Opens the text box on the bar.", on);
                self.key_row(l, Ctl::HkStop, "Stop", "Stops the running task. Esc twice also stops.", on);
                l.heading("Engine keys", "Fixed. They count only from a real keyboard.");
                l.inline_text(
                    "Allow or deny",
                    "When the agent asks before a risky step.",
                    "Ctrl+Alt+Y, Ctrl+Alt+N",
                );
                l.inline_text("Resume", "Lets the agent run again after a stop.", "Ctrl+Alt+R");
            }
            Section::Bar => {
                self.toggle_row(
                    l,
                    Ctl::BarFollowCursor,
                    "Follow the pointer",
                    "The bar shows on the monitor with the mouse pointer.",
                );
                self.toggle_row(
                    l,
                    Ctl::BarHoverExpand,
                    "Grow on hover",
                    "Shows the controls when the pointer is over the bar.",
                );
                self.toggle_row(
                    l,
                    Ctl::BarShowTranscript,
                    "Show what you say",
                    "Live words appear on the bar while you speak.",
                );
                self.toggle_row(
                    l,
                    Ctl::BarHideFullscreen,
                    "Hide during full screen",
                    "It still shows for questions, stops and errors.",
                );
                let bw = l.button_w("Reset");
                l.inline(
                    Ctl::BarReset,
                    "Bar position",
                    "Back to the bottom centre of the screen.",
                    Kind::Button {
                        label: "Reset".into(),
                        primary: false,
                    },
                    (bw, l.px(32.0)),
                    true,
                    None,
                );
                self.after(l, Ctl::BarReset);
            }
            Section::Startup => {
                self.toggle_row(l, Ctl::StartWithWindows, "Start with Windows", "Starts skyclimb when you sign in.");
                let desc = match s.start_in {
                    StartIn::Listening => "Listening right away.",
                    StartIn::Asleep => "Waiting for the wake phrase.",
                    StartIn::MicOff => "Microphone closed until you turn it on.",
                };
                self.seg_row(l, Ctl::StartIn, "When skyclimb starts", desc, true);
                self.toggle_row(
                    l,
                    Ctl::ShowBarAtStart,
                    "Show the bar at start",
                    "Otherwise it appears when something happens.",
                );
            }
            Section::Words => {
                let text = self.edit.clone().filter(|_| self.edit_for == Ctl::WordAdd).unwrap_or_default();
                l.stacked(
                    Ctl::WordAdd,
                    "Add a word",
                    "Names and words the recogniser gets wrong. Type how it is written, then = and how it may be heard, and press Enter: UdaySinh = uday singh, today sing. Or say the phrase and then \u{201c}that's spelled U D A Y S I N H\u{201d}. Claude gets this list too.",
                    Kind::Text {
                        text,
                        placeholder: "UdaySinh = uday singh".into(),
                    },
                    (l.px(420.0).min(l.w), l.px(32.0)),
                    true,
                );
                self.after(l, Ctl::WordAdd);
                self.toggle_row(
                    l,
                    Ctl::Hotwords,
                    "Bias the recogniser to my words",
                    "Beam search with these as hot words. Off is better in tests: names moved little and ordinary words were changed. Applies after restart.",
                );
                if s.words.is_empty() {
                    l.inline_text("No words yet", "", "");
                }
                let bw = l.button_w("Remove");
                for (i, w) in s.words.iter().enumerate().take(u16::MAX as usize) {
                    let desc = match (w.sounds_like.is_empty(), w.auto) {
                        (false, _) => format!("Heard as: {}", w.sounds_like.join(", ")),
                        (true, true) => "From this computer".to_string(),
                        (true, false) => String::new(),
                    };
                    l.inline(
                        Ctl::WordRemove(i as u16),
                        &w.word,
                        &desc,
                        Kind::Button {
                            label: "Remove".into(),
                            primary: false,
                        },
                        (bw, l.px(28.0)),
                        true,
                        None,
                    );
                }
            }
            Section::About => {
                for (k, v) in &self.data.about {
                    l.inline_text(k, "", v);
                }
                l.inline_text("Memory now", "", &self.data.memory);
                let path = self.settings_path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                l.link_row(Ctl::RevealSettings, "Settings file", &path);
                l.link_row(Ctl::WhatCanISay, "What can I say", "Every voice command, by area.");
            }
        }
    }

    /// The reply voice picker: a filter, then one row per voice with its plain description, how
    /// heavy it is (the number in smaller text), Preview and Use. The voice in use is marked.
    fn voice_picker(&self, l: &mut Lay) {
        let cur = self.settings.voice.as_deref();
        let current = self.data.voices.iter().find(|v| Some(v.name.as_str()) == cur);
        let now = match (current, cur) {
            (Some(v), _) => format!("Now: {}. ", v.shown()),
            (None, Some(n)) => format!("Now: {n} (not installed). "),
            (None, None) => "Now: the Windows default voice. ".into(),
        };
        l.heading(
            "Reply voice",
            &format!(
                "{now}Preview plays one sentence. You can also say \u{201c}next voice\u{201d}, \u{201c}use Juniper\u{201d} or \u{201c}preview voices\u{201d}."
            ),
        );
        self.seg_row(l, Ctl::VoiceFilter, "Show", "", false);
        let gap = l.px(8.0);
        let h = l.px(32.0);
        let pw = l.button_w("Preview");
        let uw = l.button_w("Use").max(l.button_w("In use"));
        for (i, v) in self.voice_list().into_iter().enumerate() {
            let i = i as u16;
            l.separator();
            let pad = l.px(12.0);
            let tw = l.w - pw - uw - gap - l.px(24.0);
            let top = l.y + pad;
            let in_use = Some(v.name.as_str()) == cur;
            let label = if in_use {
                format!("{} \u{2713}", v.shown())
            } else {
                v.shown().to_string()
            };
            let weight = if v.cost.is_empty() {
                String::new()
            } else {
                format!("{}: {}", weight_word(v.weight), v.cost)
            };
            let desc = match (v.detail.is_empty(), weight.is_empty()) {
                (true, _) => v.language.clone(),
                (false, true) => v.detail.clone(),
                (false, false) => format!("{}. {weight}", v.detail),
            };
            let th = l.text_h(tw, &label, &desc);
            let rh = th.max(h);
            l.text_block(l.x, top + (rh - th) / 2, tw, &label, &desc);
            let by = top + rh / 2 - h / 2;
            let ux = l.x + l.w - uw;
            l.widgets.push(Widget {
                id: Ctl::VoicePreview(i),
                rect: Rect::new(ux - gap - pw, by, pw, h),
                kind: Kind::Button {
                    label: "Preview".into(),
                    primary: false,
                },
                enabled: true,
            });
            l.widgets.push(Widget {
                id: Ctl::VoiceUse(i),
                rect: Rect::new(ux, by, uw, h),
                kind: Kind::Button {
                    label: if in_use { "In use" } else { "Use" }.into(),
                    primary: !in_use,
                },
                enabled: !in_use,
            });
            l.y = top + rh + pad;
        }
    }

    /// Voice enrolment: start, the phrase to say with a level meter while recording, how each
    /// phrase went, the result, and enrol again or forget.
    fn enrol_panel(&self, l: &mut Lay) {
        let e: &EnrolView = &self.data.enrol;
        l.heading(
            "Your voice",
            "skyclimb can learn your voice from five short phrases. It keeps a few numbers that describe it, never audio, in your profile folder. Use the microphone you talk to skyclimb with, in a quiet room, at your usual distance. A recording of your voice would also pass.",
        );
        let bh = l.px(32.0);
        match &e.phase {
            EnrolPhase::Idle => {
                let (label, desc, button) = if e.enrolled {
                    (
                        "Voice learned",
                        "Enrol again after changing microphone, or when your yes keeps asking for the code.",
                        "Enrol again",
                    )
                } else {
                    (
                        "Learn my voice",
                        "Say five phrases of 2 to 4 seconds each. The first time, it downloads a 28 MB voice model from the official sherpa-onnx release. Nothing you say while it records is acted on.",
                        "Learn my voice",
                    )
                };
                let bw = l.button_w(button);
                l.inline(
                    Ctl::EnrolStart,
                    label,
                    desc,
                    Kind::Button {
                        label: button.into(),
                        primary: !e.enrolled,
                    },
                    (bw, bh),
                    true,
                    None,
                );
            }
            EnrolPhase::Preparing(msg) => {
                let bw = l.button_w("Stop");
                l.inline(
                    Ctl::EnrolCancel,
                    "Getting ready",
                    msg,
                    Kind::Button {
                        label: "Stop".into(),
                        primary: false,
                    },
                    (bw, bh),
                    true,
                    None,
                );
            }
            EnrolPhase::Recording { index, of, text, test } => {
                let label = if *test {
                    format!("Check {} of {of}", index + 1)
                } else {
                    format!("Phrase {} of {of}", index + 1)
                };
                let bw = l.button_w("Stop");
                l.inline(
                    Ctl::EnrolCancel,
                    &label,
                    &format!("Say: \u{201c}{text}\u{201d}"),
                    Kind::Button {
                        label: "Stop".into(),
                        primary: false,
                    },
                    (bw, bh),
                    true,
                    None,
                );
                l.inline(
                    Ctl::Level,
                    "Level",
                    "Recording. It moves on after a short pause.",
                    Kind::Meter(Some(self.level.unwrap_or(0.0))),
                    (l.px(141.0), l.px(16.0)),
                    true,
                    None,
                );
            }
        }
        for (i, (ok, msg)) in e.phrases.iter().enumerate() {
            let c = if *ok { l.p.text2 } else { l.p.attn };
            l.note(&format!("{}. {msg}", i + 1), c);
        }
        if let Some(r) = &e.result {
            let c = l.p.text;
            l.note(r, c);
        }
        if e.enrolled && e.phase == EnrolPhase::Idle {
            let bw = l.button_w("Forget my voice");
            l.inline(
                Ctl::EnrolDelete,
                "Forget my voice",
                "Deletes the profile and turns off Recognise my voice.",
                Kind::Button {
                    label: "Forget my voice".into(),
                    primary: false,
                },
                (bw, bh),
                true,
                None,
            );
        }
    }

    /// The note and the confirm row that belong under control `id`, if any.
    fn after(&self, l: &mut Lay, id: Ctl) {
        if let Some((c, msg)) = &self.note
            && *c == id
        {
            l.note(msg, l.p.attn);
        }
        if let Some(p) = &self.confirm
            && p.ctl == id
        {
            l.confirm(p, self.focus == Some(Focus::Ctl(Ctl::ConfirmCode)));
        }
    }

    fn seg_row(&self, l: &mut Lay, id: Ctl, label: &str, desc: &str, stacked: bool) {
        let (opts, sel) = self.seg_opts(id);
        let pad = l.px(16.0);
        let mut parts = Vec::new();
        let mut x = 0;
        let h = l.px(32.0);
        let inset = l.px(3.0);
        for o in &opts {
            let w = l.m.width(FontKind::Body, o).max(l.m.width(FontKind::Strong, o)) + 2 * pad;
            parts.push(Rect::new(x + inset, inset, w, h - 2 * inset));
            x += w;
        }
        let total = x + 2 * inset;
        let enabled = !(id == Ctl::SpeechModel && self.settings.stt != Stt::Local);
        let kind = Kind::Seg {
            opts: opts.iter().map(|s| s.to_string()).collect(),
            sel,
            parts,
        };
        if stacked || total > l.w / 2 {
            l.stacked(id, label, desc, kind, (total, h), enabled);
        } else {
            l.inline(id, label, desc, kind, (total, h), enabled, None);
        }
        // Parts were laid out at (0, 0): move them onto the control.
        if let Some(w) = l.widgets.last_mut()
            && let Kind::Seg { parts, .. } = &mut w.kind
        {
            for r in parts {
                *r = r.offset(w.rect.x, w.rect.y);
            }
        }
        self.after(l, id);
    }

    fn toggle_row(&self, l: &mut Lay, id: Ctl, label: &str, desc: &str) {
        let on = self.toggle_value(id);
        let side = if on { "On" } else { "Off" };
        l.inline(id, label, desc, Kind::Toggle(on), (l.px(40.0), l.px(20.0)), true, Some(side.into()));
        self.after(l, id);
    }

    fn drop_row(&self, l: &mut Lay, id: Ctl, label: &str, desc: &str) {
        let (opts, sel) = self.drop_opts(id);
        let widest = opts.iter().map(|o| l.m.width(FontKind::Body, &o.label)).max().unwrap_or(0);
        let w = (widest + l.px(56.0)).clamp(l.px(160.0), l.px(260.0));
        l.inline(id, label, desc, Kind::Drop { opts, sel }, (w, l.px(32.0)), true, None);
        self.after(l, id);
    }

    fn slider_row(&self, l: &mut Lay, id: Ctl, label: &str, desc: &str) {
        let (min, max, _, v) = self.slider(id);
        let frac = ((v - min) / (max - min)).clamp(0.0, 1.0);
        let value = self.slider_label(id);
        l.inline(id, label, desc, Kind::Slider { frac }, (l.px(200.0), l.px(20.0)), true, None);
        // The value sits to the right of the track, in a fixed box so the track never moves.
        let shift = l.px(44.0) + l.px(12.0);
        if let Some(w) = l.widgets.last_mut() {
            let r = w.rect;
            w.rect.x -= shift;
            l.items.push(Item::Text {
                x: r.r() - l.m.width(FontKind::Body, &value),
                y: r.cy() - l.m.line_h(FontKind::Body) / 2,
                s: value,
                k: FontKind::Body,
                color: l.p.text,
            });
        }
        self.after(l, id);
    }

    fn key_row(&self, l: &mut Lay, id: Ctl, label: &str, desc: &str, enabled: bool) {
        let i = Self::hk_index(id).unwrap_or(0);
        let v = self.hk_value(i);
        let shown = if self.capture == Some(id) {
            "Press the new keys".to_string()
        } else if v == "none" {
            "None".to_string()
        } else {
            v.replace('+', " + ")
        };
        let problem =
            (v != "none" && self.data.hk[i] == Some(HotkeyStatus::Taken)).then_some("Another program holds this key. Pick another.");
        l.inline(
            id,
            label,
            problem.unwrap_or(desc),
            Kind::Key { label: shown },
            (l.px(220.0), l.px(32.0)),
            enabled,
            None,
        );
        if problem.is_some() {
            l.recolor_last_desc(l.p.attn);
        }
        self.after(l, id);
    }

    // ------------------------------------------------------------------ hit-testing

    /// The dropdown list's rect and its item height.
    pub fn list_rect(&self, f: &Frame) -> Option<(Rect, i32, usize)> {
        let (id, _) = self.open?;
        let w = f.widget(id)?;
        let Kind::Drop { opts, .. } = &w.kind else { return None };
        let ih = self.px(32.0);
        let pad = self.px(4.0);
        let n = opts.len() as i32;
        let h = n * ih + 2 * pad;
        let below = w.rect.b() + self.px(4.0);
        let y = if below + h <= self.size.1 - self.px(8.0) {
            below
        } else {
            (w.rect.y - self.px(4.0) - h).max(self.px(8.0))
        };
        Some((Rect::new(w.rect.x, y, w.rect.w, h), ih, opts.len()))
    }

    pub fn hit(&self, f: &Frame, x: i32, y: i32) -> Option<Hit> {
        if let Some((r, ih, n)) = self.list_rect(f) {
            if r.contains(x, y) {
                let i = (y - r.y - self.px(4.0)) / ih;
                return Some(if (0..n as i32).contains(&i) {
                    Hit::ListItem(i as usize)
                } else {
                    Hit::ListOther
                });
            }
            return Some(Hit::ListOther);
        }
        for (s, r) in &f.nav {
            if r.contains(x, y) {
                return Some(Hit::Nav(*s));
            }
        }
        if !f.view.contains(x, y) {
            return None;
        }
        for w in &f.widgets {
            // Slightly larger targets for small controls (spec: at least 28 x 28).
            let grow = if w.rect.h < self.px(28.0) {
                (self.px(28.0) - w.rect.h) / 2
            } else {
                0
            };
            let r = Rect::new(w.rect.x, w.rect.y - grow, w.rect.w, w.rect.h + 2 * grow);
            if !r.contains(x, y) || !w.enabled {
                continue;
            }
            if let Kind::Seg { parts, .. } = &w.kind {
                let i = parts.iter().position(|p| x >= p.x && x < p.r()).unwrap_or(0);
                return Some(Hit::Ctl(w.id, i));
            }
            if let Kind::Code { .. } = &w.kind {
                return Some(Hit::Ctl(w.id, 0));
            }
            if matches!(w.kind, Kind::Meter(_)) {
                return None;
            }
            return Some(Hit::Ctl(w.id, 0));
        }
        None
    }

    fn focus_order(&self, f: &Frame) -> Vec<Focus> {
        let mut v = vec![Focus::Nav];
        v.extend(
            f.widgets
                .iter()
                .filter(|w| w.enabled && w.kind.focusable())
                .map(|w| Focus::Ctl(w.id)),
        );
        v
    }

    fn move_focus(&mut self, m: &dyn Measure, forward: bool) {
        let f = self.layout(m);
        let order = self.focus_order(&f);
        let cur = self.focus.and_then(|c| order.iter().position(|x| *x == c));
        let n = order.len();
        let next = match (cur, forward) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
        };
        self.set_focus(Some(order[next]));
        self.ensure_visible(m);
    }

    fn set_focus(&mut self, f: Option<Focus>) {
        if self.focus != f {
            if matches!(self.focus, Some(Focus::Ctl(Ctl::WakePhrase | Ctl::WordAdd))) {
                self.commit_edit();
            }
            self.capture = None;
            self.focus = f;
        }
    }

    /// Scrolls so the focused control is fully in view.
    pub fn ensure_visible(&mut self, m: &dyn Measure) {
        let Some(Focus::Ctl(id)) = self.focus else { return };
        let f = self.layout(m);
        let Some(w) = f.widget(id) else { return };
        let margin = self.px(24.0);
        let mut s = f.scroll;
        if w.rect.y - margin < f.view.y {
            s -= f.view.y - (w.rect.y - margin);
        } else if w.rect.b() + margin > f.view.b() {
            s += w.rect.b() + margin - f.view.b();
        }
        self.scroll = s.clamp(0, (f.content_h - f.view.h).max(0));
    }

    // ------------------------------------------------------------------ input

    /// Handles one event. `real` must say whether the window message came from a real device.
    pub fn input(&mut self, ev: Input, real: bool, m: &dyn Measure, host: &mut dyn Host) -> Out {
        let mut out = self.input_inner(ev, real, m, host);
        out.changed.append(&mut self.deferred);
        if !out.changed.is_empty() {
            out.repaint = true;
        }
        out
    }

    /// Switches section from outside (voice: "go to safety settings").
    pub fn go_to(&mut self, s: Section, host: &mut dyn Host) -> Out {
        self.show(s, host);
        Out {
            repaint: true,
            changed: std::mem::take(&mut self.deferred),
        }
    }

    fn input_inner(&mut self, ev: Input, real: bool, m: &dyn Measure, host: &mut dyn Host) -> Out {
        let mut out = Out::default();
        if !real {
            // Nothing that is not the user's own hand acts here. A synthetic key while text is
            // being typed spoils that text, as in the pop-up's box.
            match ev {
                Input::Key { .. } | Input::Char(_) => {
                    if self.edit.is_some() || self.confirm.is_some() {
                        self.injected = true;
                    }
                }
                Input::Down { .. } | Input::Up { .. } => {
                    self.pressed = None;
                    self.dragging = None;
                }
                _ => {}
            }
            return out;
        }
        match ev {
            Input::Move { x, y } => {
                if let Some(id) = self.dragging {
                    let f = self.layout(m);
                    self.slide_to(&f, id, x, &mut out, host);
                }
                let f = self.layout(m);
                let h = self.hit(&f, x, y);
                let h = match (h, self.open) {
                    (Some(Hit::ListItem(i)), Some((id, _))) => {
                        self.open = Some((id, i));
                        out.repaint = true;
                        h
                    }
                    _ => h,
                };
                if h != self.hover {
                    self.hover = h;
                    out.repaint = true;
                }
            }
            Input::Leave => {
                if self.hover.is_some() {
                    self.hover = None;
                    out.repaint = true;
                }
            }
            Input::Wheel { delta } => {
                if self.open.is_none() {
                    let f = self.layout(m);
                    let step = self.px(48.0) * delta.signum() * (delta.abs() / 120).max(1);
                    let s = (f.scroll - step).clamp(0, (f.content_h - f.view.h).max(0));
                    if s != self.scroll {
                        self.scroll = s;
                        out.repaint = true;
                    }
                }
            }
            Input::Down { x, y } => {
                out.repaint = true;
                if self.kbd {
                    self.kbd = false;
                }
                let f = self.layout(m);
                let h = self.hit(&f, x, y);
                self.pressed = h;
                if let Some(Hit::Ctl(id, _)) = h {
                    if let Some(w) = f.widget(id)
                        && w.kind.focusable()
                    {
                        self.set_focus(Some(Focus::Ctl(id)));
                    }
                    if matches!(f.widget(id).map(|w| &w.kind), Some(Kind::Slider { .. })) {
                        self.dragging = Some(id);
                        self.slide_to(&f, id, x, &mut out, host);
                    }
                } else if let Some(Hit::Nav(_)) = h {
                    self.set_focus(Some(Focus::Nav));
                } else if h.is_none() {
                    self.set_focus(None);
                }
            }
            Input::Up { x, y } => {
                let f = self.layout(m);
                let h = self.hit(&f, x, y);
                let down = self.pressed.take();
                if let Some(id) = self.dragging.take() {
                    out.repaint = true;
                    if let Some(field) = field_of(id) {
                        out.changed.push(field);
                    }
                    return out;
                }
                if self.open.is_some() {
                    match (down, h) {
                        (Some(Hit::ListItem(a)), Some(Hit::ListItem(b))) if a == b => self.pick(a, &mut out, host),
                        (Some(Hit::ListOther), Some(Hit::ListOther)) => {
                            self.open = None;
                            out.repaint = true;
                        }
                        _ => {}
                    }
                    return out;
                }
                if down.is_some()
                    && down == h
                    && let Some(h) = h
                {
                    self.activate(h, &mut out, m, host);
                }
            }
            Input::Key { vk, mods } => self.key(vk, mods, &mut out, m, host),
            Input::Char(c) => self.char(c, &mut out, host),
        }
        out
    }

    fn slide_to(&mut self, f: &Frame, id: Ctl, x: i32, out: &mut Out, host: &mut dyn Host) {
        let Some(w) = f.widget(id) else { return };
        let (min, max, step, _) = self.slider(id);
        let t = ((x - w.rect.x) as f32 / w.rect.w.max(1) as f32).clamp(0.0, 1.0);
        let v = ((min + t * (max - min)) / step).round() * step;
        self.apply(id, Val::Frac(v), out, host);
        out.repaint = true;
    }

    fn pick(&mut self, i: usize, out: &mut Out, host: &mut dyn Host) {
        if let Some((id, _)) = self.open.take() {
            let (opts, _) = self.drop_opts(id);
            if opts.get(i).is_some() {
                self.request(id, Val::Index(i), out, host);
            }
        }
        out.repaint = true;
    }

    fn activate(&mut self, h: Hit, out: &mut Out, m: &dyn Measure, host: &mut dyn Host) {
        out.repaint = true;
        match h {
            Hit::Nav(s) => self.show(s, host),
            Hit::Ctl(id, part) => {
                let f = self.layout(m);
                let Some(w) = f.widget(id) else { return };
                if !w.enabled {
                    return;
                }
                match &w.kind {
                    Kind::Toggle(on) => self.request(id, Val::Bool(!on), out, host),
                    Kind::Seg { sel, .. } => {
                        if part != *sel {
                            self.request(id, Val::Index(part), out, host)
                        }
                    }
                    Kind::Drop { sel, .. } => self.open = Some((id, *sel)),
                    Kind::Key { .. } => self.capture = Some(id),
                    Kind::Text { .. } => {
                        if self.edit.is_none() {
                            self.begin_edit(id);
                        }
                    }
                    Kind::Button { .. } | Kind::Link { .. } => self.press(id, out, host),
                    Kind::Code { .. } | Kind::Slider { .. } | Kind::Meter(_) | Kind::Progress(_) => {}
                }
            }
            Hit::ListItem(_) | Hit::ListOther => {}
        }
    }

    fn press(&mut self, id: Ctl, out: &mut Out, host: &mut dyn Host) {
        match id {
            Ctl::Restart => {
                if !self.data.busy {
                    host.action(HostAction::RestartSession);
                    self.restart_needed.clear();
                }
            }
            Ctl::SoundSettings => host.action(HostAction::OpenSoundSettings),
            Ctl::PreviewVoice => host.action(HostAction::PreviewVoice {
                voice: self.settings.voice.clone(),
                rate: self.settings.speech_rate,
            }),
            Ctl::WhatCanISay => host.action(HostAction::WhatCanISay),
            Ctl::RevealSettings => {
                if let Some(p) = &self.settings_path {
                    host.action(HostAction::Reveal(p.clone()));
                }
            }
            Ctl::BarReset => {
                self.settings.bar_reset = self.settings.bar_reset.wrapping_add(1);
                out.changed.push(Field::BarReset);
                self.note = Some((Ctl::BarReset, "The bar goes back to the bottom centre.".into()));
            }
            Ctl::ConfirmCancel => {
                self.confirm = None;
                self.focus = None;
            }
            Ctl::VoicePreview(i) => {
                if let Some(v) = self.voice_list().get(i as usize) {
                    host.action(HostAction::PreviewModel(v.name.clone()));
                }
            }
            Ctl::VoiceUse(i) => {
                if let Some(v) = self.voice_list().get(i as usize).map(|v| v.name.clone())
                    && self.settings.voice.as_deref() != Some(v.as_str())
                {
                    self.settings.voice = Some(v);
                    out.changed.push(Field::Voice);
                }
            }
            // Gallery and enrolment buttons: real input only reaches here (see `input`).
            Ctl::GalleryPreview(i) => {
                if let Some(r) = self.data.gallery.get(i as usize)
                    && r.state == GalleryState::Installed
                {
                    host.action(HostAction::PreviewModel(r.id.clone()));
                }
            }
            Ctl::GalleryAction(i) => {
                if let Some(r) = self.data.gallery.get_mut(i as usize) {
                    let id = r.id.clone();
                    match &r.state {
                        GalleryState::Installed => host.action(HostAction::RemoveVoice(id)),
                        GalleryState::Installing { .. } => host.action(HostAction::CancelInstall(id)),
                        GalleryState::Available | GalleryState::Failed(_) => {
                            r.state = GalleryState::Installing {
                                frac: 0.0,
                                line: "Starting".into(),
                            };
                            host.action(HostAction::InstallVoice(id));
                        }
                    }
                }
            }
            Ctl::EnrolStart => host.action(HostAction::EnrolStart),
            Ctl::EnrolCancel => host.action(HostAction::EnrolCancel),
            Ctl::EnrolDelete => host.action(HostAction::EnrolDelete),
            Ctl::WordRemove(i) if (i as usize) < self.settings.words.len() => {
                let w = self.settings.words.remove(i as usize);
                if w.auto && !self.settings.words_removed.iter().any(|r| r.eq_ignore_ascii_case(&w.word)) {
                    self.settings.words_removed.push(w.word.clone());
                }
                self.note = Some((Ctl::WordAdd, format!("Removed {}.", w.word)));
                out.changed.push(Field::Words);
            }
            _ => {}
        }
        out.repaint = true;
    }

    fn begin_edit(&mut self, id: Ctl) {
        self.edit_for = id;
        self.edit = Some(if id == Ctl::WakePhrase {
            self.settings.wake_phrase.clone()
        } else {
            String::new()
        });
        self.credits = 0;
        self.injected = false;
    }

    /// Ends wake phrase editing, keeping the text only if every key behind it was real.
    fn commit_edit(&mut self) {
        let Some(text) = self.edit.take() else { return };
        let injected = std::mem::take(&mut self.injected);
        let t = text.trim();
        if injected {
            self.note = Some((self.edit_for, "Typing that did not come from your keyboard was ignored.".into()));
            return;
        }
        if self.edit_for == Ctl::WordAdd {
            self.add_word(t);
            return;
        }
        if t.is_empty() || t == self.settings.wake_phrase {
            return;
        }
        if t.trim_matches(|c: char| !c.is_alphanumeric()).eq_ignore_ascii_case("sky") {
            self.note = Some((
                Ctl::WakePhrase,
                "\"sky\" alone wakes on ordinary speech. Try \"okay sky\" or \"sky wake up\".".into(),
            ));
            return;
        }
        self.settings.wake_phrase = t.chars().take(40).collect();
        self.deferred.push(Field::WakePhrase);
    }

    /// Spoken text for this window's text field ("type UdaySinh equals uday singh"): the focused
    /// field, or the one on the section shown. It is entered as if typed and Enter pressed.
    pub fn dictate(&mut self, text: &str) -> Out {
        let mut out = Out {
            repaint: true,
            ..Default::default()
        };
        let target = match self.focus {
            Some(Focus::Ctl(id @ (Ctl::WakePhrase | Ctl::WordAdd))) => id,
            _ => match self.section {
                Section::Words => Ctl::WordAdd,
                Section::Listening => Ctl::WakePhrase,
                _ => {
                    self.note = None;
                    return out;
                }
            },
        };
        // Spoken punctuation for the word list's "=" and ",".
        let t = text
            .trim()
            .trim_end_matches('.')
            .replace(" equals ", " = ")
            .replace(" sounds like ", " = ")
            .replace(" comma ", ", ");
        self.focus = Some(Focus::Ctl(target));
        self.edit_for = target;
        self.edit = Some(t);
        self.injected = false;
        self.commit_edit();
        out.changed.append(&mut self.deferred);
        out
    }

    /// A typed "My words" entry ("UdaySinh = uday singh, today sing"), added at the top.
    fn add_word(&mut self, t: &str) {
        if t.is_empty() {
            return;
        }
        let Some(w) = parse_word_entry(t) else {
            self.note = Some((Ctl::WordAdd, "Type a word or name, then = and how it may be heard.".into()));
            return;
        };
        let words = &mut self.settings.words;
        if let Some(i) = words.iter().position(|x| x.word.eq_ignore_ascii_case(&w.word)) {
            let mut old = words.remove(i);
            old.word = w.word.clone();
            old.auto = false;
            for s in w.sounds_like {
                if !old.sounds_like.contains(&s) {
                    old.sounds_like.push(s);
                }
            }
            old.sounds_like.truncate(6);
            words.insert(0, old);
        } else {
            words.insert(0, w.clone());
            words.truncate(MAX_WORDS);
        }
        self.settings.words_removed.retain(|r| !r.eq_ignore_ascii_case(&w.word));
        self.note = Some((Ctl::WordAdd, format!("Added {}.", w.word)));
        self.deferred.push(Field::Words);
    }

    fn key(&mut self, vk: u32, mods: u32, out: &mut Out, m: &dyn Measure, host: &mut dyn Host) {
        const TAB: u32 = 0x09;
        const ENTER: u32 = 0x0D;
        const ESC: u32 = 0x1B;
        const SPACE: u32 = 0x20;
        const PGUP: u32 = 0x21;
        const PGDN: u32 = 0x22;
        const END: u32 = 0x23;
        const HOME: u32 = 0x24;
        const LEFT: u32 = 0x25;
        const UP: u32 = 0x26;
        const RIGHT: u32 = 0x27;
        const DOWN: u32 = 0x28;
        const BACK: u32 = 0x08;
        const F4: u32 = 0x73;
        out.repaint = true;

        // Typing into the wake phrase or the code earns a credit per real character key.
        let typing_key = matches!(vk, 0x20 | 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F | 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2 | 0xE5 | 0xE7)
            && mods & (hotkey::MOD_CONTROL | hotkey::MOD_ALT | hotkey::MOD_WIN) == 0;
        if typing_key
            && self.edit.is_none()
            && let Some(Focus::Ctl(id @ (Ctl::WakePhrase | Ctl::WordAdd))) = self.focus
            && self.capture.is_none()
        {
            self.begin_edit(id);
        }
        if typing_key && (self.edit.is_some() || self.focus == Some(Focus::Ctl(Ctl::ConfirmCode))) {
            self.credits = (self.credits + 1).min(8);
        }

        // Hotkey capture takes the next real chord.
        if let Some(id) = self.capture {
            if hotkey::is_modifier(vk) {
                out.repaint = false;
                return;
            }
            self.capture = None;
            if vk == ESC {
                return;
            }
            let i = Self::hk_index(id).unwrap_or(0);
            if (vk == BACK || vk == 0x2E) && mods == 0 {
                if id == Ctl::HkTalk {
                    self.note = Some((id, "Talk needs a hotkey.".into()));
                } else {
                    self.set_hotkey(i, "none".into(), out, host);
                }
                return;
            }
            match Hotkey::from_press(vk, mods) {
                Err(e) => self.note = Some((id, e.into())),
                Ok(h) => {
                    let label = h.label();
                    let clash = (0..3).find(|j| *j != i && self.hk_value(*j) == label);
                    if let Some(j) = clash {
                        let name = ["Talk", "Type a request", "Stop"][j];
                        self.note = Some((id, format!("{label} is already used for {name}.")));
                    } else if label != self.hk_value(i) && host.hotkey_status(h) == HotkeyStatus::Taken {
                        self.note = Some((id, format!("Another program holds {label}. Pick another.")));
                    } else {
                        self.set_hotkey(i, label, out, host);
                    }
                }
            }
            return;
        }

        if let Some((id, hi)) = self.open {
            let (opts, _) = self.drop_opts(id);
            let n = opts.len().max(1);
            match vk {
                UP => self.open = Some((id, (hi + n - 1) % n)),
                DOWN => self.open = Some((id, (hi + 1) % n)),
                HOME => self.open = Some((id, 0)),
                END => self.open = Some((id, n - 1)),
                ENTER | SPACE => self.pick(hi, out, host),
                ESC | TAB => self.open = None,
                _ => out.repaint = false,
            }
            return;
        }

        let shift = mods & hotkey::MOD_SHIFT != 0;
        match vk {
            TAB => {
                self.kbd = true;
                self.move_focus(m, !shift);
                return;
            }
            ESC => {
                self.kbd = true;
                if self.confirm.is_some() {
                    self.confirm = None;
                    self.focus = None;
                } else if self.edit.is_some() {
                    self.edit = None;
                    self.injected = false;
                }
                return;
            }
            _ => {}
        }
        if self.edit.is_none() && matches!(vk, UP | DOWN | LEFT | RIGHT | HOME | END | PGUP | PGDN | SPACE | ENTER) {
            self.kbd = true;
        }
        match self.focus {
            None => {
                if matches!(vk, UP | DOWN) {
                    self.set_focus(Some(Focus::Nav));
                } else {
                    out.repaint = self.kbd;
                }
            }
            Some(Focus::Nav) => {
                let i = self.section.index();
                let n = Section::ALL.len();
                let to = match vk {
                    UP => Some((i + n - 1) % n),
                    DOWN => Some((i + 1) % n),
                    HOME => Some(0),
                    END => Some(n - 1),
                    RIGHT | ENTER => {
                        self.move_focus(m, true);
                        None
                    }
                    _ => None,
                };
                if let Some(t) = to {
                    self.show(Section::ALL[t], host);
                }
            }
            Some(Focus::Ctl(id)) => {
                let f = self.layout(m);
                let Some(w) = f.widget(id).cloned() else {
                    self.focus = None;
                    return;
                };
                match (&w.kind, vk) {
                    (Kind::Text { .. }, BACK) => {
                        if self.edit.is_none() {
                            self.begin_edit(id);
                        }
                        if let Some(e) = &mut self.edit {
                            e.pop();
                        }
                    }
                    (Kind::Text { .. }, ENTER) => {
                        if self.edit.is_some() {
                            self.commit_edit();
                        } else {
                            self.begin_edit(id);
                        }
                    }
                    (Kind::Text { .. }, _) => {}
                    (Kind::Code { .. }, BACK) => {
                        if let Some(p) = &mut self.confirm {
                            p.typed.pop();
                        }
                    }
                    (Kind::Code { .. }, _) => {}
                    (Kind::Toggle(on), SPACE | ENTER) => self.request(id, Val::Bool(!on), out, host),
                    (Kind::Seg { sel, opts, .. }, LEFT | RIGHT | HOME | END) => {
                        let n = opts.len();
                        let to = match vk {
                            LEFT => sel.saturating_sub(1),
                            RIGHT => (sel + 1).min(n - 1),
                            HOME => 0,
                            _ => n - 1,
                        };
                        if to != *sel {
                            self.request(id, Val::Index(to), out, host);
                        }
                    }
                    (Kind::Drop { sel, .. }, SPACE | ENTER | F4) => self.open = Some((id, *sel)),
                    (Kind::Drop { sel, .. }, DOWN) if mods & hotkey::MOD_ALT != 0 => self.open = Some((id, *sel)),
                    (Kind::Slider { .. }, LEFT | RIGHT | UP | DOWN | PGUP | PGDN | HOME | END) => {
                        let (min, max, step, v) = self.slider(id);
                        let big = ((max - min) / 10.0 / step).round().max(1.0) * step;
                        let nv = match vk {
                            LEFT | DOWN => v - step,
                            RIGHT | UP => v + step,
                            PGDN => v - big,
                            PGUP => v + big,
                            HOME => min,
                            _ => max,
                        };
                        self.apply(id, Val::Frac(((nv.clamp(min, max)) / step).round() * step), out, host);
                    }
                    (Kind::Key { .. }, SPACE | ENTER) => self.capture = Some(id),
                    (Kind::Button { .. } | Kind::Link { .. }, SPACE | ENTER) => self.press(id, out, host),
                    (_, UP) => self.move_focus(m, false),
                    (_, DOWN) => self.move_focus(m, true),
                    _ => out.repaint = false,
                }
            }
        }
    }

    fn set_hotkey(&mut self, i: usize, v: String, out: &mut Out, host: &mut dyn Host) {
        let (slot, field) = match i {
            0 => (&mut self.settings.hotkey_talk, Field::HotkeyTalk),
            1 => (&mut self.settings.hotkey_type, Field::HotkeyType),
            _ => (&mut self.settings.hotkey_stop, Field::HotkeyStop),
        };
        if *slot != v {
            *slot = v;
            out.changed.push(field);
        }
        self.refresh_hotkeys(host);
    }

    fn char(&mut self, c: char, out: &mut Out, host: &mut dyn Host) {
        if c.is_control() {
            return;
        }
        let typing = self.edit.is_some() || (self.confirm.is_some() && self.focus == Some(Focus::Ctl(Ctl::ConfirmCode)));
        if !typing {
            return;
        }
        // Every character needs a real key press behind it.
        if self.credits == 0 {
            self.injected = true;
            return;
        }
        self.credits -= 1;
        out.repaint = true;
        if let Some(e) = &mut self.edit {
            let max = if self.edit_for == Ctl::WordAdd { 120 } else { 40 };
            if e.chars().count() < max {
                e.push(c);
            }
            return;
        }
        if c.is_ascii_digit()
            && let Some(p) = &mut self.confirm
        {
            p.typed.push(c);
            p.note = None;
            if p.typed.len() == 3 {
                let typed = std::mem::take(&mut p.typed);
                let injected = std::mem::take(&mut self.injected);
                if injected {
                    p.note = Some("Typing that did not come from your keyboard was ignored.".into());
                    return;
                }
                self.check_code(&typed, out, host);
            }
        }
    }

    fn check_code(&mut self, digits: &str, out: &mut Out, host: &mut dyn Host) {
        let Some(p) = &mut self.confirm else { return };
        let random = &mut self.random;
        match p.code.check(digits, Instant::now(), random) {
            Verdict::Confirmed => {
                let p = self.confirm.take().expect("pending");
                self.focus = Some(Focus::Ctl(p.ctl));
                self.apply(p.ctl, p.val, out, host);
            }
            Verdict::Wrong => p.note = Some("That code does not match. Try again.".into()),
            Verdict::NewCode => p.note = Some("Too many tries or too old. Here is a new code.".into()),
        }
        out.repaint = true;
    }

    /// A code the user spoke (the pop-up's recogniser heard "confirm 4 7 2"). Only the pop-up's
    /// own voice path may call this; the agent has no route to it.
    pub fn spoken(&mut self, phrase: &str, host: &mut dyn Host) -> Out {
        let mut out = Out::default();
        if self.confirm.is_none() {
            return out;
        }
        match confirm::spoken_digits(phrase) {
            Some(d) => self.check_code(&d, &mut out, host),
            None => {
                if let Some(p) = &mut self.confirm {
                    p.note = Some("Say the three digits shown, as in \"confirm 4 7 2\".".into());
                }
                out.repaint = true;
            }
        }
        out
    }

    // ------------------------------------------------------------------ paint

    pub fn paint(&self, f: &Frame, sf: &mut Surface, fonts: &Fonts) {
        let p = self.palette;
        let (w, h) = self.size;
        sf.set_clip(None);
        sf.fill(Rect::new(0, 0, w, h), 0.0, p.surface);
        let sb = self.px(SIDEBAR);
        sf.fill(Rect::new(0, 0, sb, h), 0.0, p.surface2);

        // Section list.
        for (s, r) in &f.nav {
            let sel = *s == self.section;
            let hov = self.hover == Some(Hit::Nav(*s));
            if sel || hov {
                let c = if sel {
                    mix(p.surface2, p.text, 0.09)
                } else {
                    mix(p.surface2, p.text, 0.05)
                };
                sf.fill(*r, 6.0 * self.scale, c);
            }
            if sel {
                let bh = self.px(16.0);
                sf.fill_f(
                    r.x as f32,
                    (r.cy() - bh / 2) as f32,
                    3.0 * self.scale,
                    bh as f32,
                    1.5 * self.scale,
                    p.focus,
                    1.0,
                );
            }
            let k = if sel { FontKind::Strong } else { FontKind::Body };
            sf.text(fonts, k, r.x + self.px(14.0), r.cy() - fonts.line_h(k) / 2, s.title(), p.text);
        }
        if self.kbd
            && self.focus == Some(Focus::Nav)
            && let Some((_, r)) = f.nav.iter().find(|(s, _)| *s == self.section)
        {
            focus_ring(sf, *r, 6.0, self.scale, p.focus);
        }
        for it in &f.chrome {
            paint_item(sf, fonts, it);
        }

        // Content.
        sf.set_clip(Some(f.view));
        for it in &f.items {
            paint_item(sf, fonts, it);
        }
        for wd in &f.widgets {
            self.paint_widget(sf, fonts, wd);
        }
        if self.kbd
            && let Some(Focus::Ctl(id)) = self.focus
            && let Some(wd) = f.widget(id)
            && id != Ctl::ConfirmCode
            && !(matches!(id, Ctl::WakePhrase | Ctl::WordAdd) && self.edit.is_some())
        {
            focus_ring(sf, wd.rect, wd.kind.radius(), self.scale, p.focus);
        }
        // Scrollbar.
        if f.content_h > f.view.h {
            let track = f.view.h - self.px(16.0);
            let th = (track as f32 * f.view.h as f32 / f.content_h as f32).max(self.px(32.0) as f32);
            let max = (f.content_h - f.view.h) as f32;
            let ty = self.px(8.0) as f32 + (track as f32 - th) * (f.scroll as f32 / max);
            sf.fill_f(
                (w - self.px(8.0)) as f32,
                ty,
                4.0 * self.scale,
                th,
                2.0 * self.scale,
                mix(p.surface, p.text2, 0.6),
                1.0,
            );
        }
        sf.set_clip(None);

        // The open list goes over everything.
        if let Some((r, ih, _)) = self.list_rect(f)
            && let Some((id, hi)) = self.open
            && let Some(wd) = f.widget(id)
            && let Kind::Drop { opts, sel } = &wd.kind
        {
            let sh = mix(p.surface, 0x000000, if p.dark { 0.5 } else { 0.12 });
            sf.fill_f(
                r.x as f32,
                (r.y + self.px(2.0)) as f32,
                r.w as f32,
                r.h as f32,
                9.0 * self.scale,
                sh,
                0.5,
            );
            sf.fill(r, 8.0 * self.scale, p.control);
            sf.border(r, 8.0 * self.scale, self.scale.max(1.0), p.line_strong);
            let pad = self.px(4.0);
            for (i, o) in opts.iter().enumerate() {
                let ir = Rect::new(r.x + pad, r.y + pad + i as i32 * ih, r.w - 2 * pad, ih);
                if i == hi {
                    sf.fill(ir, 4.0 * self.scale, p.control_hover);
                }
                if i == *sel {
                    let (cx, cy, k) = (ir.x as f32 + 14.0 * self.scale, ir.cy() as f32, self.scale);
                    sf.polyline(
                        &[(cx - 4.5 * k, cy), (cx - 1.5 * k, cy + 3.0 * k), (cx + 4.5 * k, cy - 3.5 * k)],
                        1.6 * k,
                        p.focus,
                    );
                }
                let color = if o.dim { p.text2 } else { p.text };
                let tx = ir.x + self.px(32.0);
                let label = fit(fonts, FontKind::Body, &o.label, ir.r() - tx - self.px(8.0));
                sf.text(fonts, FontKind::Body, tx, ir.cy() - fonts.line_h(FontKind::Body) / 2, &label, color);
            }
        }
    }

    fn paint_widget(&self, sf: &mut Surface, fonts: &Fonts, wd: &Widget) {
        let p = self.palette;
        let k = self.scale;
        let r = wd.rect;
        let hov = matches!(self.hover, Some(Hit::Ctl(id, _)) if id == wd.id);
        let dis = |c: u32| if wd.enabled { c } else { mix(c, p.surface, 0.55) };
        let body_y = |rr: Rect| rr.cy() - fonts.line_h(FontKind::Body) / 2;
        let line = k.max(1.0);
        match &wd.kind {
            Kind::Toggle(on) => {
                let rad = r.h as f32 / 2.0;
                let (cx, cy) = (r.x as f32, r.y as f32 + rad);
                if *on {
                    let c = if hov { mix(p.focus, p.text, 0.12) } else { p.focus };
                    sf.fill(r, rad, dis(c));
                    sf.disc(r.r() as f32 - rad, cy, 5.0 * k, dis(p.on_focus));
                } else {
                    if hov {
                        sf.fill(r, rad, p.control_hover);
                    }
                    sf.border(r, rad, line, dis(p.text2));
                    sf.disc(cx + rad, cy, 5.0 * k, dis(p.text2));
                }
            }
            Kind::Seg { opts, sel, parts } => {
                sf.fill(r, 6.0 * k, p.control);
                sf.border(r, 6.0 * k, line, p.line);
                for (i, (o, pr)) in opts.iter().zip(parts).enumerate() {
                    let on = i == *sel;
                    let hv = matches!(self.hover, Some(Hit::Ctl(id, j)) if id == wd.id && j == i);
                    if on {
                        sf.fill(*pr, 4.0 * k, dis(p.focus));
                    } else if hv {
                        sf.fill(*pr, 4.0 * k, p.control_hover);
                    }
                    let kind = if on { FontKind::Strong } else { FontKind::Body };
                    let tw = fonts.width(kind, o);
                    let c = if on { p.on_focus } else { p.text };
                    sf.text(fonts, kind, pr.x + (pr.w - tw) / 2, pr.cy() - fonts.line_h(kind) / 2, o, dis(c));
                }
            }
            Kind::Drop { opts, sel } => {
                let open = matches!(self.open, Some((id, _)) if id == wd.id);
                sf.fill(r, 6.0 * k, if hov || open { p.control_hover } else { p.control });
                sf.border(r, 6.0 * k, line, if open { p.focus } else { p.line_strong });
                let label = opts.get(*sel).map(|o| o.label.as_str()).unwrap_or("");
                let tx = r.x + self.px(12.0);
                let label = fit(fonts, FontKind::Body, label, r.r() - tx - self.px(36.0));
                sf.text(fonts, FontKind::Body, tx, body_y(r), &label, dis(p.text));
                let (cx, cy) = (r.r() as f32 - 18.0 * k, r.cy() as f32);
                sf.polyline(
                    &[(cx - 4.0 * k, cy - 2.0 * k), (cx, cy + 2.0 * k), (cx + 4.0 * k, cy - 2.0 * k)],
                    1.5 * k,
                    dis(p.text2),
                );
            }
            Kind::Slider { frac } => {
                let cy = r.cy() as f32;
                let th = 4.0 * k;
                let x0 = r.x as f32 + 8.0 * k;
                let x1 = r.r() as f32 - 8.0 * k;
                let tx = x0 + (x1 - x0) * frac;
                sf.fill_f(x0, cy - th / 2.0, x1 - x0, th, th / 2.0, p.line_strong, 1.0);
                sf.fill_f(x0, cy - th / 2.0, tx - x0, th, th / 2.0, dis(p.focus), 1.0);
                let dragging = self.dragging == Some(wd.id);
                sf.disc(tx, cy, 9.0 * k, p.control);
                sf.ring(tx, cy, 8.5 * k, line, p.line_strong);
                sf.disc(tx, cy, if hov || dragging { 6.0 } else { 5.0 } * k, dis(p.focus));
            }
            Kind::Text { text, placeholder } => {
                let editing = self.edit.is_some() && self.focus == Some(Focus::Ctl(wd.id));
                sf.fill(r, 6.0 * k, if hov && !editing { p.control_hover } else { p.control });
                sf.border(r, 6.0 * k, line, p.line_strong);
                if editing {
                    sf.fill_f(
                        r.x as f32 + 1.0,
                        r.b() as f32 - 2.0 * k,
                        r.w as f32 - 2.0,
                        2.0 * k,
                        0.0,
                        p.focus,
                        1.0,
                    );
                }
                let tx = r.x + self.px(12.0);
                let (s, c) = if text.is_empty() {
                    (placeholder.as_str(), p.text2)
                } else {
                    (text.as_str(), p.text)
                };
                sf.text(fonts, FontKind::Body, tx, body_y(r), s, c);
                if editing {
                    let cx = tx + if text.is_empty() { 0 } else { fonts.width(FontKind::Body, text) } + 1;
                    let ch = fonts.line_h(FontKind::Body) - self.px(4.0);
                    sf.fill(Rect::new(cx, r.cy() - ch / 2, self.px(1.0).max(1), ch), 0.0, p.text);
                }
            }
            Kind::Key { label } => {
                let cap = self.capture == Some(wd.id);
                sf.fill(r, 6.0 * k, if hov && !cap { p.control_hover } else { p.control });
                if cap {
                    sf.border(r, 6.0 * k, 2.0 * k, p.focus);
                } else {
                    sf.border(r, 6.0 * k, line, p.line_strong);
                }
                let c = if cap { p.text2 } else { dis(p.text) };
                sf.text(fonts, FontKind::Body, r.x + self.px(12.0), body_y(r), label, c);
            }
            Kind::Button { label, primary } => {
                let (bg, fg) = if *primary && wd.enabled {
                    (if hov { mix(p.focus, p.text, 0.12) } else { p.focus }, p.on_focus)
                } else {
                    (if hov && wd.enabled { p.control_hover } else { p.control }, dis(p.text))
                };
                sf.fill(r, 6.0 * k, bg);
                if !*primary || !wd.enabled {
                    sf.border(r, 6.0 * k, line, if wd.enabled { p.line_strong } else { p.line });
                }
                let kind = if *primary { FontKind::Strong } else { FontKind::Body };
                let tw = fonts.width(kind, label);
                sf.text(fonts, kind, r.x + (r.w - tw) / 2, r.cy() - fonts.line_h(kind) / 2, label, fg);
            }
            Kind::Link { label } => {
                sf.text(fonts, FontKind::Body, r.x, body_y(r), label, p.focus);
                if hov {
                    let base = body_y(r) + fonts.line_h(FontKind::Body) - self.px(3.0);
                    sf.fill(Rect::new(r.x, base, r.w, self.px(1.0).max(1)), 0.0, p.focus);
                }
            }
            Kind::Meter(level) => {
                // 24 bars across the meter's own width, each half a step wide, on whole pixels.
                let n = 24;
                let step = (r.w as f32 + r.w as f32 / (2 * n - 1) as f32) / n as f32;
                let bw = (step / 2.0).round().max(1.0);
                let lit = level.map_or(0, |l| (l.clamp(0.0, 1.0) * n as f32).round() as i32);
                for i in 0..n {
                    let c = if i < lit { p.live } else { p.line_strong };
                    let c = if level.is_none() { mix(p.line, p.surface, 0.3) } else { c };
                    let x = (r.x as f32 + i as f32 * step).round();
                    sf.fill_f(x, r.y as f32, bw, r.h as f32, 1.0 * k, c, 1.0);
                }
            }
            Kind::Progress(frac) => {
                sf.fill(r, r.h as f32 / 2.0, p.line_strong);
                let w = (r.w as f32 * frac.clamp(0.0, 1.0)).round() as i32;
                if w > 0 {
                    sf.fill(Rect::new(r.x, r.y, w.max(r.h), r.h), r.h as f32 / 2.0, p.focus);
                }
            }
            Kind::Code { typed } => {
                let n = 3;
                let gap = self.px(8.0);
                let bw = (r.w - gap * (n - 1)) / n;
                let focused = self.focus == Some(Focus::Ctl(Ctl::ConfirmCode));
                for i in 0..n {
                    let br = Rect::new(r.x + i * (bw + gap), r.y, bw, r.h);
                    sf.fill(br, 6.0 * k, p.control);
                    let cur = focused && i as usize == typed.len();
                    if cur {
                        sf.border(br, 6.0 * k, 2.0 * k, p.focus);
                    } else {
                        sf.border(br, 6.0 * k, line, p.line_strong);
                    }
                    if let Some(ch) = typed.chars().nth(i as usize) {
                        let s = ch.to_string();
                        let tw = fonts.width(FontKind::Section, &s);
                        sf.text(
                            fonts,
                            FontKind::Section,
                            br.x + (br.w - tw) / 2,
                            br.cy() - fonts.line_h(FontKind::Section) / 2,
                            &s,
                            p.text,
                        );
                    }
                }
            }
        }
    }
}

fn field_of(id: Ctl) -> Option<Field> {
    Some(match id {
        Ctl::WakeSensitivity => Field::WakeSensitivity,
        Ctl::SpeechRate => Field::SpeechRate,
        Ctl::SoundVolume => Field::SoundVolume,
        _ => return None,
    })
}

fn focus_ring(sf: &mut Surface, r: Rect, radius: f32, k: f32, c: u32) {
    let g = (4.0 * k).round() as i32;
    let rr = r.inflate(g);
    sf.border(rr, radius * k + 4.0 * k, 2.0 * k, c);
}

fn paint_item(sf: &mut Surface, fonts: &Fonts, it: &Item) {
    match it {
        Item::Text { x, y, s, k, color } => sf.text(fonts, *k, *x, *y, s, *color),
        Item::Fill { r, radius, color } => sf.fill(*r, *radius, *color),
        Item::Border { r, radius, color } => sf.border(*r, *radius, 1.0, *color),
    }
}

/// `s` cut with an ellipsis to fit `max_w`.
pub fn fit(m: &dyn Measure, k: FontKind, s: &str, max_w: i32) -> String {
    if m.width(k, s) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut n = chars.len();
    while n > 0 {
        n -= 1;
        let t: String = chars[..n].iter().collect::<String>().trim_end().to_string() + "\u{2026}";
        if m.width(k, &t) <= max_w {
            return t;
        }
    }
    String::new()
}

/// Word wrap with real glyph widths.
pub fn wrap(m: &dyn Measure, k: FontKind, s: &str, max_w: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        let t = if cur.is_empty() {
            word.to_string()
        } else {
            format!("{cur} {word}")
        };
        if m.width(k, &t) <= max_w || cur.is_empty() {
            cur = t;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur = word.to_string();
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Layout cursor for one section's content.
struct Lay<'a> {
    m: &'a dyn Measure,
    sc: f32,
    x: i32,
    w: i32,
    y: i32,
    items: Vec<Item>,
    widgets: Vec<Widget>,
    p: Palette,
    /// The next row is the first of its group (no separator above it).
    first: bool,
}

impl Lay<'_> {
    fn px(&self, v: f32) -> i32 {
        (v * self.sc).round() as i32
    }

    fn button_w(&self, label: &str) -> i32 {
        (self.m.width(FontKind::Strong, label) + self.px(32.0)).max(self.px(72.0))
    }

    fn title(&mut self, t: &str) {
        self.items.push(Item::Text {
            x: self.x,
            y: self.y,
            s: t.into(),
            k: FontKind::Title,
            color: self.p.text,
        });
        self.y += self.m.line_h(FontKind::Title) + self.px(16.0);
        self.first = true;
    }

    fn heading(&mut self, t: &str, caption: &str) {
        self.y += self.px(28.0);
        self.items.push(Item::Text {
            x: self.x,
            y: self.y,
            s: t.into(),
            k: FontKind::Section,
            color: self.p.text,
        });
        self.y += self.m.line_h(FontKind::Section);
        if !caption.is_empty() {
            self.y += self.px(2.0);
            for s in wrap(self.m, FontKind::Caption, caption, self.w) {
                self.items.push(Item::Text {
                    x: self.x,
                    y: self.y,
                    s,
                    k: FontKind::Caption,
                    color: self.p.text2,
                });
                self.y += self.m.line_h(FontKind::Caption);
            }
        }
        self.y += self.px(4.0);
        self.first = true;
    }

    fn separator(&mut self) {
        if !self.first {
            self.items.push(Item::Fill {
                r: Rect::new(self.x, self.y, self.w, self.px(1.0).max(1)),
                radius: 0.0,
                color: self.p.line,
            });
        }
        self.first = false;
    }

    /// Label and description lines; returns their total height.
    fn text_block(&mut self, x: i32, y: i32, w: i32, label: &str, desc: &str) -> i32 {
        let mut ty = y;
        for s in wrap(self.m, FontKind::Body, label, w) {
            self.items.push(Item::Text {
                x,
                y: ty,
                s,
                k: FontKind::Body,
                color: self.p.text,
            });
            ty += self.m.line_h(FontKind::Body);
        }
        if !desc.is_empty() {
            ty += self.px(2.0);
            for s in wrap(self.m, FontKind::Caption, desc, w) {
                self.items.push(Item::Text {
                    x,
                    y: ty,
                    s,
                    k: FontKind::Caption,
                    color: self.p.text2,
                });
                ty += self.m.line_h(FontKind::Caption);
            }
        }
        ty - y
    }

    fn recolor_last_desc(&mut self, c: u32) {
        let mut seen_body = false;
        for it in self.items.iter_mut().rev() {
            if let Item::Text { k, color, .. } = it {
                match k {
                    FontKind::Caption if !seen_body => *color = c,
                    FontKind::Body => seen_body = true,
                    _ => {}
                }
                if seen_body {
                    break;
                }
            }
        }
    }

    fn text_h(&self, w: i32, label: &str, desc: &str) -> i32 {
        let mut h = wrap(self.m, FontKind::Body, label, w).len() as i32 * self.m.line_h(FontKind::Body);
        if !desc.is_empty() {
            h += self.px(2.0) + wrap(self.m, FontKind::Caption, desc, w).len() as i32 * self.m.line_h(FontKind::Caption);
        }
        h
    }

    /// Label and description on the left, control on the right, centred on each other.
    #[allow(clippy::too_many_arguments)]
    fn inline(&mut self, id: Ctl, label: &str, desc: &str, kind: Kind, size: (i32, i32), enabled: bool, side: Option<String>) {
        self.separator();
        let pad = self.px(14.0);
        let side_w = side.as_ref().map_or(0, |_| {
            self.m.width(FontKind::Body, "Off").max(self.m.width(FontKind::Body, "On")) + self.px(12.0)
        });
        let cw = size.0 + side_w;
        let tw = self.w - cw - self.px(24.0);
        let top = self.y + pad;
        let th = self.text_h(tw, label, desc);
        let rh = th.max(size.1);
        self.text_block(self.x, top + (rh - th) / 2, tw, label, desc);
        let cy = top + rh / 2;
        let rect = Rect::new(self.x + self.w - size.0, cy - size.1 / 2, size.0, size.1);
        if let Some(s) = side {
            let c = if enabled {
                self.p.text2
            } else {
                mix(self.p.text2, self.p.surface, 0.5)
            };
            self.items.push(Item::Text {
                x: rect.x - self.px(12.0) - self.m.width(FontKind::Body, &s),
                y: cy - self.m.line_h(FontKind::Body) / 2,
                s,
                k: FontKind::Body,
                color: c,
            });
        }
        self.widgets.push(Widget { id, rect, kind, enabled });
        self.y = top + rh + pad;
    }

    /// Label and description, then the control below at full width.
    fn stacked(&mut self, id: Ctl, label: &str, desc: &str, kind: Kind, size: (i32, i32), enabled: bool) {
        self.separator();
        let pad = self.px(14.0);
        let th = self.text_block(self.x, self.y + pad, self.w, label, desc);
        let top = self.y + pad + th + self.px(10.0);
        self.widgets.push(Widget {
            id,
            rect: Rect::new(self.x, top, size.0.min(self.w), size.1),
            kind,
            enabled,
        });
        self.y = top + size.1 + pad;
    }

    /// A gallery row: name, what it sounds like and costs, then Preview and Install/Remove on the
    /// right; while installing, a progress bar and line under the text.
    fn gallery_row(&mut self, i: u8, r: &GalleryRow) {
        self.separator();
        let pad = self.px(14.0);
        let h = self.px(32.0);
        let gap = self.px(8.0);
        let (action, primary) = match r.state {
            GalleryState::Installed => ("Remove", false),
            GalleryState::Installing { .. } => ("Cancel", false),
            GalleryState::Available | GalleryState::Failed(_) => ("Install", true),
        };
        let aw = self.button_w("Install").max(self.button_w("Remove")).max(self.button_w(action));
        let pw = self.button_w("Preview");
        let tw = self.w - aw - pw - gap - self.px(24.0);
        let top = self.y + pad;
        let label = match r.state {
            GalleryState::Installed => format!("{} (installed)", r.title),
            _ => r.title.clone(),
        };
        let desc = format!("{} {}", r.summary, r.cost);
        let th = self.text_h(tw, &label, &desc);
        let rh = th.max(h);
        self.text_block(self.x, top + (rh - th) / 2, tw, &label, &desc);
        let cy = top + rh / 2 - h / 2;
        let ax = self.x + self.w - aw;
        self.widgets.push(Widget {
            id: Ctl::GalleryPreview(i),
            rect: Rect::new(ax - gap - pw, cy, pw, h),
            kind: Kind::Button {
                label: "Preview".into(),
                primary: false,
            },
            enabled: r.state == GalleryState::Installed,
        });
        self.widgets.push(Widget {
            id: Ctl::GalleryAction(i),
            rect: Rect::new(ax, cy, aw, h),
            kind: Kind::Button {
                label: action.into(),
                primary,
            },
            enabled: true,
        });
        self.y = top + rh + pad;
        match &r.state {
            GalleryState::Installing { frac, line } => {
                let bh = self.px(6.0).max(2);
                self.widgets.push(Widget {
                    id: Ctl::GalleryProgress(i),
                    rect: Rect::new(self.x, self.y - self.px(4.0), tw, bh),
                    kind: Kind::Progress(*frac),
                    enabled: true,
                });
                self.y += bh + self.px(4.0);
                let c = self.p.text2;
                self.note(line, c);
            }
            GalleryState::Failed(msg) => {
                let c = self.p.attn;
                self.note(msg, c);
            }
            _ => {}
        }
    }

    /// A row with a fixed value on the right and no control.
    fn inline_text(&mut self, label: &str, desc: &str, value: &str) {
        self.separator();
        let pad = self.px(14.0);
        let vw = self.m.width(FontKind::Body, value).min(self.w / 2);
        let th = self.text_block(self.x, self.y + pad, self.w - vw - self.px(24.0), label, desc);
        let value = fit(self.m, FontKind::Body, value, self.w / 2);
        self.items.push(Item::Text {
            x: self.x + self.w - self.m.width(FontKind::Body, &value),
            y: self.y + pad,
            s: value,
            k: FontKind::Body,
            color: self.p.text2,
        });
        self.y += th + 2 * pad;
    }

    fn link_row(&mut self, id: Ctl, label: &str, desc: &str) {
        self.separator();
        let pad = self.px(14.0);
        let lw = self.m.width(FontKind::Body, label);
        let lh = self.m.line_h(FontKind::Body);
        self.widgets.push(Widget {
            id,
            rect: Rect::new(self.x, self.y + pad, lw, lh),
            kind: Kind::Link { label: label.into() },
            enabled: true,
        });
        let mut ty = self.y + pad + lh;
        if !desc.is_empty() {
            ty += self.px(2.0);
            for s in wrap(self.m, FontKind::Caption, desc, self.w) {
                self.items.push(Item::Text {
                    x: self.x,
                    y: ty,
                    s,
                    k: FontKind::Caption,
                    color: self.p.text2,
                });
                ty += self.m.line_h(FontKind::Caption);
            }
        }
        self.y = ty + pad;
    }

    fn note(&mut self, msg: &str, color: u32) {
        let y = self.y - self.px(8.0);
        let mut ty = y;
        for s in wrap(self.m, FontKind::Caption, msg, self.w) {
            self.items.push(Item::Text {
                x: self.x,
                y: ty,
                s,
                k: FontKind::Caption,
                color,
            });
            ty += self.m.line_h(FontKind::Caption);
        }
        self.y = ty + self.px(12.0);
    }

    /// The inline confirm row: question, consequence, the code, its field and Cancel.
    fn confirm(&mut self, p: &Pending, _focused: bool) {
        let pad = self.px(16.0);
        let top = self.y;
        let inner_x = self.x + pad + self.px(4.0);
        let inner_w = self.w - 2 * pad - self.px(4.0);
        let mut y = top + pad;
        let mut texts = Vec::new();
        texts.push((p.question.to_string(), FontKind::Strong, self.p.text));
        for s in wrap(self.m, FontKind::Caption, p.detail, inner_w) {
            texts.push((s, FontKind::Caption, self.p.text2));
        }
        for (s, k, c) in texts {
            self.items.push(Item::Text {
                x: inner_x,
                y,
                s,
                k,
                color: c,
            });
            y += self.m.line_h(k) + if k == FontKind::Strong { self.px(2.0) } else { 0 };
        }
        y += self.px(12.0);
        // "Type or say" and the big code, then the boxes and Cancel on the same line.
        let say = "Type or say";
        let code = p.code.spaced();
        let row_h = self.px(36.0);
        let lh = self.m.line_h(FontKind::Body);
        self.items.push(Item::Text {
            x: inner_x,
            y: y + (row_h - lh) / 2,
            s: say.into(),
            k: FontKind::Body,
            color: self.p.text,
        });
        let cx = inner_x + self.m.width(FontKind::Body, say) + self.px(10.0);
        let th = self.m.line_h(FontKind::Title);
        self.items.push(Item::Text {
            x: cx,
            y: y + (row_h - th) / 2,
            s: code.clone(),
            k: FontKind::Title,
            color: self.p.text,
        });
        let code_w = self.px(32.0) * 3 + self.px(8.0) * 2;
        let fx = cx + self.m.width(FontKind::Title, &code) + self.px(20.0);
        self.widgets.push(Widget {
            id: Ctl::ConfirmCode,
            rect: Rect::new(fx, y, code_w, row_h),
            kind: Kind::Code { typed: p.typed.clone() },
            enabled: true,
        });
        let bw = self.button_w("Cancel");
        let bx = (fx + code_w + self.px(16.0)).max(self.x + self.w - pad - bw);
        self.widgets.push(Widget {
            id: Ctl::ConfirmCancel,
            rect: Rect::new(bx, y + (row_h - self.px(32.0)) / 2, bw, self.px(32.0)),
            kind: Kind::Button {
                label: "Cancel".into(),
                primary: false,
            },
            enabled: true,
        });
        y += row_h;
        if let Some(n) = &p.note {
            y += self.px(8.0);
            for s in wrap(self.m, FontKind::Caption, n, inner_w) {
                self.items.push(Item::Text {
                    x: inner_x,
                    y,
                    s,
                    k: FontKind::Caption,
                    color: self.p.attn,
                });
                y += self.m.line_h(FontKind::Caption);
            }
        }
        let h = y + pad - top;
        let r = Rect::new(self.x, top, self.w, h);
        // Background first: insert before this row's texts.
        let first_text = self.items.len()
            - self
                .items
                .iter()
                .rev()
                .take_while(|it| matches!(it, Item::Text { y, .. } if *y >= top))
                .count();
        self.items.insert(
            first_text,
            Item::Fill {
                r,
                radius: 8.0 * self.sc,
                color: mix(self.p.surface, self.p.attn, 0.08),
            },
        );
        self.items.insert(
            first_text + 1,
            Item::Border {
                r,
                radius: 8.0 * self.sc,
                color: mix(self.p.surface, self.p.attn, 0.6),
            },
        );
        self.items.insert(
            first_text + 2,
            Item::Fill {
                r: Rect::new(self.x + self.px(1.0), top + pad, self.px(3.0), h - 2 * pad),
                radius: 1.5 * self.sc,
                color: self.p.attn,
            },
        );
        self.y = top + h + self.px(12.0);
        self.first = true;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::host::FakeHost;

    /// Fixed-width text, so layout tests do not need GDI.
    pub struct FakeMeasure;
    impl Measure for FakeMeasure {
        fn width(&self, k: FontKind, s: &str) -> i32 {
            let px = match k {
                FontKind::Caption => 12,
                FontKind::Section => 16,
                FontKind::Title => 20,
                _ => 14,
            };
            (s.chars().count() as i32 * px * 55) / 100
        }
        fn line_h(&self, k: FontKind) -> i32 {
            match k {
                FontKind::Caption => 16,
                FontKind::Section => 22,
                FontKind::Title => 27,
                _ => 19,
            }
        }
    }

    pub fn ui() -> (Ui, FakeHost) {
        let mut host = FakeHost::default();
        let mut n = 471u32;
        let mut u = Ui::new(
            Settings::default(),
            Palette::dark(),
            1.0,
            (860, 600),
            Box::new(move || {
                n += 1;
                n
            }),
        );
        u.refresh(&mut host);
        (u, host)
    }

    fn center(u: &Ui, id: Ctl) -> (i32, i32) {
        let f = u.layout(&FakeMeasure);
        let r = f.widget(id).unwrap_or_else(|| panic!("{id:?} not laid out")).rect;
        (r.x + r.w / 2, r.cy())
    }

    fn tap(u: &mut Ui, h: &mut FakeHost, id: Ctl, real: bool) -> Out {
        let pt = center(u, id);
        click(u, h, pt, real)
    }

    fn click(u: &mut Ui, h: &mut FakeHost, (x, y): (i32, i32), real: bool) -> Out {
        let mut o = u.input(Input::Down { x, y }, real, &FakeMeasure, h);
        let o2 = u.input(Input::Up { x, y }, real, &FakeMeasure, h);
        o.changed.extend(o2.changed);
        o
    }

    fn key(u: &mut Ui, h: &mut FakeHost, vk: u32) -> Out {
        u.input(Input::Key { vk, mods: 0 }, true, &FakeMeasure, h)
    }

    fn go(u: &mut Ui, h: &mut FakeHost, s: Section) {
        u.show(s, h);
    }

    #[test]
    fn every_section_lays_out_without_overlap() {
        let (mut u, mut h) = ui();
        for s in Section::ALL {
            go(&mut u, &mut h, s);
            let f = u.layout(&FakeMeasure);
            for (i, a) in f.widgets.iter().enumerate() {
                assert!(a.rect.x >= f.view.x && a.rect.r() <= 860, "{s:?} {a:?}");
                for b in &f.widgets[i + 1..] {
                    assert!(a.rect.intersect(&b.rect).is_empty(), "{s:?}: {:?} overlaps {:?}", a.id, b.id);
                }
            }
        }
    }

    #[test]
    fn real_click_on_a_toggle_changes_it() {
        let (mut u, mut h) = ui();
        go(&mut u, &mut h, Section::Voice);
        let o = tap(&mut u, &mut h, Ctl::ReadBack, true);
        assert!(u.settings.read_back);
        assert_eq!(o.changed, vec![Field::ReadBack]);
    }

    #[test]
    fn injected_clicks_and_keys_do_nothing() {
        let (mut u, mut h) = ui();
        go(&mut u, &mut h, Section::Voice);
        let before = u.settings.clone();
        let o = tap(&mut u, &mut h, Ctl::ReadBack, false);
        assert!(o.changed.is_empty() && u.settings == before);
        // Real down, injected up: still nothing.
        let (x, y) = center(&u, Ctl::ReadBack);
        u.input(Input::Down { x, y }, true, &FakeMeasure, &mut h);
        u.input(Input::Up { x, y }, false, &FakeMeasure, &mut h);
        assert_eq!(u.settings, before);
        // Injected keys neither move focus nor toggle.
        for vk in [0x09, 0x20, 0x0D, 0x27] {
            u.input(Input::Key { vk, mods: 0 }, false, &FakeMeasure, &mut h);
        }
        assert_eq!(u.settings, before);
        assert!(!u.kbd);
    }

    fn part(u: &Ui, id: Ctl, i: usize) -> (i32, i32) {
        let f = u.layout(&FakeMeasure);
        let Kind::Seg { parts, .. } = &f.widget(id).unwrap().kind else {
            panic!()
        };
        (parts[i].x + 4, parts[i].cy())
    }

    #[test]
    fn press_and_release_must_be_on_the_same_control() {
        let (mut u, mut h) = ui();
        go(&mut u, &mut h, Section::Voice);
        let (x, y) = center(&u, Ctl::ReadBack);
        let (x2, y2) = center(&u, Ctl::Sounds);
        let sounds = u.settings.sounds;
        u.input(Input::Down { x, y }, true, &FakeMeasure, &mut h);
        u.input(Input::Up { x: x2, y: y2 }, true, &FakeMeasure, &mut h);
        // Neither toggle changed.
        assert!(!u.settings.read_back && u.settings.sounds == sounds);
    }

    #[test]
    fn hit_testing_finds_nav_segments_and_nothing_in_gaps() {
        let (mut u, mut h) = ui();
        go(&mut u, &mut h, Section::Listening);
        let f = u.layout(&FakeMeasure);
        let (_, r) = f.nav[4];
        assert_eq!(u.hit(&f, r.x + 5, r.cy()), Some(Hit::Nav(Section::Safety)));
        let w = f.widget(Ctl::ListenMode).unwrap();
        let Kind::Seg { parts, .. } = &w.kind else { panic!() };
        assert_eq!(u.hit(&f, parts[1].x + 3, parts[1].cy()), Some(Hit::Ctl(Ctl::ListenMode, 1)));
        assert_eq!(u.hit(&f, parts[2].r() - 3, parts[2].cy()), Some(Hit::Ctl(Ctl::ListenMode, 2)));
        assert_eq!(u.hit(&f, f.view.x + 2, 2), None);
        // Small toggles get a 28 px tall target.
        let t = f.widget(Ctl::AddressWordOnly).unwrap().rect;
        assert_eq!(u.hit(&f, t.x + 2, t.y - 3), Some(Hit::Ctl(Ctl::AddressWordOnly, 0)));
        // Clicking a segment sets the mode.
        click(&mut u, &mut h, (parts[1].x + 3, parts[1].cy()), true);
        assert_eq!(u.settings.listen_mode, ListenMode::Wake);
    }

    #[test]
    fn keyboard_walks_sections_and_controls() {
        let (mut u, mut h) = ui();
        key(&mut u, &mut h, 0x09);
        assert_eq!(u.focus, Some(Focus::Nav));
        assert!(u.kbd);
        key(&mut u, &mut h, 0x28);
        assert_eq!(u.section, Section::Listening);
        key(&mut u, &mut h, 0x23);
        assert_eq!(u.section, Section::About);
        key(&mut u, &mut h, 0x24);
        key(&mut u, &mut h, 0x28);
        key(&mut u, &mut h, 0x28);
        assert_eq!(u.section, Section::Voice);
        // Tab into the page: the replies segmented control.
        key(&mut u, &mut h, 0x09);
        assert_eq!(u.focus, Some(Focus::Ctl(Ctl::Replies)));
        key(&mut u, &mut h, 0x27);
        assert_eq!(u.settings.replies, Replies::Brief);
        key(&mut u, &mut h, 0x24);
        assert_eq!(u.settings.replies, Replies::Off);
        // Shift+Tab goes back to the section list.
        u.input(
            Input::Key {
                vk: 0x09,
                mods: hotkey::MOD_SHIFT,
            },
            true,
            &FakeMeasure,
            &mut h,
        );
        assert_eq!(u.focus, Some(Focus::Nav));
        // Past the rate, the toggles and the volume: the voice picker's filter. Arrows change
        // it and no setting.
        for _ in 0..7 {
            key(&mut u, &mut h, 0x09);
        }
        assert_eq!(u.focus, Some(Focus::Ctl(Ctl::VoiceFilter)));
        let before = u.settings.clone();
        key(&mut u, &mut h, 0x27);
        assert_eq!(u.voice_filter, 1);
        assert_eq!(u.settings, before);
        // Tab on to the first voice's Preview, then its Use: Enter picks that voice.
        key(&mut u, &mut h, 0x09);
        assert_eq!(u.focus, Some(Focus::Ctl(Ctl::VoicePreview(0))));
        key(&mut u, &mut h, 0x0D);
        assert!(matches!(h.actions.last(), Some(HostAction::PreviewModel(n)) if n == "Microsoft Neerja Online (Natural)"));
        key(&mut u, &mut h, 0x09);
        key(&mut u, &mut h, 0x0D);
        assert_eq!(u.settings.voice.as_deref(), Some("Microsoft Neerja Online (Natural)"));
    }

    #[test]
    fn sliders_step_with_arrows_and_follow_drags() {
        let (mut u, mut h) = ui();
        go(&mut u, &mut h, Section::Voice);
        u.focus = Some(Focus::Ctl(Ctl::SpeechRate));
        let o = key(&mut u, &mut h, 0x27);
        assert_eq!(u.settings.speech_rate, 1.1);
        assert_eq!(o.changed, vec![Field::SpeechRate]);
        key(&mut u, &mut h, 0x23);
        assert_eq!(u.settings.speech_rate, 2.0);
        let f = u.layout(&FakeMeasure);
        let r = f.widget(Ctl::SpeechRate).unwrap().rect;
        let o = u.input(Input::Down { x: r.x, y: r.cy() }, true, &FakeMeasure, &mut h);
        assert_eq!(u.settings.speech_rate, 0.5);
        assert!(o.changed.is_empty());
        u.input(Input::Move { x: r.r(), y: r.cy() }, true, &FakeMeasure, &mut h);
        // An injected move does not drag.
        u.input(Input::Move { x: r.x, y: r.cy() }, false, &FakeMeasure, &mut h);
        assert_eq!(u.settings.speech_rate, 2.0);
        let o = u.input(Input::Up { x: r.r(), y: r.cy() }, true, &FakeMeasure, &mut h);
        assert_eq!(o.changed, vec![Field::SpeechRate]);
    }

    /// The owner's decision: every option is a plain toggle with no code, applied on a real
    /// click; an injected click changes nothing.
    #[test]
    fn options_are_plain_toggles() {
        let (mut u, mut h) = ui();
        go(&mut u, &mut h, Section::Safety);
        assert!(u.settings.drag);
        let o = tap(&mut u, &mut h, Ctl::Drag, false);
        assert!(u.settings.drag && o.changed.is_empty());
        let o = tap(&mut u, &mut h, Ctl::Drag, true);
        assert!(!u.settings.drag && u.confirm.is_none());
        assert_eq!(o.changed, vec![Field::Drag]);
        let o = tap(&mut u, &mut h, Ctl::Drag, true);
        assert!(u.settings.drag && u.confirm.is_none());
        assert_eq!(o.changed, vec![Field::Drag]);
        tap(&mut u, &mut h, Ctl::Images, true);
        assert!(!u.settings.images && u.confirm.is_none());
    }

    /// The owner's decision: the approvals level changes on one real click, both ways, with no
    /// code; an injected click changes nothing.
    #[test]
    fn approvals_level_changes_on_a_real_click() {
        let (mut u, mut h) = ui();
        go(&mut u, &mut h, Section::Safety);
        u.settings.approvals = Approvals::Ask;
        let pt = part(&u, Ctl::Approvals, 2);
        click(&mut u, &mut h, pt, false);
        assert_eq!(u.settings.approvals, Approvals::Ask);
        let pt = part(&u, Ctl::Approvals, 2);
        let o = click(&mut u, &mut h, pt, true);
        assert_eq!(u.settings.approvals, Approvals::Bypass);
        assert_eq!(o.changed, vec![Field::Approvals]);
        assert!(u.confirm.is_none());
        let pt = part(&u, Ctl::Approvals, 0);
        click(&mut u, &mut h, pt, true);
        assert_eq!(u.settings.approvals, Approvals::Strict);
        let pt = part(&u, Ctl::Approvals, 1);
        click(&mut u, &mut h, pt, true);
        assert_eq!(u.settings.approvals, Approvals::Ask);
    }

    #[test]
    fn hotkey_capture_takes_real_chords_and_checks_conflicts() {
        let (mut u, mut h) = ui();
        go(&mut u, &mut h, Section::Hotkeys);
        tap(&mut u, &mut h, Ctl::HkStop, true);
        assert_eq!(u.capture, Some(Ctl::HkStop));
        // Injected chord is ignored, capture stays.
        u.input(Input::Key { vk: 0x51, mods: 3 }, false, &FakeMeasure, &mut h);
        assert_eq!(u.capture, Some(Ctl::HkStop));
        // A modifier alone waits.
        u.input(Input::Key { vk: 0x11, mods: 2 }, true, &FakeMeasure, &mut h);
        assert_eq!(u.capture, Some(Ctl::HkStop));
        let o = u.input(Input::Key { vk: 0x51, mods: 3 }, true, &FakeMeasure, &mut h);
        assert_eq!(u.settings.hotkey_stop, "Ctrl+Alt+Q");
        assert_eq!(o.changed, vec![Field::HotkeyStop]);
        // Same chord as Talk is refused.
        tap(&mut u, &mut h, Ctl::HkStop, true);
        u.input(Input::Key { vk: 0x20, mods: 3 }, true, &FakeMeasure, &mut h);
        assert_eq!(u.settings.hotkey_stop, "Ctrl+Alt+Q");
        assert!(u.note.as_ref().unwrap().1.contains("Talk"));
        // Taken by another program is refused.
        tap(&mut u, &mut h, Ctl::HkStop, true);
        h.taken.push(Hotkey::parse("Ctrl+Alt+W").unwrap());
        u.input(Input::Key { vk: 0x57, mods: 3 }, true, &FakeMeasure, &mut h);
        assert_eq!(u.settings.hotkey_stop, "Ctrl+Alt+Q");
        // Backspace clears it; Talk cannot be cleared.
        tap(&mut u, &mut h, Ctl::HkStop, true);
        u.input(Input::Key { vk: 0x08, mods: 0 }, true, &FakeMeasure, &mut h);
        assert_eq!(u.settings.hotkey_stop, "none");
        tap(&mut u, &mut h, Ctl::HkTalk, true);
        u.input(Input::Key { vk: 0x08, mods: 0 }, true, &FakeMeasure, &mut h);
        assert_eq!(u.settings.hotkey_talk, "Ctrl+Alt+Space");
    }

    #[test]
    fn wake_phrase_typing_needs_real_keys() {
        let (mut u, mut h) = ui();
        go(&mut u, &mut h, Section::Listening);
        tap(&mut u, &mut h, Ctl::WakePhrase, true);
        assert!(u.edit.is_some());
        for _ in 0.."okay sky".len() {
            key(&mut u, &mut h, 0x08);
        }
        for c in "Hey sky".chars() {
            let vk = if c == ' ' { 0x20 } else { c.to_ascii_uppercase() as u32 };
            key(&mut u, &mut h, vk);
            u.input(Input::Char(c), true, &FakeMeasure, &mut h);
        }
        let o = key(&mut u, &mut h, 0x0D);
        assert_eq!(u.settings.wake_phrase, "Hey sky");
        assert_eq!(o.changed, vec![Field::WakePhrase]);
        // A posted character spoils the edit.
        key(&mut u, &mut h, 0x0D);
        assert!(u.edit.is_some());
        u.input(Input::Char('x'), true, &FakeMeasure, &mut h);
        u.input(Input::Key { vk: 0x41, mods: 0 }, false, &FakeMeasure, &mut h);
        key(&mut u, &mut h, 0x41);
        u.input(Input::Char('a'), true, &FakeMeasure, &mut h);
        let o = key(&mut u, &mut h, 0x0D);
        assert!(o.changed.is_empty());
        assert_eq!(u.settings.wake_phrase, "Hey sky");
    }

    #[test]
    fn my_words_are_added_with_real_keys_and_removed() {
        let (mut u, mut h) = ui();
        u.settings.words.push(Word {
            word: "skyclimb".into(),
            sounds_like: vec![],
            auto: true,
        });
        go(&mut u, &mut h, Section::Words);
        tap(&mut u, &mut h, Ctl::WordAdd, true);
        assert_eq!(u.edit.as_deref(), Some(""));
        for c in "UdaySinh = uday singh".chars() {
            let vk = match c {
                ' ' => 0x20,
                '=' => 0xBB,
                c => c.to_ascii_uppercase() as u32,
            };
            key(&mut u, &mut h, vk);
            u.input(Input::Char(c), true, &FakeMeasure, &mut h);
        }
        let o = key(&mut u, &mut h, 0x0D);
        assert_eq!(o.changed, vec![Field::Words]);
        assert_eq!(u.settings.words[0].word, "UdaySinh");
        assert_eq!(u.settings.words[0].sounds_like, vec!["uday singh"]);
        // The wake phrase is untouched by this edit.
        assert_eq!(u.settings.wake_phrase, "okay sky");
        // Removing a word from this computer keeps it from coming back.
        let o = tap(&mut u, &mut h, Ctl::WordRemove(1), true);
        assert_eq!(o.changed, vec![Field::Words]);
        assert_eq!(u.settings.words.len(), 1);
        assert_eq!(u.settings.words_removed, vec!["skyclimb"]);
        // Injected clicks remove nothing.
        tap(&mut u, &mut h, Ctl::WordRemove(0), false);
        assert_eq!(u.settings.words.len(), 1);
    }

    #[test]
    fn dropdown_by_mouse_and_mic_choice() {
        let (mut u, mut h) = ui();
        assert_eq!(u.section, Section::Microphone);
        tap(&mut u, &mut h, Ctl::MicDevice, true);
        let f = u.layout(&FakeMeasure);
        let (r, ih, n) = u.list_rect(&f).unwrap();
        assert_eq!(n, 4);
        let (x, y) = (r.x + 20, r.y + 4 + ih + ih / 2);
        click(&mut u, &mut h, (x, y), true);
        assert!(matches!(&u.settings.mic, MicChoice::Device { name, .. } if name.starts_with("Microphone Array")));
        assert_eq!(h.metering, Some(u.settings.mic.clone()));
        // A remembered device that is gone is listed, dimmed.
        h.mics.retain(|m| m.is_default);
        u.settings.mic = MicChoice::Device {
            id: "{gone}".into(),
            name: "Studio Mic".into(),
        };
        u.refresh(&mut h);
        let (opts, sel) = u.drop_opts(Ctl::MicDevice);
        assert_eq!(opts[sel].label, "Studio Mic (not connected)");
        assert!(opts[sel].dim);
    }

    #[test]
    fn restart_banner_and_scrolling() {
        let (mut u, mut h) = ui();
        go(&mut u, &mut h, Section::Agent);
        tap(&mut u, &mut h, Ctl::Perceive, true);
        assert!(u.restart_needed.is_empty(), "reading the screen first applies at once");
        go(&mut u, &mut h, Section::Safety);
        tap(&mut u, &mut h, Ctl::UnpairedControl, true);
        assert!(u.restart_needed.contains(&Field::UnpairedControl));
        let f = u.layout(&FakeMeasure);
        assert!(f.widget(Ctl::Restart).is_some_and(|w| w.enabled));
        tap(&mut u, &mut h, Ctl::Restart, true);
        assert_eq!(h.actions, vec![HostAction::RestartSession]);
        assert!(u.restart_needed.is_empty());
        // Small window: the page scrolls and Tab brings the focused control into view.
        u.size = (700, 360);
        go(&mut u, &mut h, Section::Safety);
        let f = u.layout(&FakeMeasure);
        assert!(f.content_h > f.view.h);
        u.focus = Some(Focus::Ctl(Ctl::AuditNames));
        u.ensure_visible(&FakeMeasure);
        let f = u.layout(&FakeMeasure);
        let r = f.widget(Ctl::AuditNames).unwrap().rect;
        assert!(r.y >= f.view.y && r.b() <= f.view.b());
        u.input(Input::Wheel { delta: 120 * 50 }, true, &FakeMeasure, &mut h);
        assert_eq!(u.layout(&FakeMeasure).scroll, 0);
    }
}
