//! Replay harness: recorded synthetic frame sequences (typing, scrolling, a checkbox, a game)
//! fed through the whole pipeline, with the scene checked against what was drawn. Text comes
//! from the frames' ground truth through `FakeOcr`, so results do not depend on the OCR engine;
//! one test runs Windows OCR on the same frames.

use skyclimb_perceive::feed::{FeedEvent, UiaElement, UiaWindow};
use skyclimb_perceive::frame::tile_diff;
use skyclimb_perceive::ocr::{FakeOcr, WinOcr};
use skyclimb_perceive::query::{Find, Pred, Region, WatchSpec, find};
use skyclimb_perceive::scene::{Id, parse};
use skyclimb_perceive::store::{Src, Store, Target};
use skyclimb_perceive::synth::{self, Step};
use skyclimb_perceive::{Perceiver, Rect, Settings};

fn win(n: u32, title: &str, app: &str, rect: Rect, z: u32) -> UiaWindow {
    UiaWindow {
        n,
        hwnd: n as isize,
        pid: 10 + n,
        title: title.into(),
        app: app.into(),
        rect,
        own: false,
        z,
        minimized: false,
    }
}

fn full() -> Rect {
    Rect::new(0, 0, synth::W, synth::H)
}

fn setup(settings: Settings) -> (Perceiver, FakeOcr) {
    let fake = FakeOcr::default();
    let mut p = Perceiver::new(Store::new(settings));
    p.set_ocr(Some(Box::new(fake.clone())));
    p.feed(FeedEvent::Windows(vec![win(
        1,
        "Contoso Files - Shared Documents",
        "explorer.exe",
        full(),
        0,
    )]));
    p.feed(FeedEvent::Foreground(1));
    (p, fake)
}

fn replay(p: &mut Perceiver, fake: &FakeOcr, steps: &[Step]) {
    fake.set(steps[0].words.clone());
    p.look(0, (0, 0), &steps[0].frame);
    for s in &steps[1..] {
        fake.set(s.words.clone());
        p.update(0, (0, 0), &s.frame, &s.update);
    }
}

fn find_text(p: &Perceiver, t: &str) -> Option<(Id, Rect, String)> {
    p.store
        .elements()
        .find(|e| e.text.contains(t))
        .map(|e| (e.id, e.rect, e.text.clone()))
}

/// Applying each delta to the previous full scene gives the next full scene.
fn check_deltas(p: &mut Perceiver, fake: &FakeOcr, steps: &[Step]) {
    fake.set(steps[0].words.clone());
    p.look(0, (0, 0), &steps[0].frame);
    let mut old = p.store.scene(Target::All, usize::MAX);
    for s in &steps[1..] {
        fake.set(s.words.clone());
        p.update(0, (0, 0), &s.frame, &s.update);
        let d = p.store.delta(old.seq, usize::MAX);
        let new = p.store.scene(Target::All, usize::MAX);
        let applied = parse::apply(&parse::scene(&old.text), &d.text);
        let want = parse::scene(&new.text);
        assert_eq!(applied.wins, want.wins, "windows after delta:\n{}", d.text);
        assert_eq!(
            applied.els, want.els,
            "elements after delta:\n{}\nold:\n{}\nnew:\n{}",
            d.text, old.text, new.text
        );
        old = new;
    }
}

#[test]
fn typing_keeps_the_field_id_and_updates_its_text() {
    let steps = synth::typing(" 2nd f");
    let (mut p, fake) = setup(Settings::default());
    fake.set(steps[0].words.clone());
    p.look(0, (0, 0), &steps[0].frame);
    let (id0, _, t0) = find_text(&p, "Mumbai office").expect("field text after first look");
    assert_eq!(t0, "Mumbai office");
    let mut since = p.store.scene(Target::Foreground, 0).seq;
    for (i, s) in steps[1..].iter().enumerate() {
        fake.set(s.words.clone());
        p.update(0, (0, 0), &s.frame, &s.update);
        let d = p.store.delta(since, 0);
        since = d.seq;
        assert!(d.tokens <= 60, "step {i}: {} tokens\n{}", d.tokens, d.text);
        // A typed space changes no word; every other key changes the field.
        if !" 2nd f"[i..].starts_with(' ') {
            assert!(!d.empty, "step {i}: no change");
        }
    }
    let (id1, _, t1) = find_text(&p, "Mumbai office").expect("field text after typing");
    assert_eq!(id0, id1, "the field kept its id");
    assert_eq!(t1, "Mumbai office 2nd f");
}

