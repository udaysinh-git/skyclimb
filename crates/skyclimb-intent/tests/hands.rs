use skyclimb_intent::*;

fn release(s: &mut Stream, c: &Context, t: &str) -> Option<Intent> {
    s.reset();
    assert_eq!(parse_stream(s, t, c, 0, 500, false), None, "{t}");
    let result = parse_stream(s, t, c, 500, 500, true);
    assert_eq!(parse_stream(s, t, c, 501, 501, true), None);
    match result {
        Some(Parsed::Intent { intent, .. }) => Some(intent),
        None => None,
        _ => panic!("{t}"),
    }
}
#[test]
fn edits() {
    // The labels assume a focused text field for one-shot "type X".
    let focused = Context {
        text_focused: true,
        ..Context::default()
    };
    let mut s = Stream::default();
    for line in include_str!("../dictation.tsv").lines() {
        let (text, want) = line.split_once('\t').unwrap();
        let got = match release(&mut s, &focused, text) {
            Some(Intent::Edit {
                chunk_id,
                op: Edit::InsertText(text),
            }) => format!("{chunk_id} InsertText({})", serde_json::to_string(&text).unwrap()),
            Some(Intent::Edit { chunk_id, op }) => format!("{chunk_id} {op:?}"),
            Some(Intent::Control { action }) => format!("{action:?}"),
            None => "-".into(),
            _ => panic!("{text}"),
        };
        assert_eq!(got, want, "{text}");
    }
}
#[test]
fn revisions_and_commands() {
    let mut s = Stream::default();
    let c = Context::default();
    release(&mut s, &c, "dictate");
    assert!(s.dictating());
    s.reset();
    for (t, text) in [(0, "scratch that"), (400, "stop"), (800, "type hello")] {
        assert_eq!(parse_stream(&mut s, text, &c, t, 400, false), None);
    }
    assert_eq!(parse_stream(&mut s, "open settings", &c, 1000, 100, true), None);
    assert!(
        matches!(parse_stream(&mut s,"open settings",&c,1250,350,true),Some(Parsed::Intent{intent:Intent::Edit{chunk_id:1,op:Edit::InsertText(t)},..}) if t=="open settings")
    );
    assert_eq!(
        release(&mut s, &c, "Sky, open settings"),
        Some(Intent::Control {
            action: Control::OpenSettings
        })
    );
    assert!(!s.dictating());
}
#[test]
fn address() {
    let c = Context {
        require_sky: true,
        agent_busy: true,
        ..Context::default()
    };
    for text in [
        "stop",
        "stop listening",
        "click 5",
        "maximize",
        "do it for me",
        "quit skyclimb",
        "the sky wake",
        "Sky",
        "skyfall click 5",
    ] {
        assert_eq!(parse(text, &c), Parsed::Unknown);
        assert_eq!(parse_stream(&mut Stream::default(), text, &c, 1000, 500, true), None);
    }
    for text in ["  Skye, wake up! ", "Sky wake"] {
        assert!(
            matches!(parse(text,&c),Parsed::Intent{intent:Intent::Control{action:Control::Wake},span,..} if text[span.clone()].starts_with("wake"))
        );
    }
    let mut s = Stream::default();
    release(&mut s, &c, "Sky dictate");
    assert_eq!(release(&mut s, &c, "type hello"), None);
    assert!(matches!(release(&mut s, &c, "Sky type hello"), Some(Intent::Edit { .. })));
    assert_eq!(
        release(&mut s, &c, "Sky stop dictating"),
        Some(Intent::Control {
            action: Control::EndDictation
        })
    );
}
#[test]
fn targets() {
    let mut c = Context {
        hints_showing: true,
        letter_hints: true,
        labels: vec!["Export".into()],
        ..Context::default()
    };
    let mut s = Stream::default();
    for (text, id) in [
        ("two one", HintId::Number(21)),
        ("twenty-one", HintId::Number(21)),
        ("to", HintId::Number(2)),
        ("too", HintId::Number(2)),
        ("for", HintId::Number(4)),
        ("the third one", HintId::Number(3)),
        ("a z", HintId::Letters("AZ".into())),
        ("click export", HintId::Named("export".into())),
    ] {
        let intent = release(&mut s, &c, text).unwrap();
        assert_eq!(intent, Intent::Hint { verb: HintVerb::Click, id });
        assert_eq!(intent.safety(), Safety::Consequential);
        assert!(!intent.can_speculate());
        assert!(matches!(
            execute(&intent, &mut Session::default()).result,
            ResultKind::RouteToEngine
        ));
    }
    c.hints_showing = false;
    c.grid_showing = true;
    for (text, path) in [("3", vec![3]), ("3 5", vec![3, 5]), ("four six", vec![4, 6])] {
        assert_eq!(
            release(&mut s, &c, text),
            Some(Intent::Hint {
                verb: HintVerb::Refine,
                id: HintId::Grid(path)
            })
        );
    }
    for text in ["0", "3 0", "to", "35", "a z", "twenty one", "four six five", "click for"] {
        assert_eq!(release(&mut s, &c, text), None)
    }
}
#[test]
fn correction_forwards() {
    for text in ["type hello", "click 7", "show numbers", "quit skyclimb", "dictate"] {
        let mut s = Stream::default();
        let c = Context {
            text_focused: true,
            ..Context::default()
        };
        assert!(matches!(
            parse_stream(&mut s, "maximize this window", &c, 500, 500, false),
            Some(Parsed::Intent { .. })
        ));
        assert!(matches!(
            parse_stream(&mut s, text, &c, 900, 400, true),
            Some(Parsed::Handoff { .. })
        ));
        let Parsed::Intent { mut intent, .. } = parse(text, &c) else {
            panic!()
        };
        assert!(!intent.can_speculate());
        s.accept_forward(&mut intent);
        assert_eq!(s.dictating(), text == "dictate");
        if text == "type hello" {
            assert!(matches!(intent, Intent::Edit { chunk_id: 1, .. }))
        }
    }
}
#[test]
fn the_stop_family_always_stops_dictation() {
    // V-3: while dictating, these stop and are never typed, even right after the last word.
    let c = Context::default();
    for text in [
        "stop",
        "Stop.",
        "stop it",
        "Stop it!",
        "cancel",
        "Cancel.",
        "stop dictating",
        "stop dictation",
    ] {
        let mut s = Stream::default();
        release(&mut s, &c, "dictate");
        assert!(s.dictating());
        release(&mut s, &c, "hello there");
        s.reset();
        // No silence yet: a stop does not wait for the pause that typed words wait for.
        let got = parse_stream(&mut s, text, &c, 0, 0, true);
        let Some(Parsed::Intent { intent, .. }) = got else {
            panic!("{text:?} gave {got:?}");
        };
        let want = if text.starts_with("stop dictat") {
            Control::EndDictation
        } else {
            Control::Stop
        };
        assert_eq!(intent, Intent::Control { action: want }, "{text:?}");
        assert!(!s.dictating(), "{text:?} left dictation on");
    }
}
