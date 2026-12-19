//! Masks and overlapping windows: what OCR may read in normal mode and in allow-list mode.
//! Text comes from `FakeOcr`, which drops every word that touches an area the store blanks.

use skyclimb_perceive::feed::{FeedEvent, UiaWindow};
use skyclimb_perceive::frame::{Frame, pack};
use skyclimb_perceive::ocr::{FakeOcr, Word};
use skyclimb_perceive::{ColourQuery, Perceiver, Rect, RegionSpec, Settings, Store};

fn win(n: u32, rect: Rect, z: u32, own: bool) -> UiaWindow {
    UiaWindow {
        n,
        hwnd: n as isize + 1,
        pid: 100 + n,
        title: format!("window {n}"),
        app: if own { "skyclimb.exe".into() } else { format!("app{n}.exe") },
        rect,
        own,
        z,
        minimized: false,
    }
}

fn word(t: &str, x: i32, y: i32, line: u32) -> Word {
    Word {
        text: t.into(),
        rect: Rect::new(x, y, 30, 14),
        line,
    }
}

/// T (the test window, w1) with the owner's window O (w2) on top of part of it; two own windows
/// both fed as w0; an own window C below T.
fn setup(allow: Option<Vec<u32>>) -> (Perceiver, FakeOcr) {
    let fake = FakeOcr::default();
    let mut p = Perceiver::new(Store::new(Settings {
        detector: false,
        ..Settings::default()
    }));
    p.set_ocr(Some(Box::new(fake.clone())));
    p.feed(FeedEvent::Windows(vec![
        win(2, Rect::new(300, 200, 400, 300), 0, false),
        win(1, Rect::new(100, 100, 400, 300), 1, false),
        win(0, Rect::new(0, 0, 50, 50), 2, true),
        win(0, Rect::new(700, 500, 50, 50), 3, true),
        win(0x8000_0001, Rect::new(450, 150, 200, 40), 5, true),
    ]));
    p.set_allow(allow);
    fake.set(vec![
        word("visible", 120, 120, 0),
        word("owner", 350, 250, 1),
        word("elsewhere", 750, 100, 2),
        word("ownA", 10, 10, 3),
        word("ownB", 710, 510, 4),
        word("tunder", 455, 160, 5),
        word("conly", 600, 160, 6),
    ]);
    let f = Frame::new(800, 600, pack(255, 255, 255));
    p.look(0, (0, 0), &f);
    (p, fake)
}

fn read(p: &Perceiver) -> Vec<String> {
    let mut v: Vec<String> = p.store.elements().filter(|e| e.ocr).map(|e| e.text.clone()).collect();
    v.sort();
    v
}

#[test]
fn normal_mode_masks_own_windows_where_visible() {
    let (p, _) = setup(None);
    assert_eq!(read(&p), vec!["elsewhere", "owner", "tunder", "visible"]);
    let m = p.store.masks();
    // Both own windows fed as w0 are masked, not just the last one.
    assert!(m.iter().any(|r| r.contains(&Rect::new(0, 0, 50, 50))));
    assert!(m.iter().any(|r| r.contains(&Rect::new(700, 500, 50, 50))));
    // The own window under T is masked only where T does not cover it.
    assert!(!m.iter().any(|r| r.overlaps(&Rect::new(455, 160, 30, 14))));
    assert!(m.iter().any(|r| r.contains(&Rect::new(600, 160, 30, 14))));
}

#[test]
fn allow_list_reads_only_visible_parts_of_allowed_windows() {
    let (p, _) = setup(Some(vec![1]));
    // The owner's window on top of T, the desktop and every other window stay unread.
    assert_eq!(read(&p), vec!["tunder", "visible"]);
    let m = p.store.masks();
    assert!(m.iter().any(|r| r.overlaps(&Rect::new(350, 250, 30, 14))));
    assert!(m.iter().any(|r| r.overlaps(&Rect::new(750, 100, 30, 14))));
}

#[test]
fn allow_list_masks_watched_region_pixels_too() {
    let (mut p, _) = setup(Some(vec![1]));
    let live = p.live();
    // A region across T and the owner's window on top of it: only T's visible pixels count.
    let q = ColourQuery::new(0x000000, 0);
    let w = live.watch_region(RegionSpec::screen(Rect::new(250, 250, 100, 10)).colour(q).with_pixels());
    let mut f = Frame::new(800, 600, pack(255, 255, 255));
    f.fill(Rect::new(250, 250, 100, 10), pack(0, 0, 0));
    p.update(
        0,
        (0, 0),
        &f,
        &skyclimb_perceive::Update {
            moves: vec![],
            dirty: vec![Rect::new(250, 250, 100, 10)],
        },
    );
    let fe = w.features().unwrap();
    // x 250..300 is T alone; x 300..350 is under the owner's window.
    assert_eq!(fe.colours[0].count, 500);
    let px = fe.pixels.as_ref().unwrap();
    assert_eq!(px[99], 0);
    // Turning the allow list off reads the owner's window again.
    p.set_allow(None);
    assert!(p.store.masks().iter().all(|r| !r.overlaps(&Rect::new(350, 250, 30, 14))));
}