#[test]
fn deltas_apply_to_the_old_scene() {
    let (mut p, fake) = setup(Settings::default());
    check_deltas(&mut p, &fake, &synth::typing(" 2nd"));
    let (mut p, fake) = setup(Settings::default());
    check_deltas(&mut p, &fake, &synth::scrolling(4));
    let (mut p, fake) = setup(Settings::default());
    check_deltas(&mut p, &fake, &synth::toggle());
    let (mut p, fake) = setup(Settings::default());
    p.feed(FeedEvent::Canvas {
        win: 1,
        rect: Some(synth::GAME_CANVAS),
    });
    let game: Vec<Step> = synth::gaming(8).into_iter().map(|(s, _)| s).collect();
    check_deltas(&mut p, &fake, &game);
}

#[test]
fn scrolling_keeps_ids_and_moves_rows() {
    let steps = synth::scrolling(3);
    let (mut p, fake) = setup(Settings::default());
    fake.set(steps[0].words.clone());
    p.look(0, (0, 0), &steps[0].frame);
    let (id, r0, _) = find_text(&p, "Meeting notes.docx").expect("row");
    let since = p.store.scene(Target::Foreground, 0).seq;
    for s in &steps[1..] {
        fake.set(s.words.clone());
        p.update(0, (0, 0), &s.frame, &s.update);
    }
    let (id2, r1, _) = find_text(&p, "Meeting notes.docx").expect("row still there");
    assert_eq!(id, id2);
    assert_eq!(r1.y, r0.y - 3 * 36);
    assert!(find_text(&p, "Invoice March").is_none(), "the first row scrolled out");
    assert!(find_text(&p, "Holiday rota").is_some(), "new rows came in");
    let d = p.store.delta(since, 0);
    assert!(d.text.contains("scrolled"), "{}", d.text);
}

#[test]
fn scroll_found_without_move_rects() {
    let steps = synth::scrolling(1);
    let dirty = tile_diff(&steps[0].frame, &steps[1].frame, 32);
    let u = skyclimb_perceive::capture::scrolls(&steps[0].frame, &steps[1].frame, dirty);
    assert_eq!(u.moves.len(), 1, "{u:?}");
    assert_eq!(u.moves[0].dy, -36);
    let dirty_area: i64 = u.dirty.iter().map(|r| r.area()).sum();
    assert!(dirty_area < 990 * 36 * 3, "{u:?}");
}

#[test]
fn checkbox_toggle_is_one_short_change() {
    let steps = synth::toggle();
    let (mut p, fake) = setup(Settings::default());
    fake.set(steps[0].words.clone());
    p.look(0, (0, 0), &steps[0].frame);
    let since = p.store.scene(Target::Foreground, 0).seq;
    fake.set(steps[1].words.clone());
    p.update(0, (0, 0), &steps[1].frame, &steps[1].update);
    let d = p.store.delta(since, 0);
    let body: Vec<&str> = d.text.lines().filter(|l| l.starts_with('~')).collect();
    assert_eq!(body.len(), 1, "{}", d.text);
    assert!(body[0].ends_with("[none]"), "{}", d.text);
    assert!(d.tokens <= 30, "{}", d.tokens);
}

#[test]
fn game_sprites_keep_ids_and_velocities() {
    let seq = synth::gaming(12);
    let (mut p, fake) = setup(Settings::default());
    p.feed(FeedEvent::Canvas {
        win: 1,
        rect: Some(synth::GAME_CANVAS),
    });
    fake.set(seq[0].0.words.clone());
    p.look(0, (0, 0), &seq[0].0.frame);
    let red = |p: &Perceiver| {
        p.store
            .elements()
            .filter(|e| e.src == Src::Sprite && e.role == "red")
            .map(|e| (e.id, e.rect, e.vel))
            .collect::<Vec<_>>()
    };
    let r0 = red(&p);
    assert_eq!(r0.len(), 1);
    let sprites0 = p.store.elements().filter(|e| e.src == Src::Sprite).count();
    let watch = p.watch(WatchSpec {
        region: Region::Rect(Rect::new(500, 700, 60, 300)),
        pred: Pred::SpriteEnters(Some("red".into())),
    });
    for (s, truth) in &seq[1..] {
        fake.set(s.words.clone());
        p.update(0, (0, 0), &s.frame, &s.update);
        let r = red(&p);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, r0[0].0, "the player kept its id");
        let player = truth.iter().find(|t| t.name == "player").expect("player");
        assert_eq!(r[0].1, player.rect);
    }
    let r = red(&p);
    assert!((r[0].2.0 - 12.0).abs() < 1.0, "velocity {:?}", r[0].2);
    assert_eq!(
        p.store.elements().filter(|e| e.src == Src::Sprite).count(),
        sprites0,
        "no sprite lost or invented"
    );
    assert!(watch.state().fired >= 1, "watch saw the player arrive");
    assert!(find_text(&p, "SCORE 240").is_some(), "HUD text followed the score");
}

