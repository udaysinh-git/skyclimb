//! The INPUT records this crate sends, in a plain form that the dry-run backend can store.

use serde::Serialize;

/// High 16 bits of every `dwExtraInfo` value this crate sends. The low 16 bits hold the low half of
/// the sending process id, so two skyclimb processes can still tell their events apart if needed.
pub const SIGNATURE_BASE: u32 = 0x5C1B_0000;
pub const SIGNATURE_MASK: u32 = 0xFFFF_0000;

/// The `dwExtraInfo` value attached to every event this process injects. Raw input reports it back
/// (truncated to 32 bits) in `RAWKEYBOARD::ExtraInformation` and `RAWMOUSE::ulExtraInformation`.
pub fn signature() -> usize {
    (SIGNATURE_BASE | (std::process::id() & 0xFFFF)) as usize
}

/// True when an extra-info value came from a skyclimb process.
pub fn is_skyclimb_signature(extra: u32) -> bool {
    extra & SIGNATURE_MASK == SIGNATURE_BASE
}

/// `KEYBDINPUT::dwFlags` bits.
pub mod kf {
    pub const EXTENDED: u32 = 0x1;
    pub const KEYUP: u32 = 0x2;
    pub const UNICODE: u32 = 0x4;
    pub const SCANCODE: u32 = 0x8;
}

/// `MOUSEINPUT::dwFlags` bits.
pub mod mf {
    pub const MOVE: u32 = 0x1;
    pub const LEFTDOWN: u32 = 0x2;
    pub const LEFTUP: u32 = 0x4;
    pub const RIGHTDOWN: u32 = 0x8;
    pub const RIGHTUP: u32 = 0x10;
    pub const MIDDLEDOWN: u32 = 0x20;
    pub const MIDDLEUP: u32 = 0x40;
    pub const XDOWN: u32 = 0x80;
    pub const XUP: u32 = 0x100;
    pub const WHEEL: u32 = 0x800;
    pub const HWHEEL: u32 = 0x1000;
    pub const MOVE_NOCOALESCE: u32 = 0x2000;
    pub const VIRTUALDESK: u32 = 0x4000;
    pub const ABSOLUTE: u32 = 0x8000;
    pub const ANY_DOWN: u32 = LEFTDOWN | RIGHTDOWN | MIDDLEDOWN | XDOWN;
}

/// One `INPUT` structure. `Keyboard` maps to `KEYBDINPUT`, `Mouse` to `MOUSEINPUT`; `time` is
/// always 0 (system time stamp) and `extra` is `dwExtraInfo`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    Keyboard {
        vk: u16,
        scan: u16,
        flags: u32,
        extra: usize,
    },
    Mouse {
        dx: i32,
        dy: i32,
        data: i32,
        flags: u32,
        extra: usize,
    },
}

impl InputEvent {
    pub fn key(vk: u16, scan: u16, extended: bool, up: bool) -> Self {
        let mut flags = 0;
        if extended {
            flags |= kf::EXTENDED;
        }
        if up {
            flags |= kf::KEYUP;
        }
        InputEvent::Keyboard {
            vk,
            scan,
            flags,
            extra: signature(),
        }
    }

    /// A `KEYEVENTF_UNICODE` packet for one UTF-16 code unit.
    pub fn unicode(unit: u16, up: bool) -> Self {
        let flags = kf::UNICODE | if up { kf::KEYUP } else { 0 };
        InputEvent::Keyboard {
            vk: 0,
            scan: unit,
            flags,
            extra: signature(),
        }
    }

    pub fn mouse(dx: i32, dy: i32, data: i32, flags: u32) -> Self {
        InputEvent::Mouse {
            dx,
            dy,
            data,
            flags,
            extra: signature(),
        }
    }

    pub fn is_key_up(&self) -> bool {
        matches!(self, InputEvent::Keyboard { flags, .. } if flags & kf::KEYUP != 0)
    }
}

/// Keys and buttons currently held down by a backend, in press order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Held {
    keys: Vec<HeldKey>,
    buttons: Vec<HeldButton>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
