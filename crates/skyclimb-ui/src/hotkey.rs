//! Hotkey chords in the pop-up's own syntax ("Ctrl+Alt+Space"), the same keys its `--hotkey`
//! parser accepts.

pub const MOD_ALT: u32 = 0x1;
pub const MOD_CONTROL: u32 = 0x2;
pub const MOD_SHIFT: u32 = 0x4;
pub const MOD_WIN: u32 = 0x8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Hotkey {
    /// MOD_* bits (no MOD_NOREPEAT).
    pub mods: u32,
    pub vk: u32,
}

/// Names of the keys the pop-up's parser knows, other than letters, digits and F1 to F24.
const NAMED: &[(u32, &str)] = &[
    (0x20, "Space"),
    (0x08, "Backspace"),
    (0x0D, "Enter"),
    (0x09, "Tab"),
    (0x1B, "Esc"),
    (0x13, "Pause"),
    (0x2D, "Insert"),
    (0x2E, "Delete"),
    (0x24, "Home"),
    (0x23, "End"),
    (0x21, "PageUp"),
    (0x22, "PageDown"),
];

impl Hotkey {
    pub fn parse(spec: &str) -> Result<Hotkey, String> {
        let mut mods = 0;
        let mut vk = None;
        for part in spec.split('+').map(|p| p.trim().to_ascii_lowercase()) {
            match part.as_str() {
                "ctrl" | "control" => mods |= MOD_CONTROL,
                "alt" => mods |= MOD_ALT,
                "shift" => mods |= MOD_SHIFT,
                "win" | "super" => mods |= MOD_WIN,
                key => {
                    let code = match key {
                        "back" => 0x08,
                        "return" => 0x0D,
                        "escape" => 0x1B,
                        "ins" => 0x2D,
                        "del" => 0x2E,
                        "pgup" => 0x21,
                        "pgdn" => 0x22,
                        k if k.len() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()) => k.to_ascii_uppercase().as_bytes()[0] as u32,
                        k if k.starts_with('f') && k[1..].parse::<u32>().is_ok_and(|n| (1..=24).contains(&n)) => {
                            0x6F + k[1..].parse::<u32>().unwrap_or(1)
                        }
                        k => match NAMED.iter().find(|(_, n)| n.eq_ignore_ascii_case(k)) {
                            Some((c, _)) => *c,
                            None => return Err(format!("unknown key '{k}'")),
                        },
                    };
                    if vk.replace(code).is_some() {
                        return Err("more than one key".into());
                    }
                }
            }
        }
        let vk = vk.ok_or("no key")?;
        if mods == 0 {
            return Err("needs Ctrl, Alt, Shift or Win".into());
        }
        Ok(Hotkey { mods, vk })
    }

    /// From a key press: `vk` and the modifiers held. Err when the key cannot be a hotkey.
    pub fn from_press(vk: u32, mods: u32) -> Result<Hotkey, &'static str> {
        if key_name(vk).is_none() {
            return Err("That key cannot be part of a hotkey");
        }
        if mods & 0xF == 0 {
            return Err("Hold Ctrl, Alt, Shift or Win with the key");
        }
        if mods & 0xF == MOD_SHIFT {
            return Err("Shift alone would block typing; add Ctrl or Alt");
        }
        Ok(Hotkey { mods: mods & 0xF, vk })
    }

    /// "Ctrl+Alt+Space".
    pub fn label(&self) -> String {
        let mut s = String::new();
        for (bit, name) in [(MOD_CONTROL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")] {
            if self.mods & bit != 0 {
                s.push_str(name);
                s.push('+');
            }
        }
        s.push_str(&key_name(self.vk).unwrap_or_else(|| format!("{:#x}", self.vk)));
        s
    }
}

/// The name for a virtual key, or None when it cannot be part of a hotkey.
pub fn key_name(vk: u32) -> Option<String> {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => Some((vk as u8 as char).to_string()),
        0x70..=0x87 => Some(format!("F{}", vk - 0x6F)),
        _ => NAMED.iter().find(|(c, _)| *c == vk).map(|(_, n)| n.to_string()),
    }
}

/// True for Shift, Ctrl, Alt and the Windows keys (left, right and generic codes).
pub fn is_modifier(vk: u32) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_label_round_trip() {
        for s in [
            "Ctrl+Alt+Space",
            "Ctrl+Alt+T",
            "Ctrl+Alt+Backspace",
            "Ctrl+Shift+F9",
            "Alt+Win+K",
            "Ctrl+PageDown",
        ] {
            assert_eq!(Hotkey::parse(s).unwrap().label(), s);
        }
        assert_eq!(Hotkey::parse("ctrl+alt+space").unwrap().label(), "Ctrl+Alt+Space");
        assert!(Hotkey::parse("Space").is_err());
        assert!(Hotkey::parse("Ctrl+Nope").is_err());
        assert!(Hotkey::parse("Ctrl+A+B").is_err());
    }

    #[test]
    fn presses_need_a_modifier_and_a_known_key() {
        assert_eq!(Hotkey::from_press(0x20, MOD_CONTROL | MOD_ALT).unwrap().label(), "Ctrl+Alt+Space");
        assert!(Hotkey::from_press(0x41, 0).is_err());
        assert!(Hotkey::from_press(0x41, MOD_SHIFT).is_err());
        assert!(Hotkey::from_press(0x25, MOD_CONTROL).is_err());
        assert!(is_modifier(0xA2) && !is_modifier(0x41));
    }
}
