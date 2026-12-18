#![allow(clippy::field_reassign_with_default)]
use super::*;
use crate::{Priority, Speaker};
use std::sync::atomic::{AtomicBool, AtomicUsize};

#[derive(Default)]
struct Counters {
    loads: AtomicUsize,
    drops: AtomicUsize,
    generates: AtomicUsize,
    duck: AtomicBool,
}

/// 16 kHz; each word is 100 ms of audio, generated in two pieces after `delay`.
struct FakeTts {
    delay: Duration,
    c: Arc<Counters>,
}
impl Drop for FakeTts {
    fn drop(&mut self) {
        self.c.drops.fetch_add(1, Ordering::SeqCst);
    }
}
impl Tts for FakeTts {
    fn sample_rate(&self) -> u32 {
        16000
    }
    fn generate(&mut self, text: &str, _speed: f32, mut sink: Sink) -> Result<Vec<f32>, String> {
        self.c.generates.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        let words = text.split_whitespace().count().max(1);
        let mut all = vec![0.; 800];
        all.extend(std::iter::repeat_n(0.5, 1600 * words));
        all.extend(vec![0.; 800]);
        let (a, b) = all.split_at(all.len() / 2);
        if sink(a) {
            sink(b);
        }
        Ok(all)
    }
}

struct FakeOut(Arc<Counters>, usize);
impl Output for FakeOut {
    fn write(&mut self, data: &[i16], duck: bool) -> windows::core::Result<(usize, usize)> {
        self.0.duck.store(duck, Ordering::Release);
        Ok((data.len().min(self.1), 0))
    }
    fn start(&mut self) -> windows::core::Result<()> {
        Ok(())
    }
    fn stop(&mut self) -> windows::core::Result<()> {
        Ok(())
    }
}
struct FakeWin(Arc<Counters>, usize);
impl Synth for FakeWin {
    type Output = FakeOut;
    fn synth(&mut self, _: &str) -> windows::core::Result<Clip> {
        Ok(Clip {
            samples: vec![100; 2205],
            rate: 22050,
            backend: "fake-windows",
        })
    }
    fn open(&mut self, _: u32) -> windows::core::Result<FakeOut> {
        Ok(FakeOut(self.0.clone(), self.1))
    }
}

struct Setup {
    load_delay: Duration,
    synth_delay: Duration,
    /// Samples accepted per device write (one write every 4 ms): 64 is real time at 16 kHz.
    per_write: usize,
    o: NeuralOptions,
}
impl Default for Setup {
    fn default() -> Self {
        let mut o = NeuralOptions::new("unused");
        o.cache_dir = None;
        o.while_loading = WhileLoading::Wait;
        o.prosody.variation = 0.;
        Self {
            load_delay: Duration::ZERO,
            synth_delay: Duration::from_millis(30),
            per_write: 2000,
            o,
        }
    }
}
impl Setup {
    fn start(self) -> (Speaker, Receiver<Event>, Arc<Counters>) {
        let c = Arc::new(Counters::default());
        let (c1, c2) = (c.clone(), c.clone());
        let (load_delay, synth_delay, per) = (self.load_delay, self.synth_delay, self.per_write);
        let load: Loader = Box::new(move || {
            std::thread::sleep(load_delay);
            c1.loads.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeTts {
                delay: synth_delay,
                c: c1.clone(),
            }) as Box<dyn Tts>)
        });
        let (s, r) = spawn(400, self.o, 1., move || Ok(FakeWin(c2, per)), load);
        (s, r, c)
    }
}

