//! What the pop-up remembers between runs, as small JSON files in `%LOCALAPPDATA%\skyclimb\voice`:
//!
//! - `ui.json` (written by the UI thread): where the bar sits.
//! - `settings.json` (written by the core thread): the chosen microphone, sounds, and whether the
//!   first-run line was shown.
//!
//! A missing or unreadable file means the defaults. Nothing secret is stored.

use serde_json::{Value, json};

use crate::ui::HAlign;

/// Where the bar sits: its anchor edge on a monitor's work area. `fx` and `fy` place the anchor
/// point as a fraction of the work area (0.5, 1.0 is the bottom centre).
#[derive(Clone, Debug, PartialEq)]
pub struct BarPlace {
    pub align: HAlign,
    pub top: bool,
    pub fx: f32,
    pub fy: f32,
    /// The monitor's device name (`\\.\DISPLAY1`); empty means the primary monitor.
    pub monitor: String,
}

impl Default for BarPlace {
    fn default() -> Self {
        BarPlace {
            align: HAlign::Center,
            top: false,
            fx: 0.5,
            fy: 1.0,
            monitor: String::new(),
        }
    }
}

/// The microphone to use.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum MicChoice {
    /// Whatever Windows calls the default recording device, followed when it changes.
    #[default]
    Default,
    /// One device by its id (cpal's endpoint id) and the name it had when chosen.
    Device { id: String, name: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub mic: MicChoice,
    pub cues: bool,
    pub first_run_done: bool,
    /// The pop-up's font family; None is the system face (Segoe UI Variable Text, else Segoe UI).
    pub font: Option<String>,
    /// Antialiasing for that font; None picks it by face (off for bitmap faces like MS Sans Serif).
    pub font_smoothing: Option<bool>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mic: MicChoice::Default,
            cues: false,
            first_run_done: false,
            font: None,
            font_smoothing: None,
        }
    }
}

fn dir() -> std::path::PathBuf {
    crate::paths::data_dir()
}

fn read(name: &str) -> Option<Value> {
    let s = std::fs::read_to_string(dir().join(name)).ok()?;
    serde_json::from_str(&s).ok()
}

/// Writes `v`'s keys into the file, keeping every other key in it: `settings.json` is shared
/// with the settings window, whose fields (approvals, words, voice...) must survive a change
/// made here.
fn write(name: &str, v: &Value) {
    let d = dir();
    let _ = std::fs::create_dir_all(&d);
    let merged = merge(read(name), v);
    let tmp = d.join(format!("{name}.tmp"));
    if std::fs::write(&tmp, serde_json::to_string_pretty(&merged).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, d.join(name));
    }
}

fn merge(old: Option<Value>, new: &Value) -> Value {
    match (old, new) {
        (Some(Value::Object(mut o)), Value::Object(n)) => {
            for (k, v) in n {
                o.insert(k.clone(), v.clone());
            }
            Value::Object(o)
        }
        _ => new.clone(),
    }
}

pub fn bar_from(v: &Value) -> BarPlace {
    let d = BarPlace::default();
    let f = |k: &str, def: f32| v.get(k).and_then(Value::as_f64).map_or(def, |x| (x as f32).clamp(0.0, 1.0));
    BarPlace {
        align: match v.get("align").and_then(Value::as_str) {
            Some("left") => HAlign::Left,
            Some("right") => HAlign::Right,
            _ => HAlign::Center,
        },
        top: v.get("edge").and_then(Value::as_str) == Some("top"),
        fx: f("fx", d.fx),
        fy: f("fy", d.fy),
        monitor: v.get("monitor").and_then(Value::as_str).unwrap_or("").to_string(),
    }
}

pub fn bar_json(b: &BarPlace) -> Value {
    json!({
        "align": match b.align { HAlign::Left => "left", HAlign::Center => "center", HAlign::Right => "right" },
        "edge": if b.top { "top" } else { "bottom" },
        "fx": b.fx,
        "fy": b.fy,
        "monitor": b.monitor,
    })
}

