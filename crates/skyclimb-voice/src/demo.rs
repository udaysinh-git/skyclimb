//! `skyclimb-voice --ui-demo`: shows the real pop-up window and walks it through its states with
//! made-up events. No microphone is opened, no Claude Code session or engine is started, and no
//! sound is played. Clicks on it are printed, never acted on. It ends by itself.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::app::Ev;
use crate::popup::{self, DemoView, PopupOpts};
use crate::sys::Hotkey;
use crate::ui::{Hit, Panel};

pub fn run(step_ms: u64) -> Result<(), String> {
    let (tx, rx) = mpsc::channel::<Ev>();
    // On the secondary monitor when there is one (the one at x = 2560), else the primary.
    let mons = popup::monitors();
    let second = mons.iter().find(|m| m.rect[0] == 2560).or_else(|| mons.iter().find(|m| !m.primary));
    let monitor = second.map(|m| m.name.clone());
    println!(
        "ui-demo on {}",
        second.map_or("the primary monitor".to_string(), |m| format!("{} at {:?}", m.name, m.rect))
    );
    // Clicks and keys on the demo window, printed only.
    let printer = std::thread::spawn(move || {
        for ev in rx {
            let what = match ev {
                Ev::Quit => {
                    println!("  window closed");
                    return;
                }
                Ev::Listen(c) => format!("listen {c:?}"),
                Ev::Cancel => "stop".into(),
                Ev::Toggle => "toggle".into(),
                Ev::Approve { yes, .. } => format!("approve {yes}"),
                Ev::Resume(g) => format!("resume g{g}"),
                Ev::Mode(g) => format!("mode guide={g}"),
                Ev::MicRefresh => "mic list opened".into(),
                Ev::MicPick { index, .. } => format!("mic row {index}"),
                _ => "other".into(),
            };
            println!("  event from the window: {what} (not acted on)");
        }
    });
    let toggle = Hotkey { mods: 0x4003, vk: 0x78 };
    // Every place the demo shows is on the chosen monitor.
    let on = monitor.clone().unwrap_or_default();
    let result = popup::run_popup(
        PopupOpts {
            toggle,
            toggle_label: "Ctrl+Alt+F9".into(),
            cancel: None,
            typing: None,
            keep_place: true,
            monitor,
            font: None,
            font_smoothing: None,
            no_hotkeys: false,
            tray: false,
            bar: popup::BarPrefs::fixed(),
        },
        tx,
        move |handle, _report| {
            std::thread::spawn(move || {
                let step = Duration::from_millis(step_ms);
                let now = Instant::now();
                let places = crate::shots::demo_places();
                for (i, (name, mut st, view)) in crate::shots::states(now).into_iter().enumerate() {
                    // The card's countdown runs from now, as it would for a real question.
                    if let Some(c) = st.card.as_mut() {
                        c.expires = Instant::now() + Duration::from_secs(47);
                    }
                    if st.thinking_since.is_some() {
                        st.thinking_since = Some(Instant::now() - Duration::from_secs(5));
                    }
                    let place = if view.top {
                        crate::settings::BarPlace {
                            align: view.align,
                            top: true,
                            fx: match view.align {
                                crate::ui::HAlign::Left => 0.0,
                                crate::ui::HAlign::Center => 0.5,
                                crate::ui::HAlign::Right => 1.0,
                            },
                            fy: 0.0,
                            monitor: on.clone(),
                        }
                    } else {
                        crate::settings::BarPlace {
                            monitor: on.clone(),
                            ..places[i / 9 % places.len()].clone()
                        }
                    };
                    handle.demo(Some(DemoView {
                        inside: view.inside,
                        hover: view.hover,
                        panel: view.panel,
                        place: Some(place),
                    }));
                    handle.update(|u| {
                        let typing = st.typing;
                        *u = st;
                        u.typing = typing;
                    });
                    std::thread::sleep(Duration::from_millis(120));
                    println!("  {name:<24} window {:?}", handle.window_rect());
                    std::thread::sleep(step);
                }
                // Hover growth: resting, then pointer over it, then the menu.
                for (label, inside, panel) in [
                    ("rest", false, Panel::None),
                    ("hover", true, Panel::None),
                    ("menu", true, Panel::Menu),
                ] {
                    handle.update(|u| *u = crate::shots::states(Instant::now()).remove(0).1);
                    handle.demo(Some(DemoView {
                        inside,
                        hover: inside.then_some(Hit::Mic),
                        panel,
                        place: None,
                    }));
                    std::thread::sleep(Duration::from_millis(300));
                    println!("  growth {label:<6} window {:?}", handle.window_rect());
                }
                println!("  layered window: {}", handle.layered_info());
                handle.close();
            });
        },
    );
    let _ = printer.join();
    result
}
