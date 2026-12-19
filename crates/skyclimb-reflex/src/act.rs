//! Actions a program sends, and the [`Actuator`] that sends them. [`InjectorActuator`] drives
//! skyclimb's guarded injector (`skyclimb-input`), so every send passes its stop check, policy,
//! foreground and focus guard, as the engine's own sends do.

use crate::lang::{Btn, ElemRef};
use crate::sense::Scope;
use crate::value::Rect;
use skyclimb_input::{Button, GestureSpec, Injector, Outcome, Point, RefuseReason, Status, Target, TypeOptions};

/// The field an action writes into, as the program resolved it.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldTarget {
    pub query: ElemRef,
    /// The element's ref when known.
    pub r: Option<u64>,
    /// Screen pixels.
    pub rect: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Press {
        chord: String,
        field: Option<FieldTarget>,
    },
    Down(String),
    Up(String),
    Type {
        text: String,
        field: Option<FieldTarget>,
    },
    /// Screen pixels.
    Click {
        at: (i32, i32),
        button: Btn,
        count: u32,
    },
    Move {
        at: (i32, i32),
    },
    Scroll {
        at: (i32, i32),
        dx: i32,
        dy: i32,
    },
    Gesture(GestureSpec),
    /// Caret `index` grapheme steps into the field, then `select` steps selected. `expect`: the
    /// text the selection must hold (the actuator re-reads the field when it can and refuses on a
    /// mismatch, so a stale index never deletes the wrong character).
    Caret {
        field: FieldTarget,
        index: usize,
        select: usize,
        expect: Option<String>,
    },
}