#[test]
fn passwords_own_windows_and_excluded_apps_are_masked() {
    let steps = synth::typing("");
    let (mut p, fake) = setup(Settings::default());
    // A password field over the Location field, skyclimb's own window over the sidebar, and a
    // password manager window over the table.
    p.feed(FeedEvent::Windows(vec![
        win(2, "skyclimb", "skyclimb-voice.exe", Rect::new(0, 130, 240, 260), 0),
        win(3, "Vault", "keepassxc.exe", Rect::new(260, 300, 500, 200), 1),
        win(1, "Contoso Files - Shared Documents", "explorer.exe", full(), 2),
    ]));
    let mut ws = p.store.window_rect(2).map(|_| ()).is_some();
    ws &= true;
    assert!(ws);
    // Mark window 2 as own.
    p.feed(FeedEvent::Windows(vec![
        UiaWindow {
            own: true,
            ..win(2, "skyclimb", "skyclimb-voice.exe", Rect::new(0, 130, 240, 260), 0)
        },
        win(3, "Vault", "keepassxc.exe", Rect::new(260, 300, 500, 200), 1),
        win(1, "Contoso Files - Shared Documents", "explorer.exe", full(), 2),
    ]));
    p.feed(FeedEvent::Elements {
        win: 1,
        elements: vec![UiaElement {
            r: 7,
            role: "edit".into(),
            name: "Location".into(),
            value: Some("secret".into()),
            rect: synth::FIELD,
            password: true,
            enabled: true,
            ..UiaElement::default()
        }],
        complete: true,
    });
    p.feed(FeedEvent::Elements {
        win: 3,
        elements: vec![UiaElement {
            r: 1,
            role: "text".into(),
            name: "hunter2".into(),
            rect: Rect::new(270, 310, 100, 20),
            enabled: true,
            ..UiaElement::default()
        }],
        complete: true,
    });
    replay(&mut p, &fake, &steps);
    assert!(find_text(&p, "Mumbai").is_none(), "text read inside a password field");
    assert!(find_text(&p, "Recent").is_none(), "text read inside skyclimb's own window");
    assert!(find_text(&p, "hunter2").is_none(), "an excluded app's element was stored");
    assert!(find_text(&p, "Meeting notes").is_none(), "text read under an excluded app's window");
    let s = p.store.scene(Target::All, usize::MAX);
    assert!(s.text.contains("w3 [excluded]"), "{}", s.text);
    assert!(!s.text.contains("Vault"), "excluded title shown");
    assert!(!s.text.contains("secret"), "password value shown");
    assert!(s.text.contains("e7 edit \"Location\" [password]"), "{}", s.text);
    assert!(!s.text.contains("w2 "), "own window listed");
}

#[test]
fn store_can_be_turned_off() {
    let steps = synth::typing("");
    let st = Settings {
        enabled: false,
        ..Settings::default()
    };
    let (mut p, fake) = setup(st);
    replay(&mut p, &fake, &steps);
    assert_eq!(p.store.elements().count(), 0);
    assert_eq!(p.store.scene(Target::Foreground, 0).text, "<screen off>\n</screen>");
}

#[test]
fn uia_elements_keep_engine_refs_and_skip_ocr() {
    let steps = synth::typing(" 2");
    let (mut p, fake) = setup(Settings::default());
    p.feed(FeedEvent::Elements {
        win: 1,
        elements: vec![UiaElement {
            r: 42,
            role: "edit".into(),
            name: "Location".into(),
            value: Some("Mumbai office".into()),
            rect: synth::FIELD,
            enabled: true,
            focused: true,
            ..UiaElement::default()
        }],
        complete: true,
    });
    fake.set(steps[0].words.clone());
    p.look(0, (0, 0), &steps[0].frame);
    let s = p.store.scene(Target::Foreground, 0);
    assert!(s.text.contains("e42 edit \"Location\" = \"Mumbai office\""), "{}", s.text);
    assert!(s.text.contains("focus=e42"), "{}", s.text);
    assert!(!s.text.contains("ocr\"Mumbai"), "pixels duplicated the UIA field:\n{}", s.text);
    // Typing: the dirty rect lies inside the UIA field, so no OCR runs; the engine feeds the value.
    let calls = fake.calls.load(std::sync::atomic::Ordering::Relaxed);
    fake.set(steps[1].words.clone());
    p.update(0, (0, 0), &steps[1].frame, &steps[1].update);
    assert_eq!(fake.calls.load(std::sync::atomic::Ordering::Relaxed), calls);
    let since = s.seq;
    p.feed(FeedEvent::Changed {
        win: 1,
        element: UiaElement {
            r: 42,
            role: "edit".into(),
            name: "Location".into(),
            value: Some("Mumbai office 2".into()),
            rect: synth::FIELD,
            enabled: true,
            focused: true,
            ..UiaElement::default()
        },
    });
    let d = p.store.delta(since, 0);
    assert!(d.text.contains("~e42 = \"Mumbai office 2\""), "{}", d.text);
    assert!(d.tokens <= 30, "{}", d.tokens);
}

