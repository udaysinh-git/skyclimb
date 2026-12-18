//! Chord parsing ("ctrl+shift+esc"), key names, layout-aware resolution and the list of chords the
//! crate reports as consequential.

use crate::event::InputEvent;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Win,
}

impl Modifier {
    pub fn vk(self) -> u16 {
        match self {
            Modifier::Ctrl => 0x11,
            Modifier::Alt => 0x12,
            Modifier::Shift => 0x10,
            Modifier::Win => 0x5B,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Modifier::Ctrl => "ctrl",
            Modifier::Alt => "alt",
            Modifier::Shift => "shift",
            Modifier::Win => "win",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "ctrl" | "control" | "ctl" => Modifier::Ctrl,
            "alt" | "menu" | "option" => Modifier::Alt,
            "shift" => Modifier::Shift,
            "win" | "windows" | "super" | "meta" | "cmd" | "lwin" => Modifier::Win,
            _ => return None,
        })
    }
}

/// The main key of a chord: a fixed virtual key, or a character resolved through the keyboard
/// layout of the foreground thread at send time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeySpec {
    Vk(u16),
    Char(char),
}

/// A parsed chord. `mods` is sorted and free of duplicates; `key` is the last token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Chord {
    pub mods: Vec<Modifier>,
    pub key: KeySpec,
}

/// Why the crate flags a chord or text. The crate never prompts; the policy callback decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Consequence {
    /// alt+f4
    ClosesWindow,
    /// ctrl+w, ctrl+f4, ctrl+shift+w (whether it is the last tab is unknowable here)
    ClosesTab,
    /// ctrl+q
    Quits,
    /// win+l
    LocksSession,
    /// delete, ctrl+delete
    Deletes,
    /// shift+delete (skips the recycle bin in Explorer)
    DeletesPermanently,
    /// ctrl+enter (send in most chat and mail apps)
    Submits,
    /// enter, or text with a newline typed as Enter; the caller's context decides
    MaySubmit,
    /// any other win+ chord, ctrl+esc, ctrl+shift+esc
    Shell,
    /// alt+tab, alt+esc
    SwitchesWindow,
    /// ctrl+v, ctrl+shift+v, shift+insert: puts whatever is on the clipboard into the app
    Pastes,
    /// space on its own: presses the focused button or toggles the focused box
    Activates,
    /// a chord skyclimb itself listens for (approve, deny, resume, stop, the voice pop-up's keys);
    /// injecting one would answer for the user
    SkyclimbControl,
}

/// Named keys: name, virtual key, extended flag.
const NAMED: &[(&str, u16, bool)] = &[
    ("backspace", 0x08, false),
    ("back", 0x08, false),
    ("bksp", 0x08, false),
    ("tab", 0x09, false),
    ("enter", 0x0D, false),
    ("return", 0x0D, false),
    ("pause", 0x13, false),
    ("capslock", 0x14, false),
    ("esc", 0x1B, false),
    ("escape", 0x1B, false),
    ("space", 0x20, false),
    ("pageup", 0x21, true),
    ("pgup", 0x21, true),
    ("pagedown", 0x22, true),
    ("pgdn", 0x22, true),
    ("end", 0x23, true),
    ("home", 0x24, true),
    ("left", 0x25, true),
    ("up", 0x26, true),
    ("right", 0x27, true),
    ("down", 0x28, true),
    ("printscreen", 0x2C, true),
    ("prtsc", 0x2C, true),
    ("insert", 0x2D, true),
    ("ins", 0x2D, true),
    ("delete", 0x2E, true),
    ("del", 0x2E, true),
    ("rwin", 0x5C, true),
    ("apps", 0x5D, true),
    ("contextmenu", 0x5D, true),
    ("numpad0", 0x60, false),
    ("numpad1", 0x61, false),
    ("numpad2", 0x62, false),
    ("numpad3", 0x63, false),
    ("numpad4", 0x64, false),
    ("numpad5", 0x65, false),
    ("numpad6", 0x66, false),
    ("numpad7", 0x67, false),
    ("numpad8", 0x68, false),
    ("numpad9", 0x69, false),
    ("multiply", 0x6A, false),
    ("add", 0x6B, false),
    ("subtract", 0x6D, false),
    ("decimal", 0x6E, false),
    ("divide", 0x6F, true),
    ("numlock", 0x90, true),
    ("scrolllock", 0x91, false),
    ("rshift", 0xA1, false),
    ("rctrl", 0xA3, true),
    ("ralt", 0xA5, true),
    ("altgr", 0xA5, true),
    ("browserback", 0xA6, true),
    ("browserforward", 0xA7, true),
    ("volumemute", 0xAD, true),
    ("volumedown", 0xAE, true),
    ("volumeup", 0xAF, true),
    ("medianext", 0xB0, true),
    ("mediaprev", 0xB1, true),
    ("mediastop", 0xB2, true),
    ("playpause", 0xB3, true),
    ("mediaplaypause", 0xB3, true),
    // OEM keys that shortcuts name by position rather than by character.
    ("plus", 0xBB, false),
    ("equals", 0xBB, false),
    ("comma", 0xBC, false),
    ("minus", 0xBD, false),
    ("period", 0xBE, false),
];

