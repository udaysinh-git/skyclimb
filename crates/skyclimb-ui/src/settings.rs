//! The user's settings: a typed struct, stored as JSON in
//! `%LOCALAPPDATA%\skyclimb\voice\settings.json`.
//!
//! - Versioned. Older files are migrated on load; a newer file keeps its version number.
//! - Fields this build does not know are kept and written back unchanged.
//! - A field with a bad value falls back to its default; the rest of the file still loads.
//! - Writes go to a temporary file first and then replace the old one.
//! - The approvals level is kept as chosen, bypass included (the owner's decision).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The format written by this build.
pub const VERSION: u32 = 5;

macro_rules! str_enum {
    ($(#[$m:meta])* $name:ident { $($var:ident = $s:literal),+ $(,)? } default $def:ident) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name { $(#[serde(rename = $s)] $var),+ }
        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$var),+];
            /// The value as written in settings.json and on command lines.
            pub fn as_str(self) -> &'static str { match self { $($name::$var => $s),+ } }
            pub fn parse(s: &str) -> Option<$name> {
                match s.trim().to_ascii_lowercase().as_str() { $($s => Some($name::$var),)+ _ => None }
            }
            pub fn index(self) -> usize { $name::ALL.iter().position(|x| *x == self).unwrap_or(0) }
        }
        impl Default for $name { fn default() -> $name { $name::$def } }
    };
}

str_enum!(
    /// How the microphone is used while skyclimb runs.
    ListenMode { Always = "always", Wake = "wake", Hold = "hold" } default Always
);
str_enum!(
    /// Spoken replies (`--speak`).
    Replies { Off = "off", Brief = "brief", Full = "full" } default Off
);
str_enum!(
    /// Where speech is recognised (`--stt`).
    Stt { Local = "local", Elevenlabs = "elevenlabs" } default Local
);
str_enum!(
    /// The local recogniser (`--speech-model`).
    SpeechModel { Parakeet = "parakeet", Kroko = "kroko" } default Parakeet
);
str_enum!(
    /// Act or guide at session start (`--mode`).
    AgentMode { Act = "act", Guide = "guide" } default Act
);
str_enum!(
    /// Approvals mode (`--approvals`), strictest first.
    Approvals { Strict = "strict", Ask = "ask", Bypass = "bypass" } default Ask
);
str_enum!(
    /// The agent's pointer (`--pointer`).
    Pointer { Off = "off", Instant = "instant", Fast = "fast", Balanced = "balanced", Deliberate = "deliberate" } default Fast
);
str_enum!(
    /// Listening state at launch.
    StartIn { Listening = "listening", Asleep = "asleep", MicOff = "mic-off" } default Listening
);

impl Approvals {
    /// How loose the mode is: higher asks less.
    pub fn looseness(self) -> u8 {
        match self {
            Approvals::Strict => 0,
            Approvals::Ask => 1,
            Approvals::Bypass => 2,
        }
    }
}

/// The chosen microphone: the Windows default, or one device by its endpoint id.
/// In JSON: `"default"` or `{"id": "<endpoint id>", "name": "<display name>"}`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MicChoice {
    #[default]
    Default,
    Device {
        id: String,
        name: String,
    },
}

#[derive(Serialize, Deserialize)]
struct MicDevice {
    id: String,
    name: String,
}

impl Serialize for MicChoice {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            MicChoice::Default => s.serialize_str("default"),
            MicChoice::Device { id, name } => MicDevice {
                id: id.clone(),
                name: name.clone(),
            }
            .serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for MicChoice {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<MicChoice, D::Error> {
        match Value::deserialize(d)? {
            Value::String(s) if s == "default" => Ok(MicChoice::Default),
            v @ Value::Object(_) => {
                let m: MicDevice = serde_json::from_value(v).map_err(serde::de::Error::custom)?;
                Ok(MicChoice::Device { id: m.id, name: m.name })
            }
            _ => Err(serde::de::Error::custom("mic: \"default\" or {id, name}")),
        }
    }
}

/// One entry of "My words": how it is written, and what the recogniser tends to make of it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Word {
    pub word: String,
    /// Spoken or misheard forms ("uday singh", "today sing").
    pub sounds_like: Vec<String>,
    /// Added from this computer (user name, apps, project folders), not typed by the user.
    pub auto: bool,
}