impl Act {
    pub fn short(&self) -> String {
        match self {
            Act::Press { chord, .. } => format!("press {chord}"),
            Act::Down(c) => format!("down {c}"),
            Act::Up(c) => format!("up {c}"),
            Act::Type { text, .. } => format!("type {}", crate::value::clip(text, 20)),
            Act::Click { at, .. } => format!("click {},{}", at.0, at.1),
            Act::Move { at } => format!("move {},{}", at.0, at.1),
            Act::Scroll { dx, dy, .. } => format!("scroll {dx},{dy}"),
            Act::Gesture(g) => format!("gesture {} ms", g.duration_ms),
            Act::Caret { index, select, .. } => format!("caret {index}+{select}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActError {
    /// The user's STOP: every program ends.
    Stopped,
    /// The user is busy (typing, holding a key) or the window is not in front: pause, retry later.
    Busy(String),
    /// Refused for a reason that will not go away by waiting.
    Refused(String),
}

pub trait Actuator: Send {
    fn act(&mut self, scope: &Scope, a: &Act) -> Result<(), ActError>;
}

/// Where keyboard focus is relative to a field an action writes into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// Focus is on the field.
    Ready,
    /// Focus is elsewhere in the window: click the field's centre first.
    ClickFirst,
}

/// Engine hooks the injector cannot do alone: focus the field (UIA SetFocus or a click) and check
/// it is no password field; re-read a field to confirm `expect`; check what is under a point
/// (never one of skyclimb's own windows).
pub trait FieldHooks: Send {
    /// Ok(Focus::Ready) when focus is on the field, Ok(Focus::ClickFirst) when the field should be
    /// clicked first, Err to refuse (a password field, a field gone).
    fn focus(&mut self, scope: &Scope, field: &FieldTarget) -> Result<Focus, String>;
    /// The field's value now, when it can be read (never for password fields).
    fn read(&mut self, scope: &Scope, field: &FieldTarget) -> Option<String>;
    fn point_ok(&mut self, scope: &Scope, at: (i32, i32)) -> Result<(), String>;
}

/// Hooks that allow everything (tests and the dry run).
pub struct NoHooks;

impl FieldHooks for NoHooks {
    fn focus(&mut self, _: &Scope, _: &FieldTarget) -> Result<Focus, String> {
        Ok(Focus::Ready)
    }
    fn read(&mut self, _: &Scope, _: &FieldTarget) -> Option<String> {
        None
    }
    fn point_ok(&mut self, _: &Scope, _: (i32, i32)) -> Result<(), String> {
        Ok(())
    }
}

pub struct InjectorActuator<H: FieldHooks> {
    pub inj: Injector,
    pub hooks: H,
}

fn button(b: Btn) -> Button {
    match b {
        Btn::Left => Button::Left,
        Btn::Right => Button::Right,
        Btn::Middle => Button::Middle,
    }
}

/// An injector outcome in the runtime's terms.
pub fn outcome(o: Outcome) -> Result<(), ActError> {
    match o.status {
        Status::Done => Ok(()),
        Status::Stopped => Err(ActError::Stopped),
        Status::Refused(r) | Status::Partial { reason: r, .. } => Err(match r {
            RefuseReason::UserActive { .. } | RefuseReason::ModifiersDown { .. } => ActError::Busy(why(&r)),
            RefuseReason::WrongForeground { .. } | RefuseReason::NoForeground | RefuseReason::WrongFocus { .. } => ActError::Busy(why(&r)),
            _ => ActError::Refused(why(&r)),
        }),
    }
}

fn why(r: &RefuseReason) -> String {
    match r {
        RefuseReason::UserActive { ms_ago, .. } => format!("the user is active ({ms_ago} ms ago)"),
        RefuseReason::ModifiersDown { .. } => "the user holds a modifier key".into(),
        RefuseReason::WrongForeground { .. } | RefuseReason::NoForeground => "the window is not in front".into(),
        RefuseReason::WrongFocus { .. } => "focus is elsewhere".into(),
        RefuseReason::PointNotOnTarget { .. } => "another window covers the point".into(),
        RefuseReason::PointOffScreen { x, y } => format!("point {x},{y} is off screen"),
        RefuseReason::SecureDesktop => "the input desktop is not ours".into(),
        RefuseReason::Policy { message } => message.clone(),
        o => format!("{o:?}").to_lowercase(),
    }
}

impl<H: FieldHooks> InjectorActuator<H> {
    pub fn new(mut inj: Injector, hooks: H) -> Self {
        // A reflex moves the pointer on purpose; putting it back would undo `move`.
        inj.set_restore_pointer(false);
        InjectorActuator { inj, hooks }
    }

    fn target(&mut self, scope: &Scope) {
        let t = match scope.window {
            Some(w) => Target::Window(w as isize),
            None => Target::Any,
        };
        self.inj.set_target(t);
    }

    fn field(&mut self, scope: &Scope, f: &Option<FieldTarget>) -> Result<(), ActError> {
        if let Some(f) = f {
            self.focus(scope, f)?;
        }
        Ok(())
    }

    /// Focus on the field, clicking its centre when focus is elsewhere.
    fn focus(&mut self, scope: &Scope, f: &FieldTarget) -> Result<(), ActError> {
        match self.hooks.focus(scope, f).map_err(ActError::Refused)? {
            Focus::Ready => Ok(()),
            Focus::ClickFirst => {
                let p = self.point(scope, f.rect.center())?;
                outcome(self.inj.click(p, Button::Left, 1))
            }
        }
    }

    fn point(&mut self, scope: &Scope, at: (i32, i32)) -> Result<Point, ActError> {
        self.hooks.point_ok(scope, at).map_err(ActError::Refused)?;
        Ok(Point::new(at.0, at.1))
    }
}

impl<H: FieldHooks> Actuator for InjectorActuator<H> {
    fn act(&mut self, scope: &Scope, a: &Act) -> Result<(), ActError> {
        self.target(scope);
        // Each call samples the stop generation itself: a STOP at any time ends the next send.
        self.inj.pin_generation(None);
        match a {
            Act::Press { chord, field } => {
                self.field(scope, field)?;
                outcome(self.inj.press(chord))
            }
            Act::Down(c) => outcome(self.inj.hold(c)),
            Act::Up(c) => outcome(self.inj.release(c)),
            Act::Type { text, field } => {
                self.field(scope, field)?;
                outcome(self.inj.type_text(text, &TypeOptions::default()))
            }
            Act::Click { at, button: b, count } => {
                let p = self.point(scope, *at)?;
                outcome(self.inj.click(p, button(*b), *count))
            }
            Act::Move { at } => {
                let p = self.point(scope, *at)?;
                outcome(self.inj.move_to(p))
            }
            Act::Scroll { at, dx, dy } => {
                let p = self.point(scope, *at)?;
                outcome(self.inj.scroll(p, *dx, *dy))
            }
            Act::Gesture(g) => outcome(self.inj.gesture(g)),
            Act::Caret {
                field,
                index,
                select,
                expect,
            } => {
                self.focus(scope, field)?;
                if let (Some(want), Some(now)) = (expect, self.hooks.read(scope, field)) {
                    let cl = skyclimb_input::text::clusters(&now);
                    let chars: Vec<char> = now.chars().collect();
                    let got: String = cl.iter().skip(*index).take(*select).flat_map(|r| chars[r.clone()].iter()).collect();
                    if &got != want {
                        return Err(ActError::Refused(format!(
                            "the field changed: \"{got}\" at {index}, not \"{want}\""
                        )));
                    }
                }
                outcome(self.inj.caret(*index, *select))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Frame;
    use skyclimb_input::StopSignal;

    struct Reads(String);

    impl FieldHooks for Reads {
        fn focus(&mut self, _: &Scope, _: &FieldTarget) -> Result<Focus, String> {
            Ok(Focus::Ready)
        }
        fn read(&mut self, _: &Scope, _: &FieldTarget) -> Option<String> {
            Some(self.0.clone())
        }
        fn point_ok(&mut self, _: &Scope, at: (i32, i32)) -> Result<(), String> {
            if at.0 > 1000 {
                Err("over skyclimb's own window".into())
            } else {
                Ok(())
            }
        }
    }

    fn scope() -> Scope {
        // The dry run's desktop has window 1 in front with focus 2.
        Scope::window(1, "w1", Frame::default())
    }

    fn field() -> FieldTarget {
        FieldTarget {
            query: ElemRef::Ref(5),
            r: Some(5),
            rect: Rect::new(0, 0, 100, 20),
        }
    }

    #[test]
    fn sends_through_the_dry_run_injector() {
        let (inj, log) = Injector::dry_run();
        let mut a = InjectorActuator::new(inj, Reads("ab🔥c".into()));
        let s = scope();
        a.act(
            &s,
            &Act::Press {
                chord: "space".into(),
                field: None,
            },
        )
        .unwrap();
        a.act(
            &s,
            &Act::Click {
                at: (50, 60),
                button: Btn::Left,
                count: 1,
            },
        )
        .unwrap();
        a.act(
            &s,
            &Act::Caret {
                field: field(),
                index: 2,
                select: 1,
                expect: Some("🔥".into()),
            },
        )
        .unwrap();
        let n = log.lock().unwrap().batches.len();
        assert!(n >= 3, "{n} batches");
        // A stale index is refused before any key goes out.
        let before = log.lock().unwrap().batches.len();
        let e = a
            .act(
                &s,
                &Act::Caret {
                    field: field(),
                    index: 1,
                    select: 1,
                    expect: Some("🔥".into()),
                },
            )
            .unwrap_err();
        assert!(matches!(e, ActError::Refused(m) if m.contains("changed")));
        assert_eq!(log.lock().unwrap().batches.len(), before);
        // The point hook guards clicks.
        let e = a
            .act(
                &s,
                &Act::Click {
                    at: (1500, 10),
                    button: Btn::Left,
                    count: 1,
                },
            )
            .unwrap_err();
        assert!(matches!(e, ActError::Refused(_)));
    }

    #[test]
    fn stop_and_wrong_window_map_to_runtime_errors() {
        let (mut inj, log) = Injector::dry_run();
        let stop = StopSignal::new();
        inj.set_stop(stop.clone());
        let mut a = InjectorActuator::new(inj, NoHooks);
        // Window 9 is not in front in the dry run: a pause, not a failure.
        let other = Scope::window(9, "w9", Frame::default());
        let e = a
            .act(
                &other,
                &Act::Press {
                    chord: "space".into(),
                    field: None,
                },
            )
            .unwrap_err();
        assert!(matches!(e, ActError::Busy(_)), "{e:?}");
        stop.trip(skyclimb_input::StopSource::Programmatic);
        let e = a
            .act(
                &scope(),
                &Act::Press {
                    chord: "space".into(),
                    field: None,
                },
            )
            .unwrap_err();
        assert_eq!(e, ActError::Stopped);
        assert!(log.lock().unwrap().batches.is_empty());
    }
}