/// Virtual keys that need `KEYEVENTF_EXTENDEDKEY` regardless of what the layout reports.
pub fn is_extended_vk(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2C | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5 | 0xA6..=0xB7)
}

fn named(name: &str) -> Option<u16> {
    if let Some(n) = name.strip_prefix('f').and_then(|d| d.parse::<u16>().ok())
        && (1..=24).contains(&n)
    {
        return Some(0x6F + n);
    }
    // The canonical form of a key with no name ("vk0xba"), so a resolved chord reads back as itself.
    if let Some(v) = name.strip_prefix("vk0x").and_then(|h| u16::from_str_radix(h, 16).ok())
        && (0x01..=0xFE).contains(&v)
    {
        return Some(v);
    }
    NAMED.iter().find(|(n, _, _)| *n == name).map(|(_, vk, _)| *vk)
}

fn key_name(vk: u16) -> String {
    if (0x70..=0x87).contains(&vk) {
        return format!("f{}", vk - 0x6F);
    }
    match vk {
        0x10 => "shift".into(),
        0x11 => "ctrl".into(),
        0x12 => "alt".into(),
        0x5B => "win".into(),
        0x30..=0x39 | 0x41..=0x5A => ((vk as u8) as char).to_ascii_lowercase().to_string(),
        _ => NAMED
            .iter()
            .find(|(_, v, _)| *v == vk)
            .map(|(n, _, _)| n.to_string())
            .unwrap_or_else(|| format!("vk{vk:#04x}")),
    }
}

/// Parse a chord such as "ctrl+s", "alt+f4", "win+left", "ctrl+shift+esc", "f5", "shift+tab",
/// "ctrl++" or "ctrl+plus". Names are case-insensitive.
pub fn parse_chord(s: &str) -> Result<Chord, String> {
    let lower = s.trim().to_lowercase();
    if lower.is_empty() {
        return Err("empty chord".into());
    }
    // A trailing "+" after a separator is the plus key itself ("ctrl++").
    let mut tokens: Vec<String> = Vec::new();
    let (body, plus_key) = match lower.strip_suffix("++") {
        Some(rest) => (rest.to_string(), true),
        None if lower == "+" => (String::new(), true),
        None => (lower.clone(), false),
    };
    if !body.is_empty() {
        for t in body.split('+') {
            let t = t.trim();
            if t.is_empty() {
                return Err(format!("empty key name in chord {s:?}"));
            }
            tokens.push(t.to_string());
        }
    }
    if plus_key {
        tokens.push("+".into());
    }
    let last = tokens.pop().ok_or_else(|| format!("no key in chord {s:?}"))?;
    let mut mods = Vec::new();
    for t in &tokens {
        let m = Modifier::parse(t).ok_or_else(|| format!("{t:?} is not a modifier (ctrl, alt, shift, win) in chord {s:?}"))?;
        if !mods.contains(&m) {
            mods.push(m);
        }
    }
    mods.sort();
    let key = if let Some(m) = Modifier::parse(&last) {
        KeySpec::Vk(m.vk())
    } else if let Some(vk) = named(&last) {
        KeySpec::Vk(vk)
    } else {
        let mut chars = last.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_ascii_alphanumeric() => KeySpec::Vk(c.to_ascii_uppercase() as u16),
            (Some(c), None) => KeySpec::Char(c),
            _ => return Err(format!("unknown key {last:?} in chord {s:?}")),
        }
    };
    let chord = Chord { mods, key };
    if chord.has(Modifier::Ctrl) && chord.has(Modifier::Alt) && chord.key == KeySpec::Vk(0x2E) {
        return Err("ctrl+alt+delete is the secure attention sequence and cannot be injected".into());
    }
    Ok(chord)
}

