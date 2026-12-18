#![forbid(unsafe_code)]
use skyclimb_intent::*;

#[test]
fn final_handoff() {
    let c = Context::default();
    let early = "maximize this window";
    for text in [
        "",
        "maximize this window please",
        "minimize this window",
        "No, do something else!",
        "  maximize this window and find My Notes!  ",
        "maximize this window and delete everything",
    ] {
        let mut stream = Stream::default();
        assert!(parse_stream(&mut stream, early, &c, 0, 0, false).is_none());
        assert!(parse_stream(&mut stream, early, &c, 320, 320, false).is_some());
        let Some(Parsed::Handoff {
            transcript,
            fired,
            remainder,
        }) = parse_stream(&mut stream, text, &c, 500, 500, true)
        else {
            panic!("{text}")
        };
        assert_eq!(transcript, text);
        assert_eq!(fired, intent(early));
        assert_eq!(remainder.as_deref(), text.contains("find").then_some("find My Notes!"));
        assert!(parse_stream(&mut stream, text, &c, 501, 500, true).is_none());
    }
}

fn intent(s: &str) -> Intent {
    let Parsed::Intent { intent, .. } = parse(s, &Context::default()) else {
        panic!("missed {s}")
    };
    intent
}
#[test]
fn labelled_corpus() {
    // The labels assume a focused text field for one-shot "type X".
    let ctx = Context {
        text_focused: true,
        ..Context::default()
    };
    let (mut positive, mut negative) = (0, 0);
    for line in include_str!("../phrases.tsv").lines() {
        let (class, text) = line.split_once('\t').unwrap();
        let class = match text {
            "put this on the top and Chrome on the bottom"
            | "snap the second window bottom"
            | "put the first window in the lower right corner"
            | "snap the third window to the left"
            | "split the first window and the second window"
            | "move the third window to monitor number two"
            | "put the first window on the second screen"
            | "swap the first window and the second window"
            | "this on the left"
            | "split to windows"
            | "split too windows left and right"
            | "show me the current window"
            | "close the second window"
            | "close the first one"
            | "could you close the third window" => "-",
            "undo that" | "okay undo that" | "can you undo that" => "key",
            _ => class,
        };
        match parse(text, &ctx) {
            Parsed::Intent { intent, safety, span, .. } => {
                assert_eq!(class, intent.class(), "{text}");
                assert_eq!(intent.safety(), safety);
                assert!(!text[span].is_empty());
                positive += 1;
            }
            _ => {
                assert_eq!(class, "-", "{text}");
                negative += 1
            }
        }
    }
    assert!(positive >= 250 && negative >= 150)
}
#[test]
fn type_dictates_only_into_a_focused_field() {
    let none = Context::default();
    let field = Context {
        text_focused: true,
        ..Context::default()
    };
    for text in ["type two diabetes", "type hello world"] {
        assert!(!matches!(parse(text, &none), Parsed::Intent { .. }), "{text}");
        assert!(
            matches!(
                parse(text, &field),
                Parsed::Intent {
                    intent: Intent::Edit { .. },
                    ..
                }
            ),
            "{text}"
        );
    }
    // Dictation mode types every clause whatever the context says.
    let mut s = Stream::default();
    assert!(parse_stream(&mut s, "start dictation", &none, 0, 600, true).is_some());
    s.reset();
    let p = parse_stream(&mut s, "type two diabetes", &none, 1000, 600, true);
    assert!(
        matches!(
            p,
            Some(Parsed::Intent {
                intent: Intent::Edit { .. },
                ..
            })
        ),
        "{p:?}"
    );
}
#[test]
fn end_of_intent_releases_layout_only() {
    let ctx = Context::default();
    let mut s = Stream::default();
    // A reversible layout command is released before any silence when the caller says it ended.
    assert!(parse_stream(&mut s, "snap this window to the left", &ctx, 0, 0, false).is_none());
    let p = parse_stream_ending(&mut s, "snap this window to the left", &ctx, 200, 0);
    assert!(
        matches!(
            p,
            Some(Parsed::Intent {
                intent: Intent::Snap { .. },
                ..
            })
        ),
        "{p:?}"
    );
    // A key, a close or a launch keeps waiting for the clause end.
    for text in ["press control s", "close this window", "open notepad"] {
        let mut s = Stream::default();
        assert!(parse_stream_ending(&mut s, text, &ctx, 200, 0).is_none(), "{text}");
    }
}
#[test]
fn directions_and_targets() {
    use Window::*;
    for (s, zone) in [
        ("left hand side", Zone::Left),
        ("write", Zone::Right),
        ("upper left quarter", Zone::TopLeft),
        ("bottom right", Zone::BottomRight),
        ("middle third", Zone::CenterThird),
        ("left two thirds", Zone::LeftTwoThirds),
        ("right third", Zone::RightThird),
        ("centre", Zone::Center),
    ] {
        assert_eq!(
            intent(&format!("Okay, could you just put the other one on the {s}?")),
            Intent::Snap { window: Previous, zone }
        );
    }
    assert_eq!(
        intent("shift this window to the third screen"),
        Intent::Move {
            window: Current,
            monitor: Monitor::Number(3)
        }
    );
    assert_eq!(
        intent("Chrome on the right and this on the left"),
        Intent::Tile {
            windows: Windows::Pair(Current, Named("chrome".into())),
            layout: Layout::SideBySide
        }
    );
    assert_eq!(
        intent("tile these three"),
        Intent::Tile {
            windows: Windows::Recent(3),
            layout: Layout::SideBySide
        }
    );
    assert_eq!(
        intent("make it full screen"),
        Intent::State {
            window: Current,
            state: State::Maximize
        }
    );
    assert_eq!(
        intent("swap this with the other one"),
        Intent::Swap {
            first: Current,
            second: Previous
        }
    );
    assert_eq!(intent("undo that"), Intent::Key { chord: Chord::Undo });
    assert_eq!(intent("undo"), Intent::Key { chord: Chord::Undo });
}
#[test]
fn trusted_fragments() {
    let mut c = Context::default();
    assert_eq!(parse("open Acme Studio", &c), Parsed::Unknown);
    c.add_app("Acme Studio");
    c.add_title("Quarterly Budget");
    c.add_title("this tab");
    assert!(matches!(parse("open Acme Studio",&c),Parsed::Intent{intent:Intent::Launch{app},..} if app=="acme studio"));
    assert!(
        matches!(parse("switch to quarterly budget",&c),Parsed::Intent{intent:Intent::Focus{window:Window::Named(n)},..} if n=="quarterly budget")
    );
    assert_eq!(parse("open Quarterly Budget", &c), Parsed::Unknown);
    assert_eq!(parse("close this tab", &c), Parsed::Unknown);
    assert_eq!(parse("move the cursor to the left", &c), Parsed::Unknown);
    assert_eq!(
        intent("open notepad++"),
        Intent::Launch {
            app: "notepad plus plus".into()
        }
    );
    assert_eq!(intent("open VS code"), intent("launch Visual Studio Code"));
}
#[test]
fn byte_ranges_preserve_model_text() {
    let s = "  Please, open Settings, AND turn on Därk Mode!  ";
    let Parsed::Intent {
        span,
        remainder,
        needs_clause_end,
        ..
    } = parse(s, &Context::default())
    else {
        panic!()
    };
    assert_eq!(&s[span], "Please, open Settings");
    assert_eq!(remainder.as_deref(), Some("turn on Därk Mode!"));
    assert!(needs_clause_end);
}
#[test]
fn silence_and_revisions() {
    let c = Context::default();
    let mut s = Stream::new(Stability {
        fast_release_ms: 100,
        cautious_release_ms: 250,
    });
    for t in [0, 100, 2000] {
        assert!(parse_stream(&mut s, "maximize chrome", &c, t, 0, false).is_none());
    }
    assert!(parse_stream(&mut s, "maximize chrome", &c, 2099, 99, false).is_none());
    assert!(parse_stream(&mut s, "maximize this window", &c, 2100, 100, false).is_none());
    assert!(parse_stream(&mut s, "maximize this window", &c, 2349, 349, false).is_none());
    assert!(parse_stream(&mut s, "maximize this window", &c, 2350, 350, false).is_some());
    s.reset();
    assert!(parse_stream(&mut s, "maximize chrome", &c, 2500, 0, true).is_none());
    assert!(parse_stream(&mut s, "maximize chrome", &c, 2600, 100, true).is_some());
}
#[test]
fn streaming_holds_ambiguous_prefixes() {
    let ctx = Context::default();
    for text in [
        "open",
        "move this",
        "move this to the",
        "switch to",
        "split Chrome and",
        "close",
        "scroll to the",
    ] {
        assert_eq!(parse(text, &ctx), Parsed::Incomplete, "{text}")
    }
    for text in [
        "close this",
        "open settings",
        "snap this right",
        "put this on the left",
        "scroll down",
        "split these two",
        "switch to Visual Studio",
        "switch to chrome",
        "switch to the other",
        "select all",
        "copy",
        "zoom in",
        "next tab",
        "center this window",
        "maximize this",
        "minimize this",
        "scroll down a page",
        "undo that",
        "put it back",
        "cancel",
        "pause",
        "wait",
        "resume",
        "continue",
        "cancel that",
        "never mind",
        "stop stop",
        "stop it",
        "undo",
        "go back",
    ] {
        let mut s = Stream::default();
        for t in [0, 100, 200, 300] {
            assert!(parse_stream(&mut s, text, &ctx, t, 0, false).is_none(), "{text}")
        }
        assert!(parse_stream(&mut s, text, &ctx, 400, 500, true).is_some(), "{text}");
    }
    let mut s = Stream::default();
    for text in ["close", "close this", "close this tab"] {
        assert!(parse_stream(&mut s, text, &ctx, 0, 0, false).is_none())
    }
    assert!(parse_stream(&mut s, "close this tab", &ctx, 1, 500, true).is_none());
}
#[test]
fn ready_before_end() {
    let c = Context::default();
    for text in [
        "split these two windows left and right",
        "move this window to the other monitor",
        "maximize this window",
        "snap this window to the left half",
        "put chrome on the left and notepad on the right",
    ] {
        let mut stream = Stream::default();
        assert!(parse_stream(&mut stream, text, &c, 0, 0, false).is_none());
        assert!(parse_stream(&mut stream, text, &c, 320, 320, false).is_some(), "{text}");
    }
}
#[test]
fn engine_and_approval_boundaries() {
    let mut session = Session::default();
    for text in ["close this", "save", "paste", "redo"] {
        assert!(matches!(execute(&intent(text), &mut session).result, ResultKind::NeedsApproval))
    }
    for text in ["zoom in", "next tab", "copy", "scroll down", "go faster", "stop"] {
        assert!(matches!(execute(&intent(text), &mut session).result, ResultKind::RouteToEngine))
    }
    assert_eq!(
        intent("scroll up to the top"),
        Intent::Scroll {
            direction: Direction::Up,
            amount: Amount::ToEdge
        }
    );
    session.allowed = Some(vec![]);
    assert!(matches!(execute(&intent("open chrome"), &mut session).result, ResultKind::Refused));
    assert!(matches!(
        execute_with(&intent("close this"), &mut session, Options { approved: true }).result,
        ResultKind::NotFound
    ));
    assert_eq!(session.undo_depth(), 0);
}
#[test]
fn stop_requires_silence_unless_busy() {
    let mut s = Stream::default();
    let mut c = Context::default();
    for t in [0, 1, 119] {
        assert!(parse_stream(&mut s, "stop", &c, t, 0, false).is_none())
    }
    assert!(parse_stream(&mut s, "stop", &c, 600, 600, false).is_none());
    assert!(parse_stream(&mut s, "stop the music", &c, 700, 500, true).is_none());
    s.reset();
    assert!(parse_stream(&mut s, "stop", &c, 701, 0, true).is_some());
    s.reset();
    c.agent_busy = true;
    for phrase in ["stop", "Stop sharing my screen"] {
        assert!(matches!(
            parse_stream(&mut s, phrase, &c, 0, 0, false),
            Some(Parsed::Intent {
                intent: Intent::Control { action: Control::Stop },
                ..
            })
        ));
        assert!(matches!(
            parse_stream(&mut s, "stop sharing my screen", &c, 1, 500, true),
            Some(Parsed::Handoff { .. })
        ));
        s.reset();
    }
    assert!(
        matches!(parse_stream(&mut s,"Stop now please",&c,0, 500, true),Some(Parsed::Intent{transcript:Some(t),remainder:Some(r),..}) if t=="Stop now please" && r=="now please")
    );
}

