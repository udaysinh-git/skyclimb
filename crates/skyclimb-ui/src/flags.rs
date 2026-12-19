//! Settings as command-line flags for the pop-up (`skyclimb-voice`) and the engine
//! (`skyclimb serve`). Only flags those programs accept today are produced; settings with no
//! flag yet (microphone, voice, rate, listening mode, bar, startup) are read from settings.json
//! by the pop-up itself (see INTEGRATION.md).

use crate::settings::{AgentMode, Settings};

/// Flags for `skyclimb-voice`, in the order its usage text lists them.
pub fn popup_args(s: &Settings) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |k: &str, v: &str| {
        a.push(k.to_string());
        a.push(v.to_string());
    };
    push("--stt", s.stt.as_str());
    push("--speech-model", s.speech_model.as_str());
    push("--claude-model", &s.claude_model);
    push("--speak", s.replies.as_str());
    push("--hotkey", &s.hotkey_talk);
    let off = |h: &str| if s.hotkeys_on { h.to_string() } else { "none".to_string() };
    push("--cancel-hotkey", &off(&s.hotkey_stop));
    push("--type-hotkey", &off(&s.hotkey_type));
    push("--unload-after-secs", &s.unload_after_secs.to_string());
    if !s.perceive {
        a.push("--no-perceive".into());
    }
    a
}

/// Flags for `skyclimb serve`. The pop-up writes these into the MCP config that starts the
/// engine, so they take effect when the session restarts.
pub fn engine_args(s: &Settings) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    a.extend(["--approvals".into(), s.approvals.as_str().into()]);
    a.extend([
        "--mode".into(),
        match s.mode {
            AgentMode::Act => "act",
            AgentMode::Guide => "guide",
        }
        .into(),
    ]);
    a.extend(["--pointer".into(), s.pointer.as_str().into()]);
    if s.pointer_in_capture {
        a.push("--pointer-visible-in-capture".into());
    }
    // Bypass turns drag and paste typing on inside the engine (and off again when it ends).
    for (on, flag) in [
        (s.drag, "--drag"),
        (s.paste_typing, "--paste-typing"),
        (s.notes, "--notes"),
        (s.queue_file, "--queue-file"),
        (s.audit_names, "--audit-names"),
        (s.unpaired_control, "--unpaired-control"),
    ] {
        if on {
            a.extend([flag.to_string(), "on".to_string()]);
        }
    }
    // Pictures are on in the engine unless turned off.
    if !s.images {
        a.extend(["--images".to_string(), "off".to_string()]);
    }
    a
}

/// Environment for `skyclimb serve`: the screen store switch and its excluded apps.
pub fn engine_env(s: &Settings) -> Vec<(String, String)> {
    let mut v = Vec::new();
    if !s.screen_reading {
        v.push(("SKYCLIMB_PERCEIVE".to_string(), "off".to_string()));
    }
    if !s.screen_exclude.is_empty() {
        v.push(("SKYCLIMB_PERCEIVE_EXCLUDE".to_string(), s.screen_exclude.join(",")));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::*;

    const ENGINE_MAIN: &str = include_str!("../../skyclimb/src/main.rs");
    const POPUP_MAIN: &str = include_str!("../../skyclimb-voice/src/main.rs");

    fn flags(v: &[String]) -> Vec<&str> {
        v.iter().filter(|x| x.starts_with("--")).map(String::as_str).collect()
    }

    #[test]
    fn defaults_map_to_the_programs_defaults() {
        let s = Settings::default();
        assert_eq!(
            popup_args(&s).join(" "),
            "--stt local --speech-model parakeet --claude-model opus --speak off --hotkey Ctrl+Alt+Space \
             --cancel-hotkey Ctrl+Alt+Backspace --type-hotkey Ctrl+Alt+T --unload-after-secs 120"
        );
        assert_eq!(
            engine_args(&s).join(" "),
            "--approvals bypass --mode act --pointer fast --drag on --paste-typing on --notes on"
        );
    }

    #[test]
    fn opt_ins_become_on_flags() {
        let s = Settings {
            drag: true,
            images: true,
            paste_typing: true,
            notes: true,
            queue_file: true,
            audit_names: true,
            unpaired_control: true,
            pointer_in_capture: true,
            pointer: Pointer::Deliberate,
            approvals: Approvals::Strict,
            mode: AgentMode::Guide,
            ..Default::default()
        };
        let a = engine_args(&s).join(" ");
        for f in [
            "--drag on",
            "--paste-typing on",
            "--notes on",
            "--queue-file on",
            "--audit-names on",
            "--unpaired-control on",
            "--pointer deliberate",
            "--approvals strict",
            "--mode guide",
            "--pointer-visible-in-capture",
        ] {
            assert!(a.contains(f), "{f} in {a}");
        }
    }

    #[test]
    fn pictures_are_turned_off_explicitly() {
        let s = Settings {
            images: false,
            ..Default::default()
        };
        assert!(engine_args(&s).join(" ").ends_with("--images off"));
        assert!(!engine_args(&Settings::default()).join(" ").contains("--images"));
    }

    #[test]
    fn popup_flags_follow_settings() {
        let s = Settings {
            replies: Replies::Off,
            stt: Stt::Elevenlabs,
            speech_model: SpeechModel::Kroko,
            claude_model: "opus".into(),
            perceive: false,
            hotkeys_on: false,
            unload_after_secs: 0,
            ..Default::default()
        };
        let a = popup_args(&s).join(" ");
        for f in [
            "--speak off",
            "--stt elevenlabs",
            "--speech-model kroko",
            "--claude-model opus",
            "--no-perceive",
            "--cancel-hotkey none",
            "--type-hotkey none",
            "--unload-after-secs 0",
        ] {
            assert!(a.contains(f), "{f} in {a}");
        }
    }

    /// Every flag produced is one the real programs read (checked against their sources).
    #[test]
    fn every_flag_exists_in_the_programs() {
        let all = Settings {
            drag: true,
            images: true,
            paste_typing: true,
            notes: true,
            queue_file: true,
            audit_names: true,
            unpaired_control: true,
            pointer_in_capture: true,
            perceive: false,
            ..Default::default()
        };
        for f in flags(&engine_args(&all)) {
            assert!(ENGINE_MAIN.contains(&format!("\"{f}\"")), "engine does not read {f}");
        }
        for f in flags(&popup_args(&all)) {
            assert!(POPUP_MAIN.contains(&format!("\"{f}\"")), "pop-up does not read {f}");
        }
    }

    #[test]
    fn screen_reading_goes_to_the_engine_as_env() {
        assert!(engine_env(&Settings::default()).is_empty());
        let mut s = Settings {
            screen_reading: false,
            screen_exclude: vec!["  C:\\Apps\\KeePass.EXE ".into(), "keepass.exe".into(), "".into()],
            ..Settings::default()
        };
        s.sanitize();
        assert_eq!(
            engine_env(&s),
            vec![
                ("SKYCLIMB_PERCEIVE".to_string(), "off".to_string()),
                ("SKYCLIMB_PERCEIVE_EXCLUDE".to_string(), "keepass.exe".to_string()),
            ]
        );
    }
}