impl Chord {
    pub fn has(&self, m: Modifier) -> bool {
        self.mods.contains(&m)
    }

    pub fn is_vk(&self, vk: u16) -> bool {
        self.key == KeySpec::Vk(vk)
    }

    /// Only these modifiers (in any order) and this key.
    fn exactly(&self, mods: &[Modifier], vk: u16) -> bool {
        self.is_vk(vk) && self.mods.len() == mods.len() && mods.iter().all(|m| self.has(*m))
    }

    /// The chord as the keys that will physically go down: a character key becomes its virtual key
    /// on `layout`, with the shift, ctrl or alt that character needs ("?" is shift+vk0xbf on US).
    /// Classifying this, not the text the caller wrote, is what tells "ctrl+?" is a shift chord.
    pub fn effective(&self, layout: &dyn Layout) -> Result<Chord, String> {
        let KeySpec::Char(c) = self.key else { return Ok(self.clone()) };
        let (vk, state) = layout
            .vk_for_char(c)
            .ok_or_else(|| format!("the current keyboard layout has no key for {c:?}"))?;
        let mut mods = self.mods.clone();
        for (bit, m) in [(1u8, Modifier::Shift), (2, Modifier::Ctrl), (4, Modifier::Alt)] {
            if state & bit != 0 && !mods.contains(&m) {
                mods.push(m);
            }
        }
        mods.sort();
        Ok(Chord {
            mods,
            key: KeySpec::Vk(vk),
        })
    }

    /// Canonical text form, e.g. "ctrl+shift+esc".
    pub fn canonical(&self) -> String {
        let mut parts: Vec<String> = self.mods.iter().map(|m| m.name().to_string()).collect();
        parts.push(match self.key {
            KeySpec::Vk(vk) => key_name(vk),
            KeySpec::Char(c) => c.to_string(),
        });
        parts.join("+")
    }

    /// The crate's default judgement of whether this chord is consequential.
    pub fn consequence(&self) -> Option<Consequence> {
        use Modifier::*;
        let win = self.has(Win) || self.is_vk(0x5B) || self.is_vk(0x5C);
        if self.has(Win) && self.is_vk(0x4C) {
            return Some(Consequence::LocksSession);
        }
        // ctrl+alt+y/n (approve, deny), r (resume), backspace (stop), space and t (voice pop-up).
        if self.has(Ctrl) && self.has(Alt) && [0x59, 0x4E, 0x52, 0x08, 0x20, 0x54].iter().any(|vk| self.is_vk(*vk)) {
            return Some(Consequence::SkyclimbControl);
        }
        if (self.has(Ctrl) && self.is_vk(0x56)) || (self.has(Shift) && self.is_vk(0x2D)) {
            return Some(Consequence::Pastes);
        }
        if win {
            return Some(Consequence::Shell);
        }
        if self.exactly(&[Alt], 0x73) {
            return Some(Consequence::ClosesWindow);
        }
        if self.exactly(&[Ctrl], 0x57) || self.exactly(&[Ctrl], 0x73) || self.exactly(&[Ctrl, Shift], 0x57) {
            return Some(Consequence::ClosesTab);
        }
        if self.exactly(&[Ctrl], 0x51) {
            return Some(Consequence::Quits);
        }
        if self.is_vk(0x2E) {
            return Some(if self.has(Shift) {
                Consequence::DeletesPermanently
            } else {
                Consequence::Deletes
            });
        }
        if self.is_vk(0x0D) {
            return Some(if self.has(Ctrl) {
                Consequence::Submits
            } else {
                Consequence::MaySubmit
            });
        }
        if self.has(Alt) && (self.is_vk(0x09) || self.is_vk(0x1B)) {
            return Some(Consequence::SwitchesWindow);
        }
        if self.has(Ctrl) && self.is_vk(0x1B) {
            return Some(Consequence::Shell);
        }
        if self.mods.is_empty() && self.is_vk(0x20) {
            return Some(Consequence::Activates);
        }
        None
    }
}

/// Keyboard layout lookups, so chord resolution can be tested without a real layout.
pub trait Layout {
    /// `VkKeyScanExW`: virtual key plus shift state (bit 0 shift, bit 1 ctrl, bit 2 alt).
    fn vk_for_char(&self, c: char) -> Option<(u16, u8)>;
    /// `MapVirtualKeyExW(MAPVK_VK_TO_VSC_EX)`: scan code, with 0xE0 or 0xE1 in the high byte for
    /// extended keys, or 0 when the layout has no such key.
    fn scan_for_vk(&self, vk: u16) -> u16;
}