/// Most words kept; the list goes to the model with every session.
pub const MAX_WORDS: usize = 300;

/// A typed entry: "UdaySinh" or "UdaySinh = uday singh, today sing".
pub fn parse_word_entry(s: &str) -> Option<Word> {
    let (w, rest) = match s.split_once('=') {
        Some((w, r)) => (w, r),
        None => (s, ""),
    };
    let word: String = w.split_whitespace().collect::<Vec<_>>().join(" ");
    if word.is_empty() || word.chars().count() > 40 || !word.chars().any(char::is_alphanumeric) {
        return None;
    }
    let sounds_like = rest
        .split([',', ';'])
        .map(|v| v.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase())
        .filter(|v| !v.is_empty() && v.chars().count() <= 40)
        .take(6)
        .collect();
    Some(Word {
        word,
        sounds_like,
        auto: false,
    })
}

/// Everything the settings window can change. Field names are the JSON keys.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,

    // Microphone and listening.
    pub mic: MicChoice,
    pub listen_mode: ListenMode,
    pub wake_phrase: String,
    /// 0 to 1; maps to the keyword spotter threshold.
    pub wake_sensitivity: f32,
    /// Minutes of quiet before Listening goes to Asleep; 0 is never.
    pub auto_sleep_min: u32,
    pub address_word_only: bool,
    pub careful_with_media: bool,
    /// A bare spoken "yes" or "resume" counts when the voice is the enrolled user's. Off until a
    /// voice is enrolled; until then a spoken yes always needs the code on the card.
    pub recognise_voice: bool,

    // Voice.
    pub replies: Replies,
    /// A voice name from the speech engine's list; None is the Windows default.
    pub voice: Option<String>,
    /// 0.5 to 2.
    pub speech_rate: f32,
    pub read_back: bool,
    pub eyes_free: bool,
    pub sounds: bool,
    /// 0 to 100.
    pub sound_volume: u32,

    // Agent.
    pub stt: Stt,
    pub speech_model: SpeechModel,
    pub claude_model: String,
    pub mode: AgentMode,
    pub perceive: bool,
    /// Seconds without listening before the speech model is freed; 0 is never.
    pub unload_after_secs: u32,
    pub queue_file: bool,
    /// Tasks that may run at once, each in its own Claude Code session (1 runs one at a time).
    pub parallel_tasks: u32,
    /// The model for a task started while another runs (same for the main model).
    pub quick_model: String,
    /// Which model takes a task: "auto" sends short tasks that name the control to the quick model
    /// and keeps the main model for the rest; "main" always uses the main model.
    pub model_route: String,
    /// The live screen store in the engine: each spoken request carries what is on screen and what
    /// the last action changed, so the model need not look first. Off: nothing is captured.
    pub screen_reading: bool,
    /// Apps (exe names) the screen store never reads, on top of its defaults (password managers,
    /// credential prompts, UAC, the lock screen).
    pub screen_exclude: Vec<String>,

    // Safety (engine flags).
    pub approvals: Approvals,
    pub drag: bool,
    pub images: bool,
    pub paste_typing: bool,
    pub notes: bool,
    pub unpaired_control: bool,
    pub audit_names: bool,
    pub pointer: Pointer,
    pub pointer_in_capture: bool,

    // Hotkeys: "Ctrl+Alt+Space" style, or "none".
    pub hotkeys_on: bool,
    pub hotkey_talk: String,
    pub hotkey_type: String,
    pub hotkey_stop: String,

    // Bar.
    pub bar_follow_cursor: bool,
    pub bar_hide_fullscreen: bool,
    pub bar_hover_expand: bool,
    pub bar_show_transcript: bool,
    /// Bumped by "Reset position"; the pop-up forgets its saved place when it changes.
    pub bar_reset: u32,

    // Startup.
    pub start_with_windows: bool,
    pub start_in: StartIn,
    pub show_bar_at_start: bool,

    // My words: names and terms the recogniser gets wrong, corrected after recognition and
    // given to the model as context.
    pub words: Vec<Word>,
    /// Words added from this computer that the user removed: never added again.
    pub words_removed: Vec<String>,
    /// Bias the recogniser to the list (beam search with hot words). Off: greedy decoding and
    /// the correction pass did better in the measurements.
    pub hotwords: bool,

    /// Keys this build does not know, kept as they were.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            version: VERSION,
            mic: MicChoice::Default,
            listen_mode: ListenMode::Always,
            wake_phrase: "okay sky".into(),
            wake_sensitivity: 0.5,
            auto_sleep_min: 0,
            address_word_only: false,
            // Off until the other-audio detector is proven on real sessions; approvals keep
            // their spoken code either way.
            careful_with_media: false,
            recognise_voice: false,
            // Show, do not talk (the owner's decision): replies are written on screen.
            replies: Replies::Off,
            voice: None,
            speech_rate: 1.0,
            read_back: false,
            eyes_free: false,
            sounds: false,
            sound_volume: 60,
            stt: Stt::Local,
            speech_model: SpeechModel::Parakeet,
            claude_model: "opus".into(),
            mode: AgentMode::Act,
            perceive: true,
            unload_after_secs: 120,
            queue_file: false,
            // Off until it has been tried live: one task at a time, the proven path.
            parallel_tasks: 1,
            quick_model: "sonnet".into(),
            model_route: "auto".into(),
            screen_reading: true,
            screen_exclude: Vec::new(),
            // The owner's decision: everything on, bypass included; each is a plain toggle.
            approvals: Approvals::Bypass,
            drag: true,
            images: true,
            paste_typing: true,
            notes: true,
            unpaired_control: false,
            audit_names: false,
            pointer: Pointer::Fast,
            pointer_in_capture: false,
            hotkeys_on: true,
            hotkey_talk: "Ctrl+Alt+Space".into(),
            hotkey_type: "Ctrl+Alt+T".into(),
            hotkey_stop: "Ctrl+Alt+Backspace".into(),
            bar_follow_cursor: true,
            bar_hide_fullscreen: true,
            bar_hover_expand: true,
            bar_show_transcript: true,
            bar_reset: 0,
            start_with_windows: false,
            start_in: StartIn::Listening,
            show_bar_at_start: true,
            words: Vec::new(),
            words_removed: Vec::new(),
            hotwords: false,
            extra: Map::new(),
        }
    }
}