fn event(r: &Receiver<Event>) -> Event {
    r.recv_timeout(Duration::from_secs(3)).expect("event")
}
fn until(cond: impl Fn() -> bool, secs: u64) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !cond() {
        assert!(Instant::now() < end, "condition not reached");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn first_audio_after_first_chunk_only() {
    let mut s = Setup::default();
    s.o.load_at_start = true;
    s.synth_delay = Duration::from_millis(60);
    let (sp, r, c) = s.start();
    until(|| sp.model_stats().loaded, 2);
    // Let the phrase pre-render finish so it does not compete with the reply.
    until(|| sp.cache_ready(), 3);
    let before = c.generates.load(Ordering::SeqCst);
    let id = sp.say("First sentence here. Second sentence follows it. Third one ends.", Priority::Normal);
    let Event::Started {
        id: got,
        synthesis,
        cached,
        backend,
        ..
    } = event(&r)
    else {
        panic!()
    };
    assert_eq!((got, cached, backend), (id, false, "neural"));
    // One chunk is 60 ms; all three would be 180 ms.
    assert!(synthesis < Duration::from_millis(150), "{synthesis:?}");
    assert!(matches!(event(&r), Event::Finished { id: f, .. } if f == id));
    assert_eq!(c.generates.load(Ordering::SeqCst) - before, 3);
}

#[test]
fn falls_back_to_windows_while_loading() {
    let mut s = Setup::default();
    s.load_delay = Duration::from_millis(300);
    s.o.while_loading = WhileLoading::Windows;
    let (sp, r, _) = s.start();
    let a = sp.say("Hello there.", Priority::Normal);
    let Event::Started { id, backend, .. } = event(&r) else { panic!() };
    assert_eq!((id, backend), (a, "fake-windows"));
    assert!(matches!(event(&r), Event::Finished { .. }));
    // The model kept loading in the background.
    until(|| sp.model_stats().loaded, 2);
    sp.say("Hello again.", Priority::Normal);
    let Event::Started { backend, .. } = event(&r) else { panic!() };
    assert_eq!(backend, "neural");
}

#[test]
fn wait_mode_speaks_after_load() {
    let mut s = Setup::default();
    s.load_delay = Duration::from_millis(150);
    let (sp, r, c) = s.start();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(c.loads.load(Ordering::SeqCst), 0, "loads on first use only");
    sp.say("Hello there.", Priority::Normal);
    let Event::Started { backend, synthesis, .. } = event(&r) else {
        panic!()
    };
    assert_eq!(backend, "neural");
    assert!(synthesis >= Duration::from_millis(150));
    assert_eq!(c.loads.load(Ordering::SeqCst), 1);
}

#[test]
fn unloads_when_idle_and_reloads() {
    let mut s = Setup::default();
    s.o.idle_unload = Duration::from_millis(300);
    let (sp, r, c) = s.start();
    sp.say("Hello there.", Priority::Normal);
    assert!(matches!(event(&r), Event::Started { .. }));
    assert!(matches!(event(&r), Event::Finished { .. }));
    assert!(sp.model_stats().loaded);
    until(|| !sp.model_stats().loaded, 3);
    assert_eq!(c.drops.load(Ordering::SeqCst), 1);
    assert_eq!(sp.model_stats().unloads, 1);
    sp.say("Back again.", Priority::Normal);
    assert!(matches!(event(&r), Event::Started { backend: "neural", .. }));
    assert_eq!(c.loads.load(Ordering::SeqCst), 2);
    drop(sp);
    // Dropping the speaker ends both threads and frees the model.
    until(|| c.drops.load(Ordering::SeqCst) == 2, 3);
}

#[test]
fn stop_cuts_within_milliseconds_and_cancels_generation() {
    let mut s = Setup::default();
    s.per_write = 64;
    s.synth_delay = Duration::from_millis(40);
    let (sp, r, c) = s.start();
    let text = (0..12)
        .map(|i| format!("This is sentence number {i}."))
        .collect::<Vec<_>>()
        .join(" ");
    let id = sp.say(text, Priority::Normal);
    assert!(matches!(event(&r), Event::Started { .. }));
    std::thread::sleep(Duration::from_millis(100));
    let t = Instant::now();
    sp.stop();
    let Event::Stopped { id: got, at, spoken_chars } = event(&r) else {
        panic!()
    };
    assert_eq!(got, id);
    assert!(at - t < Duration::from_millis(20), "{:?}", at - t);
    assert!(spoken_chars < 80, "{spoken_chars}");
    assert!(!sp.is_speaking());
    std::thread::sleep(Duration::from_millis(150));
    assert!(c.generates.load(Ordering::SeqCst) < 12);
    // The next reply still works.
    sp.say("Next.", Priority::Normal);
    assert!(matches!(event(&r), Event::Started { .. }));
}

#[test]
fn urgent_interrupts_stream_and_duck_applies() {
    let mut s = Setup::default();
    s.per_write = 64;
    let (sp, r, c) = s.start();
    sp.duck(true);
    let a = sp.say("A long reply. With two sentences at least, and more.", Priority::Normal);
    assert!(matches!(event(&r), Event::Started { id, .. } if id == a));
    assert!(c.duck.load(Ordering::Acquire));
    sp.duck(false);
    until(|| !c.duck.load(Ordering::Acquire), 1);
    let b = sp.say("Urgent.", Priority::Urgent);
    assert!(matches!(event(&r), Event::Stopped { id, .. } if id == a));
    assert!(matches!(event(&r), Event::Started { id, .. } if id == b));
}

#[test]
fn phrases_render_in_background_and_persist() {
    let dir = std::env::temp_dir().join(format!("skyclimb-speak-phrases-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let model = dir.join("model");
    std::fs::create_dir_all(&model).unwrap();
    std::fs::write(model.join("model.json"), "{}").unwrap();
    let opts = |dir: &Path| {
        let mut s = Setup::default();
        s.o.model = model.clone();
        s.o.cache_dir = Some(dir.join("cache"));
        s
    };
    let (sp, r, c) = opts(&dir).start();
    assert!(!sp.cache_ready());
    sp.say("Hi.", Priority::Normal);
    assert!(matches!(event(&r), Event::Started { .. }));
    assert!(matches!(event(&r), Event::Finished { .. }));
    until(|| sp.cache_ready(), 3);
    sp.say("Done.", Priority::Normal);
    assert!(matches!(
        event(&r),
        Event::Started {
            cached: true,
            backend: "neural",
            ..
        }
    ));
    assert!(matches!(event(&r), Event::Finished { .. }));
    let rendered = c.generates.load(Ordering::SeqCst);
    assert!(rendered >= 6, "{rendered}");
    drop(sp);
    // A new speaker reads the phrases from disk: cached audio before any model load.
    let (sp, r, c) = opts(&dir).start();
    until(|| sp.cache_ready(), 1);
    sp.say("stopped", Priority::Normal);
    assert!(matches!(event(&r), Event::Started { cached: true, .. }));
    assert_eq!(c.loads.load(Ordering::SeqCst), 0);
    drop(sp);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn empty_and_rejected_text_never_starts() {
    let (sp, r, c) = Setup::default().start();
    sp.say("[pause]", Priority::Normal);
    assert!(matches!(event(&r), Event::Stopped { spoken_chars: 0, .. }));
    sp.say("OTP 123456", Priority::Normal);
    assert!(matches!(event(&r), Event::Stopped { spoken_chars: 0, .. }));
    assert_eq!(c.loads.load(Ordering::SeqCst), 0);
}

#[test]
fn offline_render_has_pauses() {
    let c = Arc::new(Counters::default());
    let mut t = FakeTts { delay: Duration::ZERO, c };
    let p = Prosody {
        variation: 0.,
        ..Default::default()
    };
    let r = render_with(&mut t, 1., 240, "One two. Three?", &p).unwrap();
    assert_eq!(r.chunks.len(), 2);
    // Two words plus 10 ms lead and 40 ms tail, a 300 ms pause, one word plus margins.
    let expect = (3200 + 160 + 640) + 4800 + (1600 + 160 + 640);
    assert_eq!(r.samples.len(), expect);
    assert_eq!(r.sample_rate, 16000);
}
