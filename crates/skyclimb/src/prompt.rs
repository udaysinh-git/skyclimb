//! The on-screen approval prompt: the target outlined in the danger colour with a label, and two
//! hotkeys (ctrl+alt+y allows, ctrl+alt+n denies) registered only while a request waits.
//!
//! A hotkey counts only when the raw input monitor saw Y or N go down on a real keyboard, with real
//! Ctrl and Alt held, within the last second and after the request was shown; each such press answers
//! one request. An injected ctrl+alt+y (from this process or any other program) is ignored.
//! Without the monitor the hotkeys are not registered at all and the label says to answer by voice.

use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::Duration;

use skyclimb_input::stop::hotkey_parts;
use skyclimb_input::sys::hotkey;
use skyclimb_overlay::{Anchor, AnnotOptions, Clear, Color, HighlightStyle, Overlay, Rect, Side, TextPos};

use crate::approve::Shared;
use crate::safety::{DeviceKeys, PROMPT_GROUP};

pub const ALLOW_CHORD: &str = "ctrl+alt+y";
pub const DENY_CHORD: &str = "ctrl+alt+n";

enum Msg {
    Show {
        id: u32,
        rect: Option<[i32; 4]>,
        question: String,
        ov: Option<Overlay>,
    },
    Done(u32),
}

#[derive(Clone)]
pub struct Prompts {
    tx: Sender<Msg>,
}

fn rect(r: [i32; 4]) -> Option<Rect> {
    (r[2] > r[0] && r[3] > r[1]).then_some(Rect {
        left: r[0],
        top: r[1],
        right: r[2],
        bottom: r[3],
    })
}

impl Prompts {
    /// `verified`: the raw input monitor runs, so real key presses can be told from injected ones.
    pub fn start(store: Shared, keys: Arc<DeviceKeys>, verified: bool) -> Prompts {
        let (tx, rx) = channel::<Msg>();
        let tx2 = tx.clone();
        let _ = thread::Builder::new().name("skyclimb-prompt".into()).spawn(move || {
            let mut hk: Option<hotkey::HotkeyThread> = None;
            let mut shown: Option<(u32, Overlay)> = None;
            // R5-8: the request whose question is on screen and since when. The hotkeys answer that
            // one only, and only with a key pressed after it appeared.
            let on_screen: Arc<std::sync::Mutex<Option<(u32, std::time::Instant)>>> = Arc::default();
            while let Ok(m) = rx.recv() {
                match m {
                    Msg::Show { id, rect: r, question, ov } => {
                        let mut note = String::new();
                        if verified && hk.is_none() {
                            let parts: Result<Vec<_>, _> = [ALLOW_CHORD, DENY_CHORD].iter().map(|c| hotkey_parts(c)).collect();
                            let (store, keys, tx, seen) = (store.clone(), keys.clone(), tx2.clone(), on_screen.clone());
                            let cb = Box::new(move |i: usize| {
                                let (vk, allow) = if i == 0 { (0x59u16, true) } else { (0x4Eu16, false) };
                                let Some((id, asked)) = hotkey_target(&store, &seen) else {
                                    eprintln!("skyclimb: ignored an approval hotkey: the question it would answer is not on screen");
                                    return;
                                };
                                // Raw input and WM_HOTKEY arrive on different threads; give raw input a moment.
                                let real = crate::keys::poll(Duration::from_millis(200), || {
                                    keys.take(vk, Duration::from_secs(1), asked).then_some(())
                                });
                                if real.is_none() {
                                    eprintln!("skyclimb: ignored an approval hotkey that did not come from a keyboard");
                                    return;
                                }
                                if store.lock().map(|mut s| s.decide(id, allow, "hotkey").is_ok()).unwrap_or(false) {
                                    crate::gating::approval_done(id, if allow { "approved" } else { "denied" });
                                    let _ = tx.send(Msg::Done(id));
                                }
                            });
                            match parts {
                                Ok(p) => match hotkey::spawn(p, cb) {
                                    Ok(t) => hk = Some(t),
                                    Err((_, taken, e)) => {
                                        note = if taken {
                                            " (hotkeys taken: answer by voice)".into()
                                        } else {
                                            format!(" (hotkeys failed: {e})")
                                        };
                                        eprintln!("skyclimb: approval hotkeys unavailable{note}");
                                    }
                                },
                                Err(e) => eprintln!("skyclimb: approval hotkeys: {e}"),
                            }
                        }
                        let label = if verified && hk.is_some() {
                            format!("{question} Ctrl+Alt+Y to allow, Ctrl+Alt+N to deny")
                        } else {
                            format!("{question} Answer with the voice pop-up{note}")
                        };
                        if let Some((_, old)) = shown.take() {
                            let _ = old.clear(Clear::Group(PROMPT_GROUP.into()));
                        }
                        if let Ok(mut s) = on_screen.lock() {
                            *s = None;
                        }
                        if let Some(ov) = ov {
                            let opts = AnnotOptions::group(PROMPT_GROUP).color(Color::Danger);
                            let drawn = match r.and_then(rect) {
                                Some(rc) => {
                                    let _ = ov.highlight(rc, HighlightStyle::Pulse, opts.clone());
                                    ov.label(label, Anchor::Rect(rc), Side::Auto, opts).is_ok()
                                }
                                None => ov.box_text(label, TextPos::Caption(None), opts).is_ok(),
                            };
                            if drawn && let Ok(mut s) = on_screen.lock() {
                                *s = Some((id, std::time::Instant::now()));
                            }
                            shown = Some((id, ov));
                        }
                    }
                    Msg::Done(id) => {
                        if let Some((sid, ov)) = &shown
                            && *sid == id
                        {
                            let _ = ov.clear(Clear::Group(PROMPT_GROUP.into()));
                            shown = None;
                        }
                        if let Ok(mut s) = on_screen.lock()
                            && s.is_some_and(|(sid, _)| sid == id)
                        {
                            *s = None;
                        }
                        if store.lock().map(|s| s.waiting().is_none()).unwrap_or(true) {
                            hk = None; // unregisters
                        }
                    }
                }
            }
        });
        Prompts { tx }
    }