/// One setting, for change notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Field {
    Mic,
    ListenMode,
    WakePhrase,
    WakeSensitivity,
    AutoSleep,
    AddressWordOnly,
    CarefulWithMedia,
    RecogniseVoice,
    Replies,
    Voice,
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
    UnloadAfter,
    QueueFile,
    ParallelTasks,
    QuickModel,
    ModelRoute,
    ScreenReading,
    ScreenExclude,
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
    HotkeyTalk,
    HotkeyType,
    HotkeyStop,
    BarFollowCursor,
    BarHideFullscreen,
    BarHoverExpand,
    BarShowTranscript,
    BarReset,
    StartWithWindows,
    StartIn,
    ShowBarAtStart,
    Words,
    Hotwords,
}

impl Field {
    /// The change reaches the running session only when it restarts (Claude Code and the
    /// engine are started with these as command-line flags). Drag, window pictures, paste
    /// typing, app notes, the task file and audit names go to the running engine at once.
    pub fn needs_restart(self) -> bool {
        use Field::*;
        matches!(
            self,
            Stt | SpeechModel
                | ClaudeModel
                | Mode
                | UnpairedControl
                | Pointer
                | PointerInCapture
                | Hotwords
                | ScreenReading
                | ScreenExclude
        )
    }

    /// The JSON key.
    pub fn key(self) -> &'static str {
        use Field::*;
        match self {
            Mic => "mic",
            ListenMode => "listen_mode",
            WakePhrase => "wake_phrase",
            WakeSensitivity => "wake_sensitivity",
            AutoSleep => "auto_sleep_min",
            AddressWordOnly => "address_word_only",
            CarefulWithMedia => "careful_with_media",
            RecogniseVoice => "recognise_voice",
            Replies => "replies",
            Voice => "voice",
            SpeechRate => "speech_rate",
            ReadBack => "read_back",
            EyesFree => "eyes_free",
            Sounds => "sounds",
            SoundVolume => "sound_volume",
            Stt => "stt",
            SpeechModel => "speech_model",
            ClaudeModel => "claude_model",
            Mode => "mode",
            Perceive => "perceive",
            UnloadAfter => "unload_after_secs",
            QueueFile => "queue_file",
            ParallelTasks => "parallel_tasks",
            QuickModel => "quick_model",
            ModelRoute => "model_route",
            ScreenReading => "screen_reading",
            ScreenExclude => "screen_exclude",
            Approvals => "approvals",
            Drag => "drag",
            Images => "images",
            PasteTyping => "paste_typing",
            Notes => "notes",
            UnpairedControl => "unpaired_control",
            AuditNames => "audit_names",
            Pointer => "pointer",
            PointerInCapture => "pointer_in_capture",
            HotkeysOn => "hotkeys_on",
            HotkeyTalk => "hotkey_talk",
            HotkeyType => "hotkey_type",
            HotkeyStop => "hotkey_stop",
            BarFollowCursor => "bar_follow_cursor",
            BarHideFullscreen => "bar_hide_fullscreen",
            BarHoverExpand => "bar_hover_expand",
            BarShowTranscript => "bar_show_transcript",
            BarReset => "bar_reset",
            StartWithWindows => "start_with_windows",
            StartIn => "start_in",
            ShowBarAtStart => "show_bar_at_start",
            Words => "words",
            Hotwords => "hotwords",
        }
    }
}