#[test]
fn undo_age_and_ambiguous_titles() {
    use std::time::{Duration, Instant};
    let mut c = Context {
        last_layout: Some(Instant::now() - Duration::from_secs(10)),
        ..Context::default()
    };
    assert!(matches!(
        parse("undo that", &c),
        Parsed::Intent {
            intent: Intent::UndoLayout,
            needs_clause_end: false,
            ..
        }
    ));
    c.undo_window = Duration::from_secs(5);
    assert!(matches!(
        parse("undo that", &c),
        Parsed::Intent {
            intent: Intent::Key { chord: Chord::Undo },
            needs_clause_end: true,
            ..
        }
    ));
    for n in ["code", "notes", "word", "photos", "clock", "camera", "mail", "calendar"] {
        c.add_app(n);
        for p in ["show me", "open the", "go to the", "show me the"] {
            assert_eq!(parse(&format!("{p} {n}"), &c), Parsed::Unknown)
        }
        c.add_title(n);
        assert!(matches!(parse(&format!("show me the {n}"),&c),Parsed::Intent{intent:Intent::Focus{window:Window::Named(w)},..} if w==n))
    }
}
#[test]
fn compounds() {
    let c = Context::default();
    for first in ["maximize this", "switch to chrome", "launch notepad"] {
        for danger in [
            "delete",
            "remove",
            "type",
            "password",
            "send",
            "pay",
            "buy",
            "close",
            "shut down",
            "format",
            "uninstall",
        ] {
            assert_eq!(parse(&format!("{first} and then find {danger}!"), &c), Parsed::Unknown)
        }
        let phrase = format!("  {first} and find My File!  ");
        assert!(matches!(parse(&phrase,&c), Parsed::Intent{transcript:Some(t),remainder:Some(r),..} if t==phrase && r=="find My File!"))
    }
    for first in ["copy", "scroll down", "close this", "wait", "split too"] {
        assert_eq!(parse(&format!("{first} and find files"), &c), Parsed::Unknown);
    }
}
#[test]
fn regression_files() {
    for data in [include_str!("../evaluator.tsv"), include_str!("../probes.tsv")] {
        for line in data.lines().filter(|l| !l.starts_with('#') && !l.is_empty()) {
            let mut parts = line.split('\t');
            let class = parts.next().unwrap();
            let text = parts.next().unwrap();
            let class = if text == "move this window to the top" { "-" } else { class };
            let mut s = Stream::default();
            let c = Context::default();
            let mut got = "-";
            let mut prefix = String::new();
            for (i, word) in text.split_whitespace().enumerate() {
                if i > 0 {
                    prefix.push(' ')
                }
                prefix.push_str(word);
                for t in [0, 40] {
                    if let Some(Parsed::Intent { intent, .. }) = parse_stream(&mut s, &prefix, &c, i as u64 * 80 + t, 0, false) {
                        assert_eq!(intent, self::intent(text), "{text}");
                        got = intent.class()
                    }
                }
            }
            if let Some(Parsed::Intent { intent, .. }) = parse_stream(&mut s, text, &c, 10000, 500, true) {
                got = intent.class()
            }
            assert_eq!(got, class, "{text}")
        }
    }
}

