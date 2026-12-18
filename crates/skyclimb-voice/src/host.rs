//! What the settings window asks of the pop-up (`skyclimb_ui::Host`). The window runs on the
//! pop-up's UI thread and every call must return at once, so the core keeps the answers in a
//! shared [`HostState`] and the window reads them from there. Actions go to the core as events.

use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use skyclimb_ui::host::{EnrolView, GalleryRow, GalleryState, Host, HostAction, HotkeyStatus, MicInfo, VoiceInfo};
use skyclimb_ui::hotkey::Hotkey;
use skyclimb_ui::settings::MicChoice;

use crate::app::Ev;

/// Kept up to date by the core; read by the settings window.
#[derive(Default)]
pub struct HostState {
    pub mics: Vec<MicInfo>,
    /// Windows voices then installed neural voices, read once on first use.
    pub voices: Option<Vec<VoiceInfo>>,
    pub busy: bool,
    pub mic_off: bool,
    /// The window's microphone section is on screen: the core pushes the input level.
    pub metering: Option<MicChoice>,
    /// Hotkeys this pop-up registered.
    pub ours: Vec<Hotkey>,
    pub model_dir: String,
    /// Gallery installs running or failed, by model id (installed and available come from disk).
    pub installs: BTreeMap<String, GalleryState>,
    /// Cancel flags of running installs.
    pub cancels: BTreeMap<String, Arc<AtomicBool>>,
    /// The enrolment panel.
    pub enrol: EnrolView,
}

/// The gallery as the settings window shows it: every catalogue voice with its state, then any
/// other installed voice (installed by hand), which can be removed.
pub fn gallery_rows(root: &std::path::Path, installs: &BTreeMap<String, GalleryState>) -> Vec<GalleryRow> {
    let installed = crate::gallery::installed(root);
    let mut rows: Vec<GalleryRow> = crate::gallery::catalog()
        .iter()
        .map(|f| {
            let on_disk = installed.iter().any(|(_, m)| m.name == f.id);
            let state = match installs.get(&f.id) {
                Some(s) => s.clone(),
                None if on_disk => GalleryState::Installed,
                None => GalleryState::Available,
            };
            let (_, mb) = family_of(&f.id);
            let mut summary = f.summary.clone();
            let partial = crate::gallery::partial_bytes(root, &f.id);
            if state == GalleryState::Available && partial > 0 {
                summary.push_str(&format!(
                    " {} of {} MB already downloaded.",
                    partial / 1_000_000,
                    f.download_bytes().div_ceil(1_000_000)
                ));
            }
            GalleryRow {
                id: f.id.clone(),
                title: f.title.clone(),
                summary,
                cost: format!(
                    "{}{}",
                    crate::gallery::cost_line(f),
                    if mb > 200 { " Large: over 200 MB while speaking." } else { "" }
                ),
                state,
            }
        })
        .collect();
    for (_, m) in installed {
        if rows.iter().any(|r| r.id == m.name) {
            continue;
        }
        let (fam, _) = family_of(&m.name);
        rows.push(GalleryRow {
            id: m.name.clone(),
            title: m.description.clone().unwrap_or_else(|| m.name.clone()),
            summary: format!("{fam}, {} voices, installed by hand.", m.voices.len()),
            cost: family_cost(&m.name).map(|c| format!("{}.", cap(c))).unwrap_or_default(),
            state: installs.get(&m.name).cloned().unwrap_or(GalleryState::Installed),
        });
    }
    rows
}

pub type Shared = Arc<Mutex<HostState>>;

pub struct PopupHost {
    state: Shared,
    tx: std::sync::mpsc::Sender<Ev>,
}

impl PopupHost {
    pub fn new(state: Shared, tx: std::sync::mpsc::Sender<Ev>) -> PopupHost {
        PopupHost { state, tx }
    }

