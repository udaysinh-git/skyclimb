use super::*;
struct Fake(Arc<AtomicBool>);
impl Synth for Fake {
    type Output = Self;
    fn synth(&mut self, s: &str) -> Result<Clip> {
        Ok(Clip {
            samples: vec![1; if s == "short" { 1 } else { 5000 }],
            rate: 22050,
            backend: "fake",
        })
    }
    fn open(&mut self, _: u32) -> Result<Self> {
        Ok(Self(self.0.clone()))
    }
}
impl Output for Fake {
    fn write(&mut self, data: &[i16], duck: bool) -> Result<(usize, usize)> {
        self.0.store(duck, Ordering::Release);
        Ok((data.len().min(10), 0))
    }
    fn start(&mut self) -> Result<()> {
        Ok(())
    }
    fn stop(&mut self) -> Result<()> {
        Ok(())
    }
}
fn setup() -> (Speaker, Receiver<Event>, Arc<AtomicBool>) {
    let duck = Arc::<AtomicBool>::default();
    let a = duck.clone();
    let (s, r) = spawn(240, move || Ok(Fake(a)));
    (s, r, duck)
}
fn event(r: &Receiver<Event>) -> Event {
    r.recv_timeout(Duration::from_secs(2)).unwrap()
}
#[test]
fn ordering() {
    let (s, r, _) = setup();
    let a = s.say("short", Priority::Normal);
    let b = s.say("short", Priority::Normal);
    let mut prev = Instant::now() - Duration::from_secs(1);
    for expected in [a, b] {
        let Event::Started { id, at, .. } = event(&r) else { panic!() };
        assert_eq!(id, expected);
        assert!(at >= prev);
        let Event::Finished { id, at: end } = event(&r) else { panic!() };
        assert_eq!(id, expected);
        assert!(end >= at);
        prev = end;
    }
    assert!(!s.is_speaking())
}
#[test]
fn urgent_preserves_backlog() {
    let (s, r, _) = setup();
    let a = s.say("first", Priority::Normal);
    assert!(matches!(event(&r),Event::Started{id,..}if id==a));
    assert!(s.is_speaking());
    let b = s.say("second", Priority::Normal);
    let c = s.say("urgent", Priority::Urgent);
    assert!(matches!(event(&r),Event::Stopped{id,..}if id==a));
    assert!(matches!(event(&r),Event::Started{id,..}if id==c));
    s.stop_current();
    assert!(matches!(event(&r),Event::Stopped{id,..}if id==c));
    assert!(matches!(event(&r),Event::Started{id,..}if id==b));
}
#[test]
fn stop_clears() {
    let (s, r, _) = setup();
    let a = s.say("long", Priority::Normal);
    assert!(matches!(event(&r), Event::Started { .. }));
    let b = s.say("next", Priority::Normal);
    s.stop();
    let mut ids = vec![];
    for _ in 0..2 {
        let Event::Stopped { id, .. } = event(&r) else { panic!() };
        ids.push(id)
    }
    ids.sort();
    assert_eq!(ids, [a, b]);
    assert!(!s.is_speaking());
}
#[test]
fn duck_resumes() {
    let (s, r, duck) = setup();
    s.duck(true);
    s.say("long", Priority::Normal);
    assert!(matches!(event(&r), Event::Started { .. }));
    assert!(duck.load(Ordering::Acquire));
    s.duck(false);
    let until = Instant::now() + Duration::from_secs(1);
    while duck.load(Ordering::Acquire) {
        assert!(Instant::now() < until);
        std::thread::yield_now()
    }
    assert!(s.is_speaking());
}
#[test]
fn cache_limits() {
    let mut c = Cache::default();
    let clip = Arc::new(Clip {
        rate: 22050,
        samples: vec![0; 300000],
        backend: "fake",
    });
    c.insert("Other", clip.clone());
    assert!(c.clips.is_empty());
    for p in PHRASES {
        c.insert(p, clip.clone())
    }
    assert_eq!(c.bytes, 600000);
    assert_eq!(c.clips.len(), 1);
}
#[test]
fn cache_hit() {
    let (s, r, _) = setup();
    let until = Instant::now() + Duration::from_secs(2);
    while !s.cache_ready() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(2))
    }
    s.say("Done", Priority::Normal);
    assert!(matches!(
        event(&r),
        Event::Started {
            cached: true,
            synthesis: Duration::ZERO,
            ..
        }
    ));
}
#[test]
fn rejected_text_never_starts() {
    let (s, r, _) = setup();
    s.say("OTP 123456", Priority::Normal);
    assert!(matches!(event(&r), Event::Stopped { spoken_chars: 0, .. }));
    assert!(!s.is_speaking());
}

#[test]
fn stop_during_synthesis_prevents_start() {
    struct Held(Receiver<()>, Sender<()>);
    impl Synth for Held {
        type Output = Fake;
        fn synth(&mut self, text: &str) -> Result<Clip> {
            if text == "hold" {
                self.1.send(()).unwrap();
                self.0.recv().unwrap();
            }
            Fake(Arc::default()).synth(text)
        }
        fn open(&mut self, _: u32) -> Result<Fake> {
            Ok(Fake(Arc::default()))
        }
    }
    let (go, wait) = mpsc::channel();
    let (ready, signal) = mpsc::channel();
    let (s, r) = spawn(240, move || Ok(Held(wait, ready)));
    let a = s.say("hold", Priority::Normal);
    signal.recv_timeout(Duration::from_secs(2)).unwrap();
    s.say("queued", Priority::Normal);
    s.stop();
    go.send(()).unwrap();
    assert!(matches!(event(&r),Event::Stopped{id,spoken_chars:0,..} if id==a));
    assert!(matches!(event(&r), Event::Stopped { spoken_chars: 0, .. }));
}
#[test]
fn locale_before_quality() {
    let v = |language: &str, natural| Voice {
        name: String::new(),
        language: language.into(),
        gender: "unknown",
        natural,
    };
    assert!(v("en-IN", false).rank() < v("en-GB", true).rank());
    assert!(v("en-GB", true).rank() < v("en-GB", false).rank());
    assert!(v("en-GB", false).rank() < v("en-US", false).rank());
}