#[test]
fn first_look_and_update_budgets() {
    let (mut p, fake) = setup(Settings::default());
    let steps = synth::typing(" 2");
    fake.set(steps[0].words.clone());
    p.look(0, (0, 0), &steps[0].frame);
    let s = p.store.scene(Target::Foreground, 0);
    assert!((350..=1100).contains(&s.tokens), "first look {} tokens", s.tokens);
    let unlimited = p.store.scene(Target::Foreground, usize::MAX);
    assert!(unlimited.tokens > 1100, "the app should need summarising: {}", unlimited.tokens);
    assert!(s.truncated);
    assert!(s.text.contains(" more "), "summary line missing");
    // A tight budget still gives a valid, capped scene.
    let small = p.store.scene(Target::Foreground, 300);
    assert!(small.tokens <= 330, "{}", small.tokens);
    // Same state, same text (prompt caching).
    assert_eq!(p.store.scene(Target::Foreground, 0).text, s.text);
}

#[test]
fn find_and_watch_text() {
    let steps = synth::typing(" 2nd");
    let (mut p, fake) = setup(Settings::default());
    fake.set(steps[0].words.clone());
    p.look(0, (0, 0), &steps[0].frame);
    let hits = find(
        &p.store,
        &Find {
            text: Some("share".into()),
            near: Some((1500, 540)),
            ..Find::default()
        },
    );
    assert!(!hits.is_empty());
    assert!(hits[0].text.to_lowercase().contains("share"));
    let appears = p.watch(WatchSpec {
        region: Region::Rect(synth::FIELD),
        pred: Pred::TextAppears("2nd".into()),
    });
    let changed = p.watch(WatchSpec {
        region: Region::Rect(synth::FIELD),
        pred: Pred::Changed,
    });
    let colour = p.watch(WatchSpec {
        region: Region::Rect(synth::CHECK),
        pred: Pred::ColourPresent {
            rgb: (0, 95, 184),
            tol: 10,
            min_px: 20,
        },
    });
    assert!(!appears.on());
    for s in &steps[1..] {
        fake.set(s.words.clone());
        p.update(0, (0, 0), &s.frame, &s.update);
    }
    assert!(appears.on());
    assert_eq!(appears.state().fired, 1);
    assert_eq!(changed.state().fired, 4);
    // The checkbox area did not change, so the colour watch was not re-evaluated; it was true
    // when armed without a frame only if pixels were given, so check it on a toggle.
    let t = synth::toggle();
    p.look(0, (0, 0), &t[0].frame);
    p.update(
        0,
        (0, 0),
        &t[0].frame,
        &skyclimb_perceive::Update {
            moves: Vec::new(),
            dirty: vec![synth::CHECK],
        },
    );
    assert!(colour.on(), "blue check mark present");
    p.update(0, (0, 0), &t[1].frame, &t[1].update);
    assert!(!colour.on(), "check mark gone");
}

#[test]
fn windows_ocr_reads_the_synthetic_app() {
    let Ok(ocr) = WinOcr::new() else { return };
    let (app, words) = synth::app(&synth::App::default());
    let mut p = Perceiver::new(Store::new(Settings::default()));
    p.set_ocr(Some(Box::new(ocr)));
    p.feed(FeedEvent::Windows(vec![win(1, "Contoso", "explorer.exe", full(), 0)]));
    p.look(0, (0, 0), &app);
    let text: String = p.store.elements().map(|e| e.text.to_lowercase()).collect::<Vec<_>>().join(" ");
    let long: Vec<&str> = words
        .iter()
        .map(|w| w.text.as_str())
        .filter(|w| w.len() >= 5 && w.chars().all(char::is_alphabetic))
        .collect();
    let hit = long.iter().filter(|w| text.contains(&w.to_lowercase())).count();
    assert!(hit * 10 >= long.len() * 8, "recall {hit}/{}", long.len());
}