/// A fixed US English layout for tests and the dry-run backend.
pub struct UsLayout;

const US_SCANS: &[(u16, u16)] = &[
    (0x08, 0x0E),
    (0x09, 0x0F),
    (0x0D, 0x1C),
    (0x10, 0x2A),
    (0x11, 0x1D),
    (0x12, 0x38),
    (0x13, 0xE11D),
    (0x14, 0x3A),
    (0x1B, 0x01),
    (0x20, 0x39),
    (0x21, 0xE049),
    (0x22, 0xE051),
    (0x23, 0xE04F),
    (0x24, 0xE047),
    (0x25, 0xE04B),
    (0x26, 0xE048),
    (0x27, 0xE04D),
    (0x28, 0xE050),
    (0x2C, 0xE037),
    (0x2D, 0xE052),
    (0x2E, 0xE053),
    (0x5B, 0xE05B),
    (0x5C, 0xE05C),
    (0x5D, 0xE05D),
    (0x90, 0xE045),
    (0xBA, 0x27),
    (0xBB, 0x0D),
    (0xBC, 0x33),
    (0xBD, 0x0C),
    (0xBE, 0x34),
    (0xBF, 0x35),
    (0xC0, 0x29),
    (0xDB, 0x1A),
    (0xDC, 0x2B),
    (0xDD, 0x1B),
    (0xDE, 0x28),
];

const US_LETTER_SCANS: &[u16; 26] = &[
    0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F,
    0x11, 0x2D, 0x15, 0x2C,
];

impl Layout for UsLayout {
    fn vk_for_char(&self, c: char) -> Option<(u16, u8)> {
        let plain = "`1234567890-=[]\\;',./";
        let shifted = "~!@#$%^&*()_+{}|:\"<>?";
        let vk_of = |p: char| -> u16 {
            match p {
                '`' => 0xC0,
                '0'..='9' => p as u16,
                '-' => 0xBD,
                '=' => 0xBB,
                '[' => 0xDB,
                ']' => 0xDD,
                '\\' => 0xDC,
                ';' => 0xBA,
                '\'' => 0xDE,
                ',' => 0xBC,
                '.' => 0xBE,
                _ => 0xBF,
            }
        };
        if c.is_ascii_lowercase() {
            return Some((c.to_ascii_uppercase() as u16, 0));
        }
        if c.is_ascii_uppercase() {
            return Some((c as u16, 1));
        }
        if c == ' ' {
            return Some((0x20, 0));
        }
        if plain.contains(c) {
            return Some((vk_of(c), 0));
        }
        if let Some(i) = shifted.chars().position(|s| s == c) {
            let base = plain.chars().nth(i)?;
            return Some((vk_of(base), 1));
        }
        None
    }

    fn scan_for_vk(&self, vk: u16) -> u16 {
        match vk {
            0x41..=0x5A => US_LETTER_SCANS[(vk - 0x41) as usize],
            0x31..=0x39 => vk - 0x31 + 0x02,
            0x30 => 0x0B,
            0x70..=0x79 => vk - 0x70 + 0x3B,
            0x7A => 0x57,
            0x7B => 0x58,
            0x60..=0x69 => [0x52, 0x4F, 0x50, 0x51, 0x4B, 0x4C, 0x4D, 0x47, 0x48, 0x49][(vk - 0x60) as usize],
            _ => US_SCANS.iter().find(|(v, _)| *v == vk).map(|(_, s)| *s).unwrap_or(0),
        }
    }
}

/// One key of a resolved chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Stroke {
    pub vk: u16,
    pub scan: u16,
    pub extended: bool,
}

pub fn stroke(vk: u16, layout: &dyn Layout) -> Stroke {
    let raw = layout.scan_for_vk(vk);
    let extended = is_extended_vk(vk) || matches!(raw >> 8, 0xE0 | 0xE1);
    Stroke {
        vk,
        scan: raw & 0xFF,
        extended,
    }
}