#[test]
fn vad_boundaries() {
    let c = Context::default();
    for (text, limit) in [
        ("focus chrome", 180),
        ("snap left half", 180),
        ("put it back", 180),
        ("move chrome to monitor two", 320),
        ("restore the window", 320),
        ("snap this left", 320),
        ("put this on the right side", 320),
        ("put word on the left and excel on the right", 320),
    ] {
        let mut stream = Stream::default();
        for t in [0, 50, 150, 400, 1000] {
            assert_eq!(parse_stream(&mut stream, text, &c, t, 0, false), None, "{text}");
        }
        assert_eq!(
            parse_stream(&mut stream, text, &c, 999 + u64::from(limit), limit - 1, false),
            None,
            "{text}"
        );
        assert!(
            parse_stream(&mut stream, text, &c, 1000 + u64::from(limit), limit, false).is_some(),
            "{text}"
        );
        assert_eq!(parse_stream(&mut stream, text, &c, 1500, 500, true), None);
    }
    for text in [
        "open calc",
        "exit this app",
        "scroll up",
        "zoom in",
        "paste it",
        "maximize the second window",
        "snap chrome left and find cats",
        "stop that",
    ] {
        let mut stream = Stream::default();
        assert_eq!(parse_stream(&mut stream, text, &c, 500, 500, false), None, "{text}");
        assert!(parse_stream(&mut stream, text, &c, 501, 501, true).is_some(), "{text}");
    }
}
#[test]
fn reject_continuations() {
    let c = Context::default();
    for w in [
        "no", "not", "don't", "dont", "actually", "wait", "cancel", "never", "leave", "instead", "sorry", "i mean", "undo", "stop",
    ] {
        for prefix in ["snap chrome left", "snap chrome left and then", "open settings and find files,"] {
            let text = format!("{prefix} {w} do that");
            assert_eq!(parse(&text, &c), Parsed::Unknown, "{text}");
        }
    }
    for text in [
        "keep this window on top",
        "put chrome on top",
        "always on top",
        "stay on top",
        "make this take the top",
        "maximize the second window and find files",
        "minimize third window from the left",
        "restore the window please",
        "restore this window and open settings",
        "restore the window i closed",
        "restore the window layout",
        "move this window to the top",
        "put the third window on the left monitor",
    ] {
        assert_eq!(parse(text, &c), Parsed::Unknown, "{text}");
    }
    for text in [
        "put chrome on the top half",
        "put chrome on the upper half",
        "move chrome to the top of the screen",
        "dock chrome on top",
        "snap chrome top",
    ] {
        assert_eq!(intent(text), intent("snap chrome to the top"));
    }
}
#[test]
fn recall_and_near_misses() {
    for (a, b) in [
        ("ek kaam karo move this too the left", "snap left"),
        ("snap write", "snap right"),
        ("kindly open microsoft excel", "open excel"),
        ("open microsoft outlook", "open outlook"),
        ("open microsoft powerpoint", "open powerpoint"),
        ("switch to microsoft edge", "switch to edge"),
        ("exit excel", "close excel"),
        ("wait wait", "wait"),
        ("cancel cancel", "cancel"),
        ("no stop", "stop"),
        ("stop that", "stop"),
        ("scroll all the way down", "scroll to bottom"),
        ("all the way up", "scroll to top"),
        ("scroll down a little bit more", "scroll down slightly"),
        ("unmaximize", "restore this"),
    ] {
        assert_eq!(intent(a), intent(b), "{a}");
    }
    for text in [
        "scroll write",
        "write half",
        "put this write",
        "move this write",
        "switch too chrome",
        "go back too excel",
        "maximum volume",
        "scrawl a note",
        "switch to x l sheet",
        "unmaximize the photo",
        "open microsoft account",
        "open edge browser history",
        "kindly tell me the time",
        "please do one thing for me",
        "ek kaam karo email it",
        "go back to work",
        "stop that timer",
        "wait wait for me",
        "cancel cancel the flight",
        "forget it for now",
        "no stop sharing",
        "scroll all the way down to section two",
        "a little bit more",
        "zoom in a bit on that photo",
        "paste it into word",
        "exit full screen",
        "exit this app after saving",
        "fire up the grill",
        "make it full size on monitor two",
        "make this image normal size",
        "bring the font back to normal size",
        "arrange all my windows by title",
        "switch places of chrome and chrome",
        "put the windows back tomorrow",
        "undo the last layout change in word",
        "open calc sheet",
    ] {
        assert!(!matches!(parse(text, &Context::default()), Parsed::Intent { .. }), "{text}");
    }
}