/// What happened while loading.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadReport {
    /// The file did not exist; defaults are in use.
    pub missing: bool,
    /// The file was not JSON; it was kept as `settings.bad.json` and defaults are in use.
    pub unreadable: bool,
    /// Keys whose values were wrong and were replaced by defaults.
    pub reset: Vec<String>,
    /// The version the file had before migration.
    pub from_version: u32,
}

/// `%LOCALAPPDATA%\skyclimb\voice\settings.json`.
/// A voice profile exists (`skyclimb-voiceid`'s `voiceid\profile.json` next to the settings).
pub fn voice_enrolled() -> bool {
    default_path().with_file_name("voiceid").join("profile.json").is_file()
}

pub fn default_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("skyclimb").join("voice").join("settings.json")
}

impl Settings {
    /// Reads `path`. Never fails: problems are reported and defaults fill the gaps.
    pub fn load(path: &Path) -> (Settings, LoadReport) {
        let mut report = LoadReport::default();
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) => {
                report.missing = true;
                report.from_version = VERSION;
                return (Settings::default(), report);
            }
        };
        let s = match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => Settings::from_map(map, &mut report),
            _ => {
                report.unreadable = true;
                let _ = std::fs::rename(path, path.with_file_name("settings.bad.json"));
                Settings::default()
            }
        };
        (s, report)
    }

    /// Parses JSON text (for tests and hosts that keep settings elsewhere).
    pub fn from_json(text: &str) -> Result<(Settings, LoadReport), String> {
        match serde_json::from_str::<Value>(text).map_err(|e| e.to_string())? {
            Value::Object(map) => {
                let mut report = LoadReport::default();
                let s = Settings::from_map(map, &mut report);
                Ok((s, report))
            }
            _ => Err("settings must be a JSON object".into()),
        }
    }

    fn from_map(mut map: Map<String, Value>, report: &mut LoadReport) -> Settings {
        let from = map.get("version").and_then(Value::as_u64).unwrap_or(1) as u32;
        report.from_version = from;
        if from < 2 {
            migrate_v1(&mut map);
        }
        if from < 3 {
            migrate_v2(&mut map);
        }
        if from < 4 {
            // Version 4: replies are shown on screen, not spoken (`"talk to me`" turns speech on).
            map.insert("replies".into(), Value::String("off".into()));
        }
        if from < 5 {
            // Version 5: no task sounds unless turned on ("sounds on").
            map.insert("sounds".into(), Value::Bool(false));
        }
        // Start from the defaults and take each key that parses in its place.
        let Value::Object(mut base) = serde_json::to_value(Settings::default()).unwrap_or(Value::Null) else {
            return Settings::default();
        };
        for (k, v) in map {
            if k == "version" {
                continue;
            }
            if !base.contains_key(&k) {
                base.insert(k, v);
                continue;
            }
            let old = base.insert(k.clone(), v);
            if serde_json::from_value::<Settings>(Value::Object(base.clone())).is_err() {
                if let Some(o) = old {
                    base.insert(k.clone(), o);
                }
                report.reset.push(k);
            }
        }
        let mut s: Settings = serde_json::from_value(Value::Object(base)).unwrap_or_default();
        s.version = from.max(VERSION);
        s.sanitize();
        s
    }

    /// Clamps numbers into range. Every option is kept as saved (the owner's decision: plain
    /// toggles, no code); only voice recognition needs an enrolled voice.
    pub fn sanitize(&mut self) {
        if self.recognise_voice && !voice_enrolled() {
            self.recognise_voice = false;
        }
        if !self.speech_rate.is_finite() {
            self.speech_rate = 1.0;
        }
        self.speech_rate = (self.speech_rate.clamp(0.5, 2.0) * 10.0).round() / 10.0;
        if !self.wake_sensitivity.is_finite() {
            self.wake_sensitivity = 0.5;
        }
        self.wake_sensitivity = self.wake_sensitivity.clamp(0.0, 1.0);
        self.sound_volume = self.sound_volume.min(100);
        // Nothing to recognise until a voice is enrolled (and `drop_loosening` turns it off on
        // every load: a recognised voice answers without the code).
        // Bare "sky" wakes on ordinary speech (7.5 times an hour in the wake tests): never kept.
        if self.wake_phrase.trim().is_empty()
            || self
                .wake_phrase
                .trim()
                .trim_matches(|c: char| !c.is_alphanumeric())
                .eq_ignore_ascii_case("sky")
        {
            self.wake_phrase = "okay sky".into();
        }
        self.wake_phrase = self.wake_phrase.trim().chars().take(40).collect();
        if self.claude_model.trim().is_empty() {
            self.claude_model = "opus".into();
        }
        self.parallel_tasks = self.parallel_tasks.clamp(1, 5);
        self.quick_model = self.quick_model.trim().to_string();
        if self.quick_model.is_empty() {
            self.quick_model = "same".into();
        }
        self.model_route = match self.model_route.trim().to_ascii_lowercase().as_str() {
            "main" | "always" | "always opus" => "main".into(),
            _ => "auto".into(),
        };
        // Exe names only: lower case, no paths, no duplicates, a sane number.
        let mut ex: Vec<String> = Vec::new();
        for a in &self.screen_exclude {
            let a = a.trim().to_ascii_lowercase();
            let a = a.rsplit(['\\', '/']).next().unwrap_or_default().to_string();
            if !a.is_empty() && a.len() <= 80 && !a.contains(',') && !ex.contains(&a) {
                ex.push(a);
            }
        }
        ex.truncate(50);
        self.screen_exclude = ex;
        for h in [&mut self.hotkey_talk, &mut self.hotkey_type, &mut self.hotkey_stop] {
            if h.eq_ignore_ascii_case("none") {
                *h = "none".into();
            } else if let Ok(k) = crate::hotkey::Hotkey::parse(h) {
                *h = k.label();
            } else {
                *h = String::new();
            }
        }
        let d = Settings::default();
        if self.hotkey_talk.is_empty() || self.hotkey_talk == "none" {
            self.hotkey_talk = d.hotkey_talk;
        }
        if self.hotkey_type.is_empty() {
            self.hotkey_type = d.hotkey_type;
        }
        if self.hotkey_stop.is_empty() {
            self.hotkey_stop = d.hotkey_stop;
        }
        let mut seen = std::collections::HashSet::new();
        self.words.retain_mut(|w| {
            w.word = w.word.split_whitespace().collect::<Vec<_>>().join(" ");
            w.sounds_like.retain(|v| !v.trim().is_empty() && v.chars().count() <= 40);
            w.sounds_like.truncate(6);
            !w.word.is_empty() && w.word.chars().count() <= 40 && seen.insert(w.word.to_lowercase())
        });
        self.words.truncate(MAX_WORDS);
        self.words_removed.truncate(MAX_WORDS);
    }

    /// Turns off what loosens safety (see `sanitize`).
    pub fn drop_loosening(&mut self) {
        // The approvals level is the owner's own choice and is kept, bypass included.
        self.drag = false;
        self.images = false;
        self.paste_typing = false;
        self.notes = false;
        self.unpaired_control = false;
        self.queue_file = false;
        self.recognise_voice = false;
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }

    /// Writes to `path` through a temporary file in the same folder, so a crash leaves either the
    /// old file or the new one.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let s = self.clone();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(s.to_json().as_bytes())?;
            f.write_all(b"\n")?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    /// The fields that differ between two settings.
    pub fn diff(&self, other: &Settings) -> Vec<Field> {
        let (Ok(Value::Object(a)), Ok(Value::Object(b))) = (serde_json::to_value(self), serde_json::to_value(other)) else {
            return Vec::new();
        };
        ALL_FIELDS.iter().copied().filter(|f| a.get(f.key()) != b.get(f.key())).collect()
    }
}