pub fn load_bar() -> BarPlace {
    read("ui.json").map(|v| bar_from(&v)).unwrap_or_default()
}

pub fn save_bar(b: &BarPlace) {
    write("ui.json", &bar_json(b));
}

pub fn settings_from(v: &Value) -> Settings {
    let d = Settings::default();
    let mic = match v.get("mic") {
        Some(Value::Object(o)) => match (o.get("id").and_then(Value::as_str), o.get("name").and_then(Value::as_str)) {
            (Some(id), name) if !id.is_empty() => MicChoice::Device {
                id: id.to_string(),
                name: name.unwrap_or("").to_string(),
            },
            _ => MicChoice::Default,
        },
        _ => MicChoice::Default,
    };
    Settings {
        mic,
        // Files before version 5 had sounds on by default: they start with sounds off (the
        // settings window saves the moved file; this keeps the pop-up in step until then).
        cues: v.get("version").and_then(Value::as_u64).unwrap_or(1) >= 5 && v.get("sounds").and_then(Value::as_bool).unwrap_or(d.cues),
        first_run_done: v.get("first_run_done").and_then(Value::as_bool).unwrap_or(false),
        font: v
            .get("font")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|f| !f.is_empty() && !f.eq_ignore_ascii_case("system") && f.len() <= 64)
            .map(str::to_string),
        font_smoothing: v.get("font_smoothing").and_then(Value::as_bool),
    }
}

pub fn settings_json(s: &Settings) -> Value {
    json!({
        "mic": match &s.mic {
            MicChoice::Default => json!("default"),
            MicChoice::Device { id, name } => json!({ "id": id, "name": name }),
        },
        "sounds": s.cues,
        "first_run_done": s.first_run_done,
        "font": s.font.as_deref().unwrap_or("system"),
        "font_smoothing": s.font_smoothing,
    })
}

pub fn load() -> Settings {
    read("settings.json").map(|v| settings_from(&v)).unwrap_or_default()
}

pub fn save(s: &Settings) {
    write("settings.json", &settings_json(s));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_defaults() {
        let b = BarPlace {
            align: HAlign::Right,
            top: true,
            fx: 1.0,
            fy: 0.0,
            monitor: "\\\\.\\DISPLAY2".into(),
        };
        assert_eq!(bar_from(&bar_json(&b)), b);
        assert_eq!(bar_from(&json!({})), BarPlace::default());
        // Out of range fractions are clamped, never trusted.
        assert_eq!(bar_from(&json!({ "fx": 7.0 })).fx, 1.0);
        let s = Settings {
            mic: MicChoice::Device {
                id: "wasapi:{0.0.1.00000000}.{abc}".into(),
                name: "Headset".into(),
            },
            cues: false,
            first_run_done: true,
            font: Some("Tahoma".into()),
            font_smoothing: Some(false),
        };
        assert_eq!(settings_from(&settings_json(&s)), s);
        assert_eq!(settings_from(&json!({ "mic": "default" })).mic, MicChoice::Default);
        assert_eq!(settings_from(&json!({ "mic": { "id": "" } })).mic, MicChoice::Default);
        assert_eq!(settings_from(&json!({ "font": "system" })).font, None);
        // Sounds: off by default and in files from before version 5.
        assert!(!settings_from(&json!({})).cues);
        assert!(!settings_from(&json!({ "version": 4, "sounds": true })).cues);
        assert!(settings_from(&json!({ "version": 5, "sounds": true })).cues);
        assert_eq!(settings_from(&json!({ "font": "  " })).font, None);
        assert_eq!(settings_from(&json!({})).font_smoothing, None);
    }

    #[test]
    fn saving_keeps_the_settings_windows_keys() {
        let old = json!({ "approvals": "bypass", "words": [{ "word": "UdaySinh" }], "sounds": true });
        let m = merge(Some(old), &json!({ "sounds": false, "mic": "default" }));
        assert_eq!(m["approvals"], "bypass");
        assert_eq!(m["words"][0]["word"], "UdaySinh");
        assert_eq!(m["sounds"], false);
    }
}