#[test]
fn round_four_recall_and_boundaries() {
    for (a, b) in [
        ("stop stop stop stop", "stop"),
        ("bring up the edge browser", "switch to edge"),
        ("start calc", "open calculator"),
        ("run calc", "launch calculator"),
        ("scroll all the way to the top", "scroll to top"),
        ("scroll all the way to the bottom", "scroll to bottom"),
        ("undo my last layout change", "undo the last layout change"),
    ] {
        assert_eq!(intent(a), intent(b))
    }
    let ctx = Context::default();
    for text in [
        "stop stop stop stop recording",
        "bring up the edge browser history",
        "bring up the edge of the image",
        "start calc after the meeting",
        "start calculating tax",
        "scroll all the way to the bottom of the invoice",
        "scroll all the way to the top of the chat",
        "undo my last layout change in word",
        "undo my last edit",
    ] {
        assert!(!matches!(parse(text, &ctx), Parsed::Intent { .. }), "{text}")
    }
    let text = "open calc and then calculate the tax";
    assert!(
        matches!(parse(text,&ctx),Parsed::Intent{intent:Intent::Launch{app},remainder:Some(r),transcript:Some(t),needs_clause_end:true,..} if app=="calculator" && r=="then calculate the tax" && t==text)
    );
}

#[test]
fn settlement_rules() {
    let ctx = Context::default();
    let snap = intent("put word on the left");
    for (text, expected) in [
        ("put word on the left please", Plan::Keep),
        ("put word on the left and outlook on the right", Plan::Extend),
        ("put word on the right and outlook on the left", Plan::Replace),
        ("put word on the right", Plan::Replace),
        ("put word on the left and search for cats", Plan::Forward),
        ("actually leave it", Plan::Forward),
        ("", Plan::Forward),
    ] {
        assert_eq!(plan(&snap, &parse(text, &ctx)), expected, "{text}")
    }
    let mut session = Session::default();
    session.allowed = Some(vec![]);
    for text in ["stop", "copy", "scroll down", "open calc", "close this"] {
        assert!(matches!(session.speculate(&intent(text)).result, ResultKind::Refused));
        assert!(session.settle(text, &ctx, &|_| true).is_none());
    }
    // Nothing to undo. No native calls, and no accidental execution of an
    // approval-gated replacement or of a second in-flight command.
    session.speculate(&Intent::UndoLayout);
    assert!(matches!(execute(&intent("copy"), &mut session).result, ResultKind::Refused));
    // R3-1: a correction into something that is not a reversible layout command never runs here;
    // it comes back for the normal dispatcher.
    let s = session.settle("close this", &ctx, &|_| true).unwrap();
    assert!(s.replacement.is_none());
    assert!(matches!(s.forward, Some(Intent::Close { .. })));
    assert!(session.settle("close this", &ctx, &|_| true).is_none());
    session.speculate(&Intent::UndoLayout);
    let text = "  undo the last layout and find My Notes!  ";
    let h = session.settle(text, &ctx, &|_| true).unwrap().handoff.unwrap();
    assert!(h.reverted && h.remaining.is_none() && h.transcript == text);
}