/// Every field, in display order.
pub const ALL_FIELDS: &[Field] = {
    use Field::*;
    &[
        Mic,
        ListenMode,
        WakePhrase,
        WakeSensitivity,
        AutoSleep,
        AddressWordOnly,
        CarefulWithMedia,
        RecogniseVoice,
        Replies,
        Voice,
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
        UnloadAfter,
        QueueFile,
        ParallelTasks,
        QuickModel,
        ModelRoute,
        ScreenReading,
        ScreenExclude,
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
        HotkeyTalk,
        HotkeyType,
        HotkeyStop,
        BarFollowCursor,
        BarHideFullscreen,
        BarHoverExpand,
        BarShowTranscript,
        BarReset,
        StartWithWindows,
        StartIn,
        ShowBarAtStart,
        Words,
        Hotwords,
    ]
};

/// Version 1 is the layout sketched in the UI spec before the settings window existed:
/// `speak` for replies, `listening` for the mode with "open-mic" and "wake-phrase", `rate`,
/// and a `hotkeys` object.
/// Version 3: everything on by default and Opus as the model, applied once to an older file
/// (the user turns things down afterwards and that choice is kept).
fn migrate_v2(map: &mut Map<String, Value>) {
    for k in ["drag", "images", "paste_typing", "notes", "perceive"] {
        map.insert(k.into(), Value::Bool(true));
    }
    map.insert("approvals".into(), Value::String("bypass".into()));
    map.insert("claude_model".into(), Value::String("opus".into()));
}

