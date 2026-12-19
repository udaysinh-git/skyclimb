//! Settings and privacy rules.
//!
//! - The store lives in memory only. Nothing here writes pixels, text or scenes to disk; frames are
//!   dropped as soon as they are analysed (only the per-display mirror of the last frame is kept).
//! - Password fields (UIA IsPassword, or unreadable) never give their value, and their screen box
//!   is a mask: no OCR runs there and no pixel element is kept that touches it.
//! - skyclimb's own windows and windows of excluded apps are masks too, and their elements are never
//!   stored. An excluded window appears as `wN [excluded]` with no title.
//! - `enabled = false` stops capture and analysis; scenes then say the store is off.

/// Apps whose windows are never described (lower-case executable names).
pub const DEFAULT_EXCLUDED: &[&str] = &[
    "keepass.exe",
    "keepassxc.exe",
    "1password.exe",
    "bitwarden.exe",
    "dashlane.exe",
    "enpass.exe",
    "credentialuibroker.exe",
    "consent.exe",
    "lockapp.exe",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The whole store: capture, analysis, scenes.
    pub enabled: bool,
    pub exclude_apps: Vec<String>,
    /// Windows.Media.Ocr on changed regions.
    pub ocr: bool,
    /// Sprite tracking inside canvases.
    pub sprites: bool,
    /// The icon detector, when its model is present: first look at a window and large changes.
    pub detector: bool,
    /// Token budget of a first look.
    pub first_look_budget: usize,
    /// Token budget of a delta.
    pub delta_budget: usize,
    /// Least time between two analyses of the same display while it keeps changing (ms).
    pub min_interval_ms: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            enabled: true,
            exclude_apps: DEFAULT_EXCLUDED.iter().map(|s| s.to_string()).collect(),
            ocr: true,
            sprites: true,
            detector: true,
            first_look_budget: 1100,
            delta_budget: 300,
            min_interval_ms: 0,
        }
    }
}

impl Settings {
    pub fn excluded(&self, app: &str) -> bool {
        let a = app.to_ascii_lowercase();
        let base = a.rsplit(['\\', '/']).next().unwrap_or(&a);
        self.exclude_apps.iter().any(|e| e.eq_ignore_ascii_case(base))
    }

    /// Settings from `SKYCLIMB_PERCEIVE` (`off`, or a comma list such as `ocr=0,detector=0`) and
    /// `SKYCLIMB_PERCEIVE_EXCLUDE` (extra executables, comma separated).
    pub fn from_env() -> Settings {
        let mut s = Settings::default();
        if let Ok(v) = std::env::var("SKYCLIMB_PERCEIVE") {
            for part in v.split(',').map(str::trim) {
                match part {
                    "off" | "0" | "false" => s.enabled = false,
                    "ocr=0" => s.ocr = false,
                    "sprites=0" => s.sprites = false,
                    "detector=0" => s.detector = false,
                    _ => {}
                }
            }
        }
        if let Ok(v) = std::env::var("SKYCLIMB_PERCEIVE_EXCLUDE") {
            s.exclude_apps
                .extend(v.split(',').map(|x| x.trim().to_ascii_lowercase()).filter(|x| !x.is_empty()));
        }
        s
    }
}