    pub fn show(&self, id: u32, rect: Option<[i32; 4]>, question: String, ov: Option<Overlay>) {
        let _ = self.tx.send(Msg::Show { id, rect, question, ov });
    }

    /// A request was decided elsewhere (the control pipe) or went void.
    pub fn done(&self, id: u32) {
        let _ = self.tx.send(Msg::Done(id));
    }
}

/// R5-8: the request an approval hotkey answers: the one whose question the overlay drew, while it
/// is still the one waiting, with the time it appeared (a key pressed before that does not count).
fn hotkey_target(store: &Shared, on_screen: &std::sync::Mutex<Option<(u32, std::time::Instant)>>) -> Option<(u32, std::time::Instant)> {
    let (id, drawn) = (*on_screen.lock().ok()?)?;
    let s = store.lock().ok()?;
    let r = s.get(id)?;
    (s.waiting() == Some(id)).then_some((id, drawn.max(r.asked)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r5_8_a_hotkey_answers_only_the_question_on_screen() {
        let store: Shared = Arc::default();
        let on_screen = std::sync::Mutex::new(None);
        let b = || crate::approve::Binding {
            win: crate::session::WinId {
                hwnd: 1,
                pid: 2,
                started: 3,
            },
            key: None,
            op: "click".into(),
            value: 0,
            detail: 0,
            context: 0,
            generation: 0,
        };
        let a = store.lock().unwrap().open(b(), "click A".into(), "button", "A");
        // Nothing drawn yet: no answer.
        assert!(hotkey_target(&store, &on_screen).is_none());
        let t = std::time::Instant::now();
        *on_screen.lock().unwrap() = Some((a, t));
        assert_eq!(hotkey_target(&store, &on_screen).map(|x| x.0), Some(a));
        // B opens before the overlay draws it: the hotkey answers neither A (no longer the one
        // waiting) nor B (not on screen).
        store.lock().unwrap().open(b(), "click B".into(), "button", "B");
        assert!(hotkey_target(&store, &on_screen).is_none());
    }
}
