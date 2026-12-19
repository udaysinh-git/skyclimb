//! Replay of the synthetic game at 60 frames per second, in real time, through the service's
//! `Pipeline` with an OCR that takes 40 ms per read: watched regions and sprites must be ready
//! within 5 ms of each frame although the slow pass is busy most of the time.

use std::time::{Duration, Instant};

use skyclimb_perceive::feed::{FeedEvent, UiaWindow};
use skyclimb_perceive::frame::Frame;
use skyclimb_perceive::ocr::{FakeOcr, TextReader, Word};
use skyclimb_perceive::service::Pipeline;
use skyclimb_perceive::synth;
use skyclimb_perceive::{ColourQuery, Perceiver, Rect, RegionSpec, Settings, Store};

struct SlowFake(FakeOcr, Duration);

impl TextReader for SlowFake {
    fn read(&mut self, f: &Frame, r: Rect, blank: &[Rect]) -> Result<Vec<Word>, String> {
        std::thread::sleep(self.1);
        self.0.read(f, r, blank)
    }
}

#[test]
fn regions_and_sprites_do_not_wait_for_ocr() {
    let seq = synth::gaming(45);
    let fake = FakeOcr::default();
    let mut p = Perceiver::new(Store::new(Settings {
        detector: false,
        ..Settings::default()
    }));
    p.set_ocr(Some(Box::new(SlowFake(fake.clone(), Duration::from_millis(40)))));
    p.feed(FeedEvent::Windows(vec![UiaWindow {
        n: 1,
        hwnd: 1,
        pid: 11,
        title: "Coin Run".into(),
        app: "browser.exe".into(),
        rect: Rect::new(0, 0, synth::W, synth::H),
        own: false,
        z: 0,
        minimized: false,
    }]));
    p.feed(FeedEvent::Foreground(1));
    p.feed(FeedEvent::Canvas {
        win: 1,
        rect: Some(synth::GAME_CANVAS),
    });
    let live = p.live();
    let p = std::sync::Arc::new(std::sync::Mutex::new(p));
    let purple = ColourQuery::new(0x8c3cc8, 24).min(200);
    let g = synth::GAME_CANVAS;
    let lane = Rect::new(g.x, g.bottom() - 120, g.w, 40);
    let w = live.watch_region(RegionSpec::screen(lane).colour(purple).with_pixels());
    let mut pipe = Pipeline::new(0, (0, 0), p.clone());
    let t0 = Instant::now();
    for (i, (s, _)) in seq.iter().enumerate() {
        // Pace at 60 Hz.
        let due = t0 + Duration::from_micros(16_667 * i as u64);
        if let Some(d) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(d);
        }
        fake.set(s.words.clone());
        pipe.frame(&s.frame, &s.update, live.now_us());
    }
    let last = &seq.last().unwrap().0.frame;
    assert!(pipe.settle(last, Duration::from_secs(5)));
    let lat = live.latency();
    println!("regions capture->features: {lat:?}; slow passes {}", pipe.slow_done());
    assert!(lat.n as usize >= seq.len() - 1, "{lat:?}");
    assert!(lat.p99_us < 5_000, "{lat:?}");
    // While a 40 ms read ran, frames piled up and went to the slow pass in batches.
    assert!(pipe.slow_done() < seq.len() as u64, "{}", pipe.slow_done());
    // Both enemies in the lane, with velocities in pixels per second from capture times.
    let fe = w.features().unwrap();
    let hits = fe.colour(&purple).unwrap();
    assert_eq!(hits.blobs.len(), 2, "{hits:?}");
    let right = hits.rightmost().unwrap();
    let left = hits.leftmost().unwrap();
    // enemy1 moves +18 px per frame, enemy2 -13 px per frame.
    let (v1, v2) = (right.vel.0, left.vel.0);
    assert!((v1 - 1080.0).abs() < 160.0 && (v2 + 780.0).abs() < 120.0, "{v1} {v2}");
    // Sprites carry their mean colour and pixels per second.
    let snap = live.sprites();
    let red = snap.sprites.iter().find(|s| s.colour == "red").expect("player");
    assert_eq!(red.rgb, 0xdc2828);
    assert!((red.vel.0 - 720.0).abs() < 120.0, "{:?}", red.vel);
    assert!((red.vel_frame.0 - 12.0).abs() < 1.5);
    let ahead = red.predict(red.seen_us + 100_000);
    assert!((ahead.x - red.rect.x - 72).abs() <= 14, "{ahead:?} {:?}", red.rect);
    let pp = p.lock().unwrap();
    let id = pp.store.elements().find(|e| e.role == "purple").map(|e| e.id).unwrap();
    assert_eq!(pp.store.motion(&id).unwrap().rgb, 0x8c3cc8);
}
