//! The check that runs immediately before every chunk of input.

use crate::Hwnd;
use crate::mouse::Point;
use crate::takeover::{ActivityKind, UserInput};
use serde::Serialize;
use std::time::Duration;

/// Where input is allowed to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// Whatever is in the foreground. Still refuses on the secure desktop, for higher integrity
    /// targets and while the user is active.
    Any,
    /// This top-level window must be the foreground window. Mouse points must hit it.
    Window(Hwnd),
    /// As `Window`, and keyboard focus must be on `control` (a child of `window`, or the window).
    Focus { window: Hwnd, control: Hwnd },
}

impl Target {
    pub fn window(&self) -> Option<Hwnd> {
        match *self {
            Target::Any => None,
            Target::Window(w) | Target::Focus { window: w, .. } => Some(w),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardKind {
    Keyboard,
    Mouse,
}

#[derive(Clone, Debug, Serialize)]
pub struct GuardConfig {
    /// Refuse when real user input happened within this many milliseconds (needs an attached
    /// `TakeoverMonitor`; without one this check cannot run and is skipped).
    pub quiet_ms: u64,
    /// Refuse when the target process runs at a higher integrity level than this process
    /// (SendInput into it would be dropped silently by UIPI).
    pub check_integrity: bool,
    /// What to do when the target's integrity level cannot be read (protected processes).
    pub allow_unknown_integrity: bool,
    /// Refuse keyboard input while ctrl, alt, shift or win is down and this crate did not press it
    /// (the user is holding it, and typed text would turn into shortcuts).
    pub refuse_foreign_modifiers: bool,
    /// For mouse input with a window target, the point must be over that window (not covered).
    pub check_point_owner: bool,
}

impl Default for GuardConfig {
    fn default() -> Self {
        GuardConfig {
            quiet_ms: 250,
            check_integrity: true,
            allow_unknown_integrity: false,
            refuse_foreign_modifiers: true,
            check_point_owner: true,
        }
    }
}

/// State of the desktop at one instant, filled by the backend.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    /// False on the secure desktop (UAC prompt, lock screen, ctrl+alt+del screen) or when this
    /// process cannot open the input desktop.
    pub input_desktop: bool,
    /// Root of the foreground window, if any.
    pub foreground: Option<Hwnd>,
    /// Keyboard focus in the foreground thread (GetGUIThreadInfo).
    pub focus: Option<Hwnd>,
    /// Integrity RID of the foreground process (0x2000 medium, 0x3000 high, 0x4000 system), None
    /// when unreadable.
    pub foreground_integrity: Option<u32>,
    pub own_integrity: u32,
    /// Modifier virtual keys that are down and were not pressed by this crate.
    pub foreign_modifiers: Vec<u16>,
    /// Root window under the mouse point, when a point was asked for.
    pub point_owner: Option<Hwnd>,
}

/// Why an operation did not run (or stopped part way).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum RefuseReason {
    SecureDesktop,
    NoForeground,
    WrongForeground {
        expected: Hwnd,
        actual: Hwnd,
    },
    WrongFocus {
        expected: Hwnd,
        actual: Hwnd,
    },
    PointNotOnTarget {
        expected: Hwnd,
        actual: Hwnd,
    },
    PointOffScreen {
        x: i32,
        y: i32,
    },
    UserActive {
        kind: ActivityKind,
        ms_ago: u64,
    },
    HigherIntegrity {
        target: u32,
        ours: u32,
    },
    UnknownIntegrity,
    ModifiersDown {
        vks: Vec<u16>,
    },
    Policy {
        message: String,
    },
    /// SendInput inserted fewer events than requested: UIPI, a blocked input queue, or the input
    /// desktop changed under us.
    Blocked {
        requested: usize,
        inserted: usize,
        error: String,
    },
    Invalid {
        message: String,
    },
    Clipboard {
        message: String,
    },
}

/// Decide whether input may go out now. Pure, so every rule is unit tested.
pub fn evaluate(
    target: &Target,
    cfg: &GuardConfig,
    snap: &Snapshot,
    kind: GuardKind,
    last_user: Option<UserInput>,
    point: Option<Point>,
) -> Result<(), RefuseReason> {
    if !snap.input_desktop {
        return Err(RefuseReason::SecureDesktop);
    }
    if let Some(u) = last_user {
        let ago = u.at.elapsed();
        if ago < Duration::from_millis(cfg.quiet_ms) {
            return Err(RefuseReason::UserActive {
                kind: u.kind,
                ms_ago: ago.as_millis() as u64,
            });
        }
    }
    let fg = snap.foreground;
    if let Some(want) = target.window() {
        match fg {
            None => return Err(RefuseReason::NoForeground),
            Some(actual) if actual != want => return Err(RefuseReason::WrongForeground { expected: want, actual }),
            _ => {}
        }
    } else if fg.is_none() && kind == GuardKind::Keyboard {
        return Err(RefuseReason::NoForeground);
    }
    if let (Target::Focus { control, .. }, GuardKind::Keyboard) = (target, kind) {
        let actual = snap.focus.unwrap_or(0);
        if actual != *control {
            return Err(RefuseReason::WrongFocus {
                expected: *control,
                actual,
            });
        }
    }
    if cfg.check_integrity && fg.is_some() {
        match snap.foreground_integrity {
            Some(t) if t > snap.own_integrity => {
                return Err(RefuseReason::HigherIntegrity {
                    target: t,
                    ours: snap.own_integrity,
                });
            }
            None if !cfg.allow_unknown_integrity => return Err(RefuseReason::UnknownIntegrity),
            _ => {}
        }
    }
    if kind == GuardKind::Keyboard && cfg.refuse_foreign_modifiers && !snap.foreign_modifiers.is_empty() {
        return Err(RefuseReason::ModifiersDown {
            vks: snap.foreign_modifiers.clone(),
        });
    }
    if kind == GuardKind::Mouse
        && cfg.check_point_owner
        && point.is_some()
        && let Some(want) = target.window()
    {
        let actual = snap.point_owner.unwrap_or(0);
        if actual != want {
            return Err(RefuseReason::PointNotOnTarget { expected: want, actual });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn ok_snap() -> Snapshot {
        Snapshot {
            input_desktop: true,
            foreground: Some(100),
            focus: Some(101),
            foreground_integrity: Some(0x2000),
            own_integrity: 0x2000,
            foreign_modifiers: vec![],
            point_owner: Some(100),
        }
    }

    const FOCUS: Target = Target::Focus { window: 100, control: 101 };

    fn eval(t: Target, s: &Snapshot, k: GuardKind) -> Result<(), RefuseReason> {
        evaluate(&t, &GuardConfig::default(), s, k, None, Some(Point::new(5, 5)))
    }

    #[test]
    fn passes_when_everything_matches() {
        assert_eq!(eval(FOCUS, &ok_snap(), GuardKind::Keyboard), Ok(()));
        assert_eq!(eval(FOCUS, &ok_snap(), GuardKind::Mouse), Ok(()));
        assert_eq!(eval(Target::Any, &ok_snap(), GuardKind::Keyboard), Ok(()));
    }

    #[test]
    fn refuses_wrong_foreground_focus_and_desktop() {
        let s = Snapshot {
            foreground: Some(7),
            ..ok_snap()
        };
        assert_eq!(
            eval(FOCUS, &s, GuardKind::Keyboard),
            Err(RefuseReason::WrongForeground { expected: 100, actual: 7 })
        );
        let s = Snapshot {
            focus: Some(55),
            ..ok_snap()
        };
        assert_eq!(
            eval(FOCUS, &s, GuardKind::Keyboard),
            Err(RefuseReason::WrongFocus { expected: 101, actual: 55 })
        );
        // Focus does not matter for mouse input or a plain window target.
        assert_eq!(eval(FOCUS, &s, GuardKind::Mouse), Ok(()));
        assert_eq!(eval(Target::Window(100), &s, GuardKind::Keyboard), Ok(()));
        let s = Snapshot {
            input_desktop: false,
            ..ok_snap()
        };
        assert_eq!(eval(Target::Any, &s, GuardKind::Keyboard), Err(RefuseReason::SecureDesktop));
        let s = Snapshot {
            foreground: None,
            ..ok_snap()
        };
        assert_eq!(eval(Target::Any, &s, GuardKind::Keyboard), Err(RefuseReason::NoForeground));
        assert_eq!(eval(Target::Window(100), &s, GuardKind::Mouse), Err(RefuseReason::NoForeground));
    }

    #[test]
    fn refuses_higher_or_unknown_integrity() {
        let s = Snapshot {
            foreground_integrity: Some(0x3000),
            ..ok_snap()
        };
        assert_eq!(
            eval(Target::Any, &s, GuardKind::Keyboard),
            Err(RefuseReason::HigherIntegrity {
                target: 0x3000,
                ours: 0x2000
            })
        );
        let s = Snapshot {
            foreground_integrity: None,
            ..ok_snap()
        };
        assert_eq!(eval(Target::Any, &s, GuardKind::Keyboard), Err(RefuseReason::UnknownIntegrity));
        let cfg = GuardConfig {
            allow_unknown_integrity: true,
            ..Default::default()
        };
        assert_eq!(evaluate(&Target::Any, &cfg, &s, GuardKind::Keyboard, None, None), Ok(()));
        // Lower integrity (AppContainer apps) is fine.
        let s = Snapshot {
            foreground_integrity: Some(0x1000),
            ..ok_snap()
        };
        assert_eq!(eval(Target::Any, &s, GuardKind::Keyboard), Ok(()));
    }

    #[test]
    fn refuses_during_user_activity_only_inside_quiet_period() {
        let recent = UserInput {
            kind: ActivityKind::Keyboard,
            at: Instant::now(),
        };
        let r = evaluate(&FOCUS, &GuardConfig::default(), &ok_snap(), GuardKind::Keyboard, Some(recent), None);
        assert!(matches!(
            r,
            Err(RefuseReason::UserActive {
                kind: ActivityKind::Keyboard,
                ..
            })
        ));
        let old = UserInput {
            kind: ActivityKind::MouseMove,
            at: Instant::now() - Duration::from_millis(400),
        };
        assert_eq!(
            evaluate(&FOCUS, &GuardConfig::default(), &ok_snap(), GuardKind::Keyboard, Some(old), None),
            Ok(())
        );
    }

    #[test]
    fn refuses_foreign_modifiers_for_keyboard_only() {
        let s = Snapshot {
            foreign_modifiers: vec![0x11],
            ..ok_snap()
        };
        assert_eq!(
            eval(FOCUS, &s, GuardKind::Keyboard),
            Err(RefuseReason::ModifiersDown { vks: vec![0x11] })
        );
        assert_eq!(eval(FOCUS, &s, GuardKind::Mouse), Ok(()));
    }

    #[test]
    fn refuses_points_covered_by_another_window() {
        let s = Snapshot {
            point_owner: Some(9),
            ..ok_snap()
        };
        assert_eq!(
            eval(FOCUS, &s, GuardKind::Mouse),
            Err(RefuseReason::PointNotOnTarget { expected: 100, actual: 9 })
        );
        assert_eq!(eval(Target::Any, &s, GuardKind::Mouse), Ok(()));
    }
}