    fn with<R>(&self, f: impl FnOnce(&mut HostState) -> R) -> R {
        f(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Neural voices appear in the list as `neural:<model>/<voice>`; that string is the `voice`
/// setting, so switching engines is one setting.
pub const NEURAL_PREFIX: &str = "neural:";

/// Every reply voice, described for people: the suggested ones first, then by family. The
/// Windows voices come from the speech engine's list, the neural ones from installed models.
pub fn all_voices() -> Vec<VoiceInfo> {
    let mut out: Vec<VoiceInfo> = skyclimb_speak::voices()
        .unwrap_or_default()
        .into_iter()
        .map(|v| windows_voice(&v.name, &v.language, v.gender, v.natural))
        .collect();
    let root = skyclimb_speak::neural::manifest::voice_root();
    for m in skyclimb_speak::neural::installed_voices(&root) {
        out.push(neural_voice(
            &m.model,
            &m.id,
            m.name.as_deref(),
            m.gender.as_deref(),
            m.accent.as_deref(),
        ));
    }
    order(&mut out);
    out
}

/// Suggested first, then neural before Windows, then by family and name.
pub fn order(v: &mut [VoiceInfo]) {
    v.sort_by(|a, b| {
        (
            !a.recommended,
            !a.name.starts_with(NEURAL_PREFIX),
            family(&a.name),
            a.shown().to_lowercase(),
        )
            .cmp(&(
                !b.recommended,
                !b.name.starts_with(NEURAL_PREFIX),
                family(&b.name),
                b.shown().to_lowercase(),
            ))
    });
}

fn family(name: &str) -> String {
    name.strip_prefix(NEURAL_PREFIX)
        .and_then(|r| r.split('/').next())
        .unwrap_or("windows")
        .to_string()
}

fn accent_word(a: &str) -> &'static str {
    let a = a.to_ascii_lowercase();
    if a.ends_with("-us") {
        "American"
    } else if a.ends_with("-gb") {
        "British"
    } else if a.ends_with("-in") {
        "Indian"
    } else if a.ends_with("-au") {
        "Australian"
    } else {
        ""
    }
}

fn person(gender: &str, accent: &str) -> String {
    let who = match gender {
        "female" => "woman",
        "male" => "man",
        _ => "voice",
    };
    let a = accent_word(accent);
    if a.is_empty() { cap(who) } else { format!("{a} {who}") }
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

fn windows_voice(name: &str, language: &str, gender: &str, natural: bool) -> VoiceInfo {
    let label = name
        .trim_start_matches("Microsoft ")
        .replace(" Online (Natural)", "")
        .replace(" Desktop", "");
    let label = label.split(" - ").next().unwrap_or(&label).trim().to_string();
    let gender = gender.to_ascii_lowercase();
    VoiceInfo {
        name: name.to_string(),
        language: language.to_string(),
        natural,
        detail: format!(
            "{}, Windows {} voice",
            person(&gender, language),
            if natural { "natural" } else { "basic" }
        ),
        label,
        gender,
        weight: 0,
        cost: "built into Windows, no extra memory".into(),
        // The natural Windows voices in Indian and British English are good and cost nothing.
        recommended: natural && matches!(accent_word(language), "Indian" | "British"),
    }
}

/// Plain names for the speaker ids some models use.
fn speaker_name(model: &str, id: &str, given: Option<&str>) -> String {
    if let Some(n) = given.filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    if model.starts_with("supertonic") {
        let (g, n) = id.split_at(1.min(id.len()));
        return format!("{} {n}", if g == "f" { "Supertonic woman" } else { "Supertonic man" });
    }
    cap(id)
}

/// The voices shown first: a short list that sounds good on this class of machine.
const SUGGESTED: &[&str] = &[
    "phonon-31m-en/NIWIOv5vTi5eRMj8",
    "phonon-31m-en/6PWnV0Nq4wu7RVBT",
    "phonon-31m-en/Rvx7upiOiOQ1q1mC",
    "supertonic-2-int8/f2",
    "supertonic-2-int8/m1",
    "kokoro-int8-multi-lang-v1_0/af_heart",
    "kokoro-int8-multi-lang-v1_0/am_michael",
    "kokoro-int8-multi-lang-v1_0/bf_emma",
    "piper-en_GB-cori-medium/cori",
];

fn neural_voice(model: &str, id: &str, name: Option<&str>, gender: Option<&str>, accent: Option<&str>) -> VoiceInfo {
    let gender = gender.unwrap_or("").to_ascii_lowercase();
    let label = speaker_name(model, id, name);
    let (fam, mb) = family_of(model);
    VoiceInfo {
        name: format!("{NEURAL_PREFIX}{model}/{id}"),
        language: accent.unwrap_or("").to_string(),
        natural: true,
        detail: format!("{}, {fam}", person(&gender, accent.unwrap_or(""))),
        label,
        gender,
        weight: match mb {
            0..=150 => 0,
            151..=230 => 1,
            _ => 2,
        },
        cost: family_cost(model).unwrap_or("").to_string(),
        recommended: SUGGESTED.contains(&format!("{model}/{id}").as_str()),
    }
}

/// The family's plain name and its memory while speaking in MB.
fn family_of(model: &str) -> (&'static str, u32) {
    let m = model.to_ascii_lowercase();
    if m.starts_with("phonon") {
        ("Phonon", 250)
    } else if m.starts_with("supertonic-2") {
        ("Supertonic 2", 91)
    } else if m.starts_with("supertonic") {
        ("Supertonic 3", 105)
    } else if m.starts_with("piper") {
        ("Piper", 150)
    } else if m.starts_with("matcha") {
        ("Matcha", 136)
    } else if m.starts_with("kokoro") {
        ("Kokoro", 270)
    } else if m.starts_with("kitten") {
        ("Kitten", 260)
    } else if m.starts_with("pocket") {
        ("Pocket TTS", 240)
    } else {
        ("neural voice", 200)
    }
}

/// One voice as the picker shows it (for names said aloud and the preview sentence).
pub fn describe(setting: &str) -> VoiceInfo {
    all_voices().into_iter().find(|v| v.name == setting).unwrap_or_else(|| VoiceInfo {
        name: setting.to_string(),
        label: setting.strip_prefix(NEURAL_PREFIX).unwrap_or(setting).replace('/', " "),
        ..VoiceInfo::default()
    })
}

/// The voice a spoken name means ("Michael", "the Juniper voice"): an exact name first, then a
/// name that contains the words. None when nothing fits.
pub fn by_spoken_name<'a>(said: &str, all: &'a [VoiceInfo]) -> Option<&'a VoiceInfo> {
    let w = said.trim().to_lowercase();
    if w.is_empty() {
        return None;
    }
    all.iter()
        .find(|v| v.shown().to_lowercase() == w)
        .or_else(|| all.iter().find(|v| v.shown().to_lowercase().contains(&w)))
        .or_else(|| all.iter().find(|v| v.name.to_lowercase().contains(&w)))
}

/// What a voice family costs, as measured on the owner's machine (E:\tmp\skyclimb-tts\report.md,
/// 2 threads, peak private memory while speaking, first sound for a short line when loaded).
/// Every neural voice loads on first use and unloads after a minute of quiet.
pub fn family_cost(model: &str) -> Option<&'static str> {
    let m = model.to_ascii_lowercase();
    Some(if m.starts_with("phonon") {
        "about 250 MB while speaking, first sound about 140 ms"
    } else if m.starts_with("supertonic-2") {
        "about 91 MB while speaking, first sound about 130 ms"
    } else if m.starts_with("supertonic") {
        "about 105 MB while speaking, first sound about 390 ms"
    } else if m.starts_with("piper") {
        "about 150 MB while speaking, first sound about 30 ms"
    } else if m.starts_with("matcha") {
        "about 136 MB while speaking, first sound about 40 ms"
    } else if m.starts_with("kokoro") {
        "about 270 MB while speaking, first sound about 1 s"
    } else if m.starts_with("kitten") {
        "about 260 MB while speaking, first sound about 210 ms"
    } else if m.starts_with("pocket") {
        "about 240 MB while speaking, first sound about 220 ms"
    } else {
        return None;
    })
}