/// Resolve a chord to strokes in press order (modifiers first). Character keys pick up the shift,
/// ctrl and alt the layout needs for that character (ctrl+alt is AltGr).
pub fn resolve(chord: &Chord, layout: &dyn Layout) -> Result<Vec<Stroke>, String> {
    let mut mods = chord.mods.clone();
    let vk = match chord.key {
        KeySpec::Vk(vk) => vk,
        KeySpec::Char(c) => {
            let (vk, state) = layout
                .vk_for_char(c)
                .ok_or_else(|| format!("the current keyboard layout has no key for {c:?}"))?;
            for (bit, m) in [(1u8, Modifier::Shift), (2, Modifier::Ctrl), (4, Modifier::Alt)] {
                if state & bit != 0 && !mods.contains(&m) {
                    mods.push(m);
                }
            }
            mods.sort();
            vk
        }
    };
    let mut out: Vec<Stroke> = mods.iter().filter(|m| m.vk() != vk).map(|m| stroke(m.vk(), layout)).collect();
    out.push(stroke(vk, layout));
    Ok(out)
}

/// Key-down events for the strokes, in order.
pub fn down_events(strokes: &[Stroke]) -> Vec<InputEvent> {
    strokes.iter().map(|s| InputEvent::key(s.vk, s.scan, s.extended, false)).collect()
}

/// Key-up events for the strokes, in reverse order.
pub fn up_events(strokes: &[Stroke]) -> Vec<InputEvent> {
    strokes
        .iter()
        .rev()
        .map(|s| InputEvent::key(s.vk, s.scan, s.extended, true))
        .collect()
}