fn migrate_v1(map: &mut Map<String, Value>) {
    let mut rename = |old: &str, new: &str| {
        if let Some(v) = map.remove(old)
            && !map.contains_key(new)
        {
            map.insert(new.into(), v);
        }
    };
    rename("speak", "replies");
    rename("rate", "speech_rate");
    rename("model", "speech_model");
    if let Some(Value::String(l)) = map.remove("listening") {
        let mode = match l.as_str() {
            "wake-phrase" | "wake" => "wake",
            "hold-to-talk" | "hold" | "click-to-talk" => "hold",
            _ => "always",
        };
        map.entry("listen_mode").or_insert(Value::String(mode.into()));
    }
    if let Some(Value::Object(h)) = map.remove("hotkeys") {
        for (old, new) in [("toggle", "hotkey_talk"), ("type", "hotkey_type"), ("cancel", "hotkey_stop")] {
            if let Some(v) = h.get(old) {
                map.entry(new).or_insert(v.clone());
            }
        }
        if let Some(Value::Bool(on)) = h.get("enabled") {
            map.entry("hotkeys_on").or_insert(Value::Bool(*on));
        }
    }
    if let Some(Value::Bool(m)) = map.remove("muted")
        && m
    {
        map.insert("replies".into(), Value::String("off".into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("skyclimb-ui-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("settings.json")
    }

    #[test]
    fn defaults_are_always_listening_without_wake_phrase() {
        let s = Settings::default();
        assert_eq!(s.listen_mode, ListenMode::Always);
        assert_eq!(s.auto_sleep_min, 0);
        assert!(!s.address_word_only);
        assert_eq!(s.start_in, StartIn::Listening);
        // The owner's decision: everything on, bypass included, Opus as the model.
        assert_eq!(s.approvals, Approvals::Bypass);
        assert!(s.drag && s.images && s.paste_typing && s.notes && s.perceive);
        assert!(!s.unpaired_control && !s.queue_file);
        assert_eq!(s.claude_model, "opus");
    }

    #[test]
    fn round_trip_keeps_values_and_unknown_fields() {
        let p = tmp("rt");
        let (mut s, r) = Settings::load(&p);
        assert!(r.missing);
        s.mic = MicChoice::Device {
            id: "{0.0.1.00000000}.{abc}".into(),
            name: "Headset Mic".into(),
        };
        s.voice = Some("Microsoft Aria".into());
        s.speech_rate = 1.3;
        s.bar_follow_cursor = false;
        s.hotkey_type = "none".into();
        s.extra.insert("future_thing".into(), serde_json::json!({"a": [1, 2]}));
        s.save(&p).unwrap();
        let (back, r) = Settings::load(&p);
        assert!(!r.missing && r.reset.is_empty());
        assert_eq!(back, s);
        assert_eq!(back.extra["future_thing"]["a"][1], 2);
        assert!(!p.with_extension("json.tmp").exists());
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("\"future_thing\""));
        assert!(text.contains(&format!("\"version\": {VERSION}")));
    }

    #[test]
    fn mic_default_is_the_string_default() {
        let s = Settings::default();
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["mic"], "default");
        let (s, _) = Settings::from_json(r#"{"version":2,"mic":{"id":"x","name":"USB"}}"#).unwrap();
        assert_eq!(
            s.mic,
            MicChoice::Device {
                id: "x".into(),
                name: "USB".into()
            }
        );
    }

    #[test]
    fn options_are_kept_as_saved_and_old_files_move_to_everything_on() {
        // The owner's decision: the approvals level is remembered across restarts, bypass too.
        let p = tmp("bypass");
        let s = Settings {
            approvals: Approvals::Bypass,
            ..Default::default()
        };
        s.save(&p).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("\"approvals\": \"bypass\""));
        // A version 3 file is read as saved: turned off stays off, turned on stays on.
        let (s, _) = Settings::from_json(
            r#"{"version":3,"drag":false,"images":true,"paste_typing":false,"notes":true,"unpaired_control":true,"queue_file":true,"approvals":"strict","claude_model":"sonnet"}"#,
        )
        .unwrap();
        assert!(!s.drag && s.images && !s.paste_typing && s.notes && s.unpaired_control && s.queue_file);
        assert_eq!(s.approvals, Approvals::Strict);
        assert_eq!(s.claude_model, "sonnet");
        // An older file moves once to everything on, bypass and Opus.
        let (s, r) =
            Settings::from_json(r#"{"version":2,"approvals":"strict","drag":false,"claude_model":"sonnet","sounds":false}"#).unwrap();
        assert_eq!(r.from_version, 2);
        assert_eq!(s.version, VERSION);
        assert_eq!(s.approvals, Approvals::Bypass);
        assert!(s.drag && s.images && s.paste_typing && s.notes);
        assert_eq!(s.claude_model, "opus");
        assert!(!s.sounds, "other choices are kept");
    }

    #[test]
    fn bad_values_fall_back_one_by_one() {
        let (s, r) = Settings::from_json(
            r#"{"version":2,"speech_rate":"fast","sounds":false,"pointer":"warp","sound_volume":400,"hotkey_talk":"Nope"}"#,
        )
        .unwrap();
        assert_eq!(s.speech_rate, 1.0);
        assert!(!s.sounds);
        assert_eq!(s.pointer, Pointer::Fast);
        assert_eq!(s.sound_volume, 100);
        assert_eq!(s.hotkey_talk, "Ctrl+Alt+Space");
        assert!(r.reset.contains(&"speech_rate".to_string()) && r.reset.contains(&"pointer".to_string()));
    }

    #[test]
    fn unreadable_file_is_kept_aside() {
        let p = tmp("bad");
        std::fs::write(&p, "{ not json").unwrap();
        let (s, r) = Settings::load(&p);
        assert!(r.unreadable);
        assert_eq!(s, Settings::default());
        assert!(p.with_file_name("settings.bad.json").exists());
    }

    #[test]
    fn sounds_go_off_once_when_moving_to_version_5() {
        let (s, _) = Settings::from_json(r#"{"version":4,"sounds":true,"replies":"brief"}"#).unwrap();
        assert!(!s.sounds, "turned off once");
        assert_eq!(s.version, VERSION);
        assert_eq!(s.replies, Replies::Brief, "nothing else moves");
        let (s, _) = Settings::from_json(r#"{"version":5,"sounds":true}"#).unwrap();
        assert!(s.sounds, "a choice made since is kept");
        assert!(!Settings::default().sounds);
    }

    #[test]
    fn migrates_version_1() {
        let (s, r) = Settings::from_json(
            r#"{"speak":"full","listening":"wake-phrase","rate":1.5,"muted":false,
                "hotkeys":{"toggle":"ctrl+shift+f9","type":"none","enabled":false},"mic":"default","x":1}"#,
        )
        .unwrap();
        assert_eq!(r.from_version, 1);
        assert_eq!(s.version, VERSION);
        // Version 4 shows replies on screen whatever an older file said.
        assert_eq!(s.replies, Replies::Off);
        assert_eq!(s.listen_mode, ListenMode::Wake);
        assert_eq!(s.speech_rate, 1.5);
        assert_eq!(s.hotkey_talk, "Ctrl+Shift+F9");
        assert_eq!(s.hotkey_type, "none");
        assert!(!s.hotkeys_on);
        assert_eq!(s.extra["x"], 1);
        assert!(!s.extra.contains_key("speak") && !s.extra.contains_key("hotkeys"));
        let (s, _) = Settings::from_json(r#"{"muted":true}"#).unwrap();
        assert_eq!(s.replies, Replies::Off);
    }

    #[test]
    fn word_entries_parse_and_are_kept_tidy() {
        let w = parse_word_entry("  UdaySinh = uday singh, Today Sing ;  ").unwrap();
        assert_eq!(w.word, "UdaySinh");
        assert_eq!(w.sounds_like, vec!["uday singh", "today sing"]);
        assert!(!w.auto);
        assert_eq!(parse_word_entry("skyclimb").unwrap().sounds_like, Vec::<String>::new());
        assert!(parse_word_entry("  = x").is_none());
        assert!(parse_word_entry("!!").is_none());
        let (s, _) = Settings::from_json(
            r#"{"version":2,"words":[{"word":" VS   Code "},{"word":"vs code"},{"word":""},{"word":"Rahul","sounds_like":["","rahool"]}]}"#,
        )
        .unwrap();
        assert_eq!(s.words.len(), 2);
        assert_eq!(s.words[0].word, "VS Code");
        assert_eq!(s.words[1].sounds_like, vec!["rahool"]);
    }

    #[test]
    fn newer_file_keeps_its_version() {
        let (s, _) = Settings::from_json(r#"{"version":7,"new_key":"v"}"#).unwrap();
        assert_eq!(s.version, 7);
        assert!(s.to_json().contains("\"version\": 7"));
    }

    #[test]
    fn diff_names_changed_fields() {
        let a = Settings::default();
        let mut b = a.clone();
        b.drag = false;
        b.replies = Replies::Full;
        assert_eq!(a.diff(&b), vec![Field::Replies, Field::Drag]);
        let mut c = a.clone();
        c.words.push(Word {
            word: "UdaySinh".into(),
            ..Default::default()
        });
        assert_eq!(a.diff(&c), vec![Field::Words]);
        assert!(!Field::Words.needs_restart());
        assert!(Field::Pointer.needs_restart() && !Field::Replies.needs_restart());
        assert!(!Field::Drag.needs_restart() && !Field::Images.needs_restart());
        let v = serde_json::to_value(&a).unwrap();
        for f in ALL_FIELDS {
            assert!(v.get(f.key()).is_some(), "{}", f.key());
        }
    }
}