impl Host for PopupHost {
    fn microphones(&mut self) -> Vec<MicInfo> {
        self.with(|s| s.mics.clone())
    }
    fn meter(&mut self, device: Option<&MicChoice>) {
        self.with(|s| s.metering = device.cloned());
    }
    fn voices(&mut self) -> Vec<VoiceInfo> {
        if let Some(v) = self.with(|s| s.voices.clone()) {
            return v;
        }
        let v = all_voices();
        self.with(|s| s.voices = Some(v.clone()));
        v
    }
    fn hotkey_status(&mut self, key: Hotkey) -> HotkeyStatus {
        let h = crate::sys::Hotkey {
            mods: key.mods,
            vk: key.vk,
        };
        if self.with(|s| s.ours.contains(&key)) || crate::sys::hotkey_claimed(h) {
            HotkeyStatus::Ours
        } else if crate::sys::hotkey_free(h) {
            HotkeyStatus::Free
        } else {
            HotkeyStatus::Taken
        }
    }
    fn memory_now(&mut self) -> String {
        match crate::sys::mem_info() {
            Some(m) => format!(
                "Pop-up {:.0} MB in use, {:.0} MB private",
                m.working_set as f64 / 1_048_576.0,
                m.private as f64 / 1_048_576.0
            ),
            None => "unknown".into(),
        }
    }
    fn about(&mut self) -> Vec<(String, String)> {
        let mut v = vec![("Version".to_string(), format!("skyclimb-voice {}", env!("CARGO_PKG_VERSION")))];
        let dir = self.with(|s| s.model_dir.clone());
        if !dir.is_empty() {
            v.push(("Speech model".into(), dir));
        }
        v.push(("Settings file".into(), skyclimb_ui::settings::default_path().display().to_string()));
        v
    }
    fn busy(&mut self) -> bool {
        self.with(|s| s.busy)
    }
    fn mic_off(&mut self) -> bool {
        self.with(|s| s.mic_off)
    }
    fn action(&mut self, a: HostAction) {
        let _ = self.tx.send(Ev::HostAction(a));
    }
    fn gallery(&mut self) -> Vec<GalleryRow> {
        let installs = self.with(|s| s.installs.clone());
        gallery_rows(&skyclimb_speak::neural::manifest::voice_root(), &installs)
    }
    fn enrol(&mut self) -> EnrolView {
        let mut v = self.with(|s| s.enrol.clone());
        v.enrolled = skyclimb_ui::settings::voice_enrolled();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gallery_shows_what_is_on_disk_and_what_runs() {
        let root = std::env::temp_dir().join(format!("skyclimb-host-gallery-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // A hand-made voice folder with a valid manifest.
        let d = root.join("my-voice");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("m.onnx"), b"m").unwrap();
        std::fs::write(d.join("t.txt"), b"t").unwrap();
        std::fs::write(
            d.join("model.json"),
            r#"{"name":"my-voice","engine":"vits","sample_rate":22050,"licence":"MIT","roles":{"model":"m.onnx","tokens":"t.txt"},"files":[],"voices":[{"id":"a"}]}"#,
        )
        .unwrap();
        skyclimb_speak::neural::manifest::stamp(&d).unwrap();
        let mut installs = BTreeMap::new();
        installs.insert(
            "kokoro-int8-multi-lang-v1_0".to_string(),
            GalleryState::Installing {
                frac: 0.5,
                line: "66 of 133 MB".into(),
            },
        );
        let rows = gallery_rows(&root, &installs);
        assert_eq!(rows[0].id, "phonon-31m-en");
        assert_eq!(rows[0].state, GalleryState::Available);
        assert!(
            rows[0].cost.contains("67 MB download") && rows[0].cost.contains("Large"),
            "{}",
            rows[0].cost
        );
        let k = rows.iter().find(|r| r.id.starts_with("kokoro")).unwrap();
        assert!(matches!(k.state, GalleryState::Installing { .. }));
        let mine = rows.iter().find(|r| r.id == "my-voice").unwrap();
        assert_eq!(mine.state, GalleryState::Installed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spoken_names_find_voices() {
        let all = vec![
            neural_voice("phonon-31m-en", "NIWIOv5vTi5eRMj8", Some("Juniper"), Some("female"), Some("en-US")),
            neural_voice(
                "kokoro-int8-multi-lang-v1_0",
                "am_michael",
                Some("Michael"),
                Some("male"),
                Some("en-US"),
            ),
        ];
        assert_eq!(by_spoken_name("michael", &all).unwrap().label, "Michael");
        assert_eq!(
            by_spoken_name("Juniper", &all).unwrap().name,
            "neural:phonon-31m-en/NIWIOv5vTi5eRMj8"
        );
        assert!(by_spoken_name("phonon", &all).is_some());
        assert!(by_spoken_name("nobody", &all).is_none());
        assert_eq!(all[0].detail, "American woman, Phonon");
        assert_eq!(all[0].weight, 2);
    }
}