/// Full press: downs then ups, sent as one batch so nothing stays down between them.
pub fn press_events(strokes: &[Stroke]) -> Vec<InputEvent> {
    let mut v = down_events(strokes);
    v.extend(up_events(strokes));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::kf;

    fn p(s: &str) -> Chord {
        parse_chord(s).unwrap()
    }

    #[test]
    fn effective_chords_show_the_keys_that_go_down() {
        // "ctrl+?" is ctrl+shift+/ on a US layout; "?" alone needs shift too.
        let e = p("ctrl+?").effective(&UsLayout).unwrap();
        assert_eq!(e.mods, vec![Modifier::Ctrl, Modifier::Shift]);
        assert_eq!(e.key, KeySpec::Vk(0xBF));
        assert_eq!(e.canonical(), "ctrl+shift+vk0xbf");
        // The canonical form parses back to the same chord, so the resolved chord can be sent as text.
        assert_eq!(p(&e.canonical()), e);
        assert_eq!(p("ctrl+a").effective(&UsLayout).unwrap(), p("ctrl+a"));
        assert!(p("ctrl+é").effective(&UsLayout).is_err());
    }

    #[test]
    fn parses_common_chords() {
        assert_eq!(
            p("ctrl+s"),
            Chord {
                mods: vec![Modifier::Ctrl],
                key: KeySpec::Vk(0x53)
            }
        );
        assert_eq!(
            p("Alt+F4"),
            Chord {
                mods: vec![Modifier::Alt],
                key: KeySpec::Vk(0x73)
            }
        );
        assert_eq!(
            p("win+left"),
            Chord {
                mods: vec![Modifier::Win],
                key: KeySpec::Vk(0x25)
            }
        );
        assert_eq!(
            p("ctrl+shift+esc"),
            Chord {
                mods: vec![Modifier::Ctrl, Modifier::Shift],
                key: KeySpec::Vk(0x1B)
            }
        );
        assert_eq!(p("shift+ctrl+esc"), p("ctrl+shift+esc"));
        assert_eq!(
            p("f5"),
            Chord {
                mods: vec![],
                key: KeySpec::Vk(0x74)
            }
        );
        assert_eq!(p("F24").key, KeySpec::Vk(0x87));
        assert_eq!(p("enter").key, KeySpec::Vk(0x0D));
        assert_eq!(
            p("shift+tab"),
            Chord {
                mods: vec![Modifier::Shift],
                key: KeySpec::Vk(0x09)
            }
        );
        assert_eq!(
            p("ctrl++"),
            Chord {
                mods: vec![Modifier::Ctrl],
                key: KeySpec::Char('+')
            }
        );
        assert_eq!(p("ctrl+plus").key, KeySpec::Vk(0xBB));
        assert_eq!(p("ctrl+/").key, KeySpec::Char('/'));
        assert_eq!(p("shift").key, KeySpec::Vk(0x10));
        assert_eq!(p("ctrl+alt+backspace").canonical(), "ctrl+alt+backspace");
        assert_eq!(p(" Control + 7 ").canonical(), "ctrl+7");
    }

    #[test]
    fn rejects_bad_chords() {
        for bad in [
            "",
            "ctrl+",
            "ctrl++s",
            "s+ctrl",
            "ctrl+nosuchkey",
            "hyper+a",
            "ctrl+alt+del",
            "ctrl+alt+delete",
            "f25",
        ] {
            assert!(parse_chord(bad).is_err(), "{bad} should fail");
        }
    }

    #[test]
    fn flags_consequential_chords() {
        let c = |s: &str| p(s).consequence();
        assert_eq!(c("alt+f4"), Some(Consequence::ClosesWindow));
        assert_eq!(c("ctrl+w"), Some(Consequence::ClosesTab));
        assert_eq!(c("ctrl+f4"), Some(Consequence::ClosesTab));
        assert_eq!(c("win+l"), Some(Consequence::LocksSession));
        assert_eq!(c("win+left"), Some(Consequence::Shell));
        assert_eq!(c("win"), Some(Consequence::Shell));
        assert_eq!(c("delete"), Some(Consequence::Deletes));
        assert_eq!(c("shift+delete"), Some(Consequence::DeletesPermanently));
        assert_eq!(c("ctrl+enter"), Some(Consequence::Submits));
        assert_eq!(c("enter"), Some(Consequence::MaySubmit));
        assert_eq!(c("alt+tab"), Some(Consequence::SwitchesWindow));
        assert_eq!(c("ctrl+shift+esc"), Some(Consequence::Shell));
        assert_eq!(c("ctrl+q"), Some(Consequence::Quits));
        for harmless in [
            "ctrl+s",
            "ctrl+a",
            "ctrl+c",
            "home",
            "shift+left",
            "f5",
            "esc",
            "ctrl+alt+w",
            "ctrl+shift+q",
        ] {
            assert_eq!(c(harmless), None, "{harmless}");
        }
    }

    #[test]
    fn resolves_with_scan_codes_and_extended_flags() {
        let s = resolve(&p("ctrl+s"), &UsLayout).unwrap();
        assert_eq!(
            s,
            vec![
                Stroke {
                    vk: 0x11,
                    scan: 0x1D,
                    extended: false
                },
                Stroke {
                    vk: 0x53,
                    scan: 0x1F,
                    extended: false
                }
            ]
        );
        let s = resolve(&p("shift+left"), &UsLayout).unwrap();
        assert_eq!(
            s[1],
            Stroke {
                vk: 0x25,
                scan: 0x4B,
                extended: true
            }
        );
        let s = resolve(&p("win+left"), &UsLayout).unwrap();
        assert_eq!(
            s[0],
            Stroke {
                vk: 0x5B,
                scan: 0x5B,
                extended: true
            }
        );
        // A character that needs shift on this layout gains shift.
        let s = resolve(&p("ctrl+?"), &UsLayout).unwrap();
        assert_eq!(s.iter().map(|k| k.vk).collect::<Vec<_>>(), vec![0x11, 0x10, 0xBF]);
        // A modifier used as the key is not pressed twice.
        let s = resolve(&p("ctrl+shift"), &UsLayout).unwrap();
        assert_eq!(s.iter().map(|k| k.vk).collect::<Vec<_>>(), vec![0x11, 0x10]);
        assert!(resolve(&p("ctrl+é"), &UsLayout).is_err());
    }

    #[test]
    fn press_events_are_downs_then_reverse_ups() {
        let s = resolve(&p("ctrl+shift+esc"), &UsLayout).unwrap();
        let ev = press_events(&s);
        let vks: Vec<(u16, bool)> = ev
            .iter()
            .map(|e| match e {
                InputEvent::Keyboard { vk, flags, .. } => (*vk, flags & kf::KEYUP != 0),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            vks,
            vec![
                (0x11, false),
                (0x10, false),
                (0x1B, false),
                (0x1B, true),
                (0x10, true),
                (0x11, true)
            ]
        );
    }

    #[test]
    fn paste_control_and_activation_chords() {
        for c in ["ctrl+v", "ctrl+shift+v", "ctrl+alt+v", "shift+insert"] {
            assert_eq!(p(c).consequence(), Some(Consequence::Pastes), "{c}");
        }
        for c in [
            "ctrl+alt+y",
            "ctrl+alt+n",
            "ctrl+alt+r",
            "ctrl+alt+backspace",
            "ctrl+alt+space",
            "ctrl+alt+t",
        ] {
            assert_eq!(p(c).consequence(), Some(Consequence::SkyclimbControl), "{c}");
        }
        assert_eq!(p("space").consequence(), Some(Consequence::Activates));
        assert_eq!(p("shift+space").consequence(), None);
        assert_eq!(p("ctrl+c").consequence(), None);
    }
}