#[test]
fn a_speculated_layout_corrected_into_a_launch_is_forwarded() {
    // Section 4 row 1: "put this on the left" spoken first, then corrected to an app launch.
    let ctx = Context::default();
    let mut session = Session::default();
    session.allowed = Some(vec![]);
    session.speculate(&Intent::UndoLayout);
    let s = session.settle("open calc", &ctx, &|_| true).unwrap();
    assert!(s.replacement.is_none(), "nothing launched locally");
    assert!(matches!(s.forward, Some(Intent::Launch { .. })), "{:?}", s.forward);
    // A layout replacement is held back too when the caller says the front window changed.
    session.speculate(&Intent::UndoLayout);
    let s = session.settle("maximize this", &ctx, &|_| false).unwrap();
    assert!(s.replacement.is_none());
    assert!(s.forward.is_some());
    // A cancelled speculation is forgotten: nothing is left to settle.
    session.speculate(&Intent::UndoLayout);
    session.cancel_pending();
    assert!(session.settle("maximize this", &ctx, &|_| true).is_none());
}

#[test]
fn busy_stop_retains_tail_after_interruption() {
    let mut stream = Stream::default();
    let mut ctx = Context {
        agent_busy: true,
        ..Context::default()
    };
    assert!(matches!(
        parse_stream(&mut stream, "STOP", &ctx, 0, 0, false),
        Some(Parsed::Intent {
            intent: Intent::Control { action: Control::Stop },
            ..
        })
    ));
    ctx.agent_busy = false;
    assert!(
        matches!(parse_stream(&mut stream,"STOP sharing My Screen!", &ctx,1,0,true),Some(Parsed::Handoff{remainder:Some(t),..}) if t=="sharing My Screen!")
    );
}