struct HeldKey {
    vk: u16,
    scan: u16,
    flags: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
struct HeldButton {
    up_flag: u32,
    data: i32,
}

fn up_for(down: u32) -> Option<u32> {
    match down {
        mf::LEFTDOWN => Some(mf::LEFTUP),
        mf::RIGHTDOWN => Some(mf::RIGHTUP),
        mf::MIDDLEDOWN => Some(mf::MIDDLEUP),
        mf::XDOWN => Some(mf::XUP),
        _ => None,
    }
}

impl Held {
    pub(crate) const fn new_const() -> Held {
        Held {
            keys: Vec::new(),
            buttons: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }

    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    pub fn button_count(&self) -> usize {
        self.buttons.len()
    }

    /// Virtual keys currently held (0 for Unicode packets).
    pub fn vks(&self) -> Vec<u16> {
        self.keys.iter().map(|k| k.vk).collect()
    }

    /// Update the held set with events that Windows actually inserted.
    pub fn apply(&mut self, events: &[InputEvent]) {
        for e in events {
            match *e {
                InputEvent::Keyboard { vk, scan, flags, .. } => {
                    let same = |k: &HeldKey| {
                        if flags & kf::UNICODE != 0 {
                            k.flags & kf::UNICODE != 0 && k.scan == scan
                        } else {
                            k.vk == vk
                        }
                    };
                    if flags & kf::KEYUP != 0 {
                        self.keys.retain(|k| !same(k));
                    } else if !self.keys.iter().any(same) {
                        self.keys.push(HeldKey {
                            vk,
                            scan,
                            flags: flags & (kf::EXTENDED | kf::UNICODE | kf::SCANCODE),
                        });
                    }
                }
                InputEvent::Mouse { flags, data, .. } => {
                    for bit in [mf::LEFTDOWN, mf::RIGHTDOWN, mf::MIDDLEDOWN, mf::XDOWN] {
                        let up = up_for(bit).unwrap_or(0);
                        if flags & bit != 0 && !self.buttons.iter().any(|b| b.up_flag == up && b.data == data) {
                            self.buttons.push(HeldButton { up_flag: up, data });
                        }
                        if flags & up != 0 {
                            self.buttons.retain(|b| !(b.up_flag == up && (up != mf::XUP || b.data == data)));
                        }
                    }
                }
            }
        }
    }

    /// Events that release everything held, buttons first, then keys in reverse press order.
    pub fn release_events(&self) -> Vec<InputEvent> {
        let mut out: Vec<InputEvent> = self
            .buttons
            .iter()
            .rev()
            .map(|b| InputEvent::mouse(0, 0, b.data, b.up_flag))
            .collect();
        out.extend(self.keys.iter().rev().map(|k| InputEvent::Keyboard {
            vk: k.vk,
            scan: k.scan,
            flags: k.flags | kf::KEYUP,
            extra: signature(),
        }));
        out
    }

    pub fn clear(&mut self) {
        self.keys.clear();
        self.buttons.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_is_recognised() {
        assert!(is_skyclimb_signature(signature() as u32));
        assert!(!is_skyclimb_signature(0));
        assert!(!is_skyclimb_signature(0xFF51_5000));
    }

    #[test]
    fn held_tracks_partial_chord_and_releases_in_reverse() {
        let ctrl_d = InputEvent::key(0x11, 0x1D, false, false);
        let s_d = InputEvent::key(0x53, 0x1F, false, false);
        let s_u = InputEvent::key(0x53, 0x1F, false, true);
        let ctrl_u = InputEvent::key(0x11, 0x1D, false, true);
        let all = [ctrl_d, s_d, s_u, ctrl_u];
        // Only the first two were inserted (UIPI or a blocked input queue).
        let mut h = Held::default();
        h.apply(&all[..2]);
        assert_eq!(h.vks(), vec![0x11, 0x53]);
        let rel = h.release_events();
        assert_eq!(rel, vec![s_u, ctrl_u]);
        h.apply(&rel);
        assert!(h.is_empty());
        // Whole chord inserted leaves nothing held.
        h.apply(&all);
        assert!(h.is_empty());
    }

    #[test]
    fn held_tracks_buttons_and_unicode() {
        let mut h = Held::default();
        h.apply(&[InputEvent::mouse(0, 0, 0, mf::LEFTDOWN), InputEvent::unicode(0xD83D, false)]);
        assert_eq!(h.button_count(), 1);
        assert_eq!(h.key_count(), 1);
        let rel = h.release_events();
        assert_eq!(rel[0], InputEvent::mouse(0, 0, 0, mf::LEFTUP));
        assert_eq!(rel[1], InputEvent::unicode(0xD83D, true));
        h.apply(&rel);
        assert!(h.is_empty());
    }
}
