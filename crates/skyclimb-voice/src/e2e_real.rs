//! `skyclimb-voice e2e --real`: the pop-up's whole path against the real engine and a real Claude Code
//! session. Speech clips are generated to WAV files (never played) and fed in real time through the
//! recogniser, instant commands, release gate, the Claude Code bridge (`--model sonnet`, skyclimb MCP
//! tools only), the real `skyclimb serve` and its control pipe, and the silent speaker.
//!
//! Everything happens in one `skyclimb test-window --guide` this run starts (on the monitor at x=2560
//! when there is one): the server is told to list only that process's windows
//! (`SKYCLIMB_TEST_ONLY_PID`), launches are off, pointer words resolve only to test points inside it
//! (`testpoint`), and instant window commands may touch only it. The user's part of a guide is played
//! with UI Automation pattern calls from `skyclimb test-probe`, and results are checked by reading the
//! window's state the same way.
//!
//! Scenarios: `batch` (one spoken multi-step task), `approval` ("send it", then "yes, four seven"),
//! `guide` ("show me how to export this as a PDF", with why, go back, repeat and "do this step for
//! me"), `point` ("what is this" over the Send button) and `stop` (a long task stopped by voice).
//!
//! `skyclimb-voice e2e --real [--only a,b] [--claude PATH] [--claude-model sonnet]`

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use skyclimb_winops as ops;

use crate::app::{self, BrainChoice, ControlChoice, CoreOpts, Ev, Input, SttChoice};
use crate::brain::{BrainConfig, McpServer};
use crate::timing;

const TITLE: &str = "skyclimb voice e2e";

const BATCH: &str = "set the subject to quarterly report and export it as a PDF";
const SEND: &str = "click the send button";
const YES: &str = "yes, four seven";
const SHOW: &str = "show me how to export this as a PDF";
const BACK: &str = "go back";
const DO_STEP: &str = "do this step for me";
const WHAT: &str = "what is this";
const LONG: &str = "write a long paragraph about the history of weather forecasting in the notes box";
const STOP: &str = "stop";
const SCROLL: &str = "scroll down";
const RESUME: &str = "resume, four seven";
const RAMBLE: &str = "okay so um can you put this window on the left please thanks";
const NUMBERS: &str = "show numbers for buttons";
const CLICK_ONE: &str = "click one";
const HIDE: &str = "hide numbers";
const DICTATE: &str = "start dictation";
const HELLO: &str = "hello world";
const SCRATCH: &str = "scratch that";
const GOODBYE: &str = "see you soon";
const END_DICTATION: &str = "stop dictation";
const NATURAL_SCROLL: &str = "can you scroll down a bit";
const NATURAL_OPEN: &str = "open notepad please";
const PHRASES: &[&str] = &[
    BATCH,
    SEND,
    YES,
    SHOW,
    BACK,
    DO_STEP,
    WHAT,
    LONG,
    STOP,
    SCROLL,
    RESUME,
    RAMBLE,
    NUMBERS,
    CLICK_ONE,
    HIDE,
    DICTATE,
    HELLO,
    SCRATCH,
    GOODBYE,
    END_DICTATION,
    NATURAL_SCROLL,
    NATURAL_OPEN,
    "yes",
];

const PROMPT: &str = "This is a test session. The only window you may use is the one titled 'skyclimb voice e2e' \
(windows with filter 'skyclimb voice e2e' finds it). Never read, focus or act on any other window and never launch apps.";

/// The test window process; closed when dropped.
struct TestWin {
    child: Child,
    pid: u32,
    hwnd: isize,
}

impl Drop for TestWin {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_testwin(sky: &Path) -> Result<TestWin, String> {
    let mons = ops::monitors().value;
    let at = mons
        .iter()
        .find(|m| m.bounds.left == 2560)
        .map(|m| (m.work.left + 80, m.work.top + 80))
        .unwrap_or((80, 80));
    let child = Command::new(sky)
        .args(["test-window", "--guide", "--title", TITLE, "--at", &format!("{},{}", at.0, at.1)])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("test window: {e}"))?;
    let pid = child.id();
    let t = Instant::now();
    loop {
        if let Some(w) = ops::list_windows().value.into_iter().find(|w| w.pid == pid && w.title == TITLE) {
            println!("test window pid {pid} at ({}, {})", w.frame.left, w.frame.top);
            return Ok(TestWin { child, pid, hwnd: w.hwnd });
        }
        if t.elapsed() > Duration::from_secs(8) {
            return Err("the test window did not appear (session locked?)".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `skyclimb test-probe --pid P ...`, one line of output.
fn probe(sky: &Path, pid: u32, args: &[&str]) -> Result<String, String> {
    let out = Command::new(sky)
        .args(["test-probe", "--pid", &pid.to_string()])
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .rfind(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string())
}

fn state(sky: &Path, pid: u32) -> Value {
    probe(sky, pid, &["state"])
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

/// Feeds the core 20 ms of audio at a time, like a microphone: queued clips, else silence.
struct Feeder {
    tx: Sender<(Vec<f32>, Sender<Instant>)>,
}

impl Feeder {
    fn start(core: Sender<Ev>) -> Feeder {
        let (tx, rx) = mpsc::channel::<(Vec<f32>, Sender<Instant>)>();
        let _ = std::thread::Builder::new().name("feeder".into()).spawn(move || {
            let mut cur: Option<(Vec<f32>, usize, Sender<Instant>)> = None;
            let start = Instant::now();
            let mut i: u64 = 0;
            loop {
                i += 1;
                let due = start + Duration::from_millis(20 * i);
                let now = Instant::now();
                if due > now {
                    std::thread::sleep(due - now);
                }
                if cur.is_none() {
                    match rx.try_recv() {
                        Ok((a, done)) => cur = Some((a, 0, done)),
                        Err(mpsc::TryRecvError::Disconnected) => return,
                        Err(_) => {}
                    }
                }
                let chunk = match &mut cur {
                    Some((a, pos, _)) => {
                        let end = (*pos + 320).min(a.len());
                        let mut c = a[*pos..end].to_vec();
                        c.resize(320, 0.0);
                        *pos = end;
                        c
                    }
                    None => vec![0.0; 320],
                };
                if core.send(Ev::Audio(chunk, Instant::now())).is_err() {
                    return;
                }
                if let Some((a, pos, done)) = &cur
                    && *pos >= a.len()
                {
                    let _ = done.send(Instant::now());
                    cur = None;
                }
            }
        });
        Feeder { tx }
    }

    /// Plays a clip; returns when its last sample went in (the end of speech, within 30 ms).
    fn say(&self, clip: &[f32]) -> Instant {
        let (dtx, drx) = mpsc::channel();
        let _ = self.tx.send((clip.to_vec(), dtx));
        drx.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| Instant::now())
    }
}

/// Timing events from the core, kept per scenario.
struct Obs {
    rx: Receiver<(String, f64, Value)>,
    log: Vec<(String, f64, Value)>,
}

impl Obs {
    fn drain(&mut self) {
        while let Ok(e) = self.rx.try_recv() {
            self.log.push(e);
        }
    }

    /// Waits for an event from `from` on that `pred` accepts. Returns its index.
    fn wait(&mut self, from: usize, timeout: Duration, pred: impl Fn(&str, &Value) -> bool) -> Option<usize> {
        let end = Instant::now() + timeout;
        let mut seen = from;
        loop {
            self.drain();
            if let Some(i) = self.log[seen..].iter().position(|(n, _, v)| pred(n, v)) {
                return Some(seen + i);
            }
            seen = self.log.len();
            if Instant::now() >= end {
                return None;
            }
            match self.rx.recv_timeout(Duration::from_millis(50)) {
                Ok(e) => self.log.push(e),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return None,
            }
        }
    }

    fn since(&mut self, from: usize) -> &[(String, f64, Value)] {
        self.drain();
        &self.log[from..]
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

/// One row of the result table.
#[derive(Default)]
struct Row {
    name: &'static str,
    heard: Vec<String>,
    tools: Vec<String>,
    first_action_ms: Option<f64>,
    done_ms: Option<f64>,
    tokens_in: u64,
    tokens_out: u64,
    turns: u32,
    ok: bool,
    notes: Vec<String>,
}

impl Row {
    fn fill(&mut self, ev: &[(String, f64, Value)], speech_end: f64) {
        for (n, t, v) in ev {
            match n.as_str() {
                "clause_stable" => self.heard.push(s(v, "text")),
                "tool_call" => {
                    self.tools.push(s(v, "tool"));
                    if self.first_action_ms.is_none() {
                        self.first_action_ms = Some(t - speech_end);
                    }
                }
                "direct_done" if self.first_action_ms.is_none() => self.first_action_ms = Some(t - speech_end),
                "usage" => {
                    let u = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
                    self.tokens_in += u("input") + u("cache_read") + u("cache_write");
                    self.tokens_out += u("output");
                    self.turns += 1;
                }
                _ => {}
            }
        }
    }
}

/// Before each scenario: an approval still open from the last one is denied (so the next answer cannot
/// land on it), a guide still running is stopped, and the test window is put back as it starts (menus
/// and dialogs closed, status, Subject and Notes as at start; `test-probe reset`), so no scenario sees
/// what the one before left (the guide once left the Export dialog open under "what is this").
fn fresh(tx: &Sender<Ev>, obs: &mut Obs, sky: &Path, pid: u32, link: &mut crate::control::Pipe) {
    let _ = tx.send(Ev::ApproveAny(false));
    let _ = crate::control::Link::send(link, "guide stop");
    if let Err(e) = probe(sky, pid, &["reset"]) {
        println!("test window reset failed: {e}");
    }
    std::thread::sleep(Duration::from_millis(500));
    obs.drain();
}

/// Polls the window state until `cond` holds; returns the timing-log ms when it did.
fn until_state(sky: &Path, pid: u32, timeout: Duration, cond: impl Fn(&Value) -> bool) -> Option<f64> {
    let end = Instant::now() + timeout;
    loop {
        let st = state(sky, pid);
        if cond(&st) {
            return Some(timing::ms(Instant::now()));
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let a = crate::Args(args.to_vec());
    let only: Option<Vec<String>> = a.value("--only").map(|s| s.split(',').map(|x| x.trim().to_string()).collect());
    let want = |n: &str| only.as_ref().is_none_or(|o| o.iter().any(|x| x == n));
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let sky = me.with_file_name("skyclimb.exe");
    if !sky.is_file() {
        return Err(format!("{} not found (build the workspace)", sky.display()));
    }
    let spec = crate::speech_model(&a)?.spec();
    let model_dir = spec.dir();
    crate::stt::ModelFiles::find(&model_dir).map_err(|e| format!("{e} (run skyclimb-voice download-model)"))?;
    timing::init(false, a.flag("--echo-timing"));
    // Claude Code and its server die with this process, however it ends.
    crate::sys::kill_children_on_exit();
    let (otx, orx) = mpsc::channel();
    timing::observe(otx);
    let mut obs = Obs { rx: orx, log: Vec::new() };
    let clips_dir = crate::paths::data_dir().join("e2e-clips");
    let clips = crate::e2e::make_clips_for(&clips_dir, PHRASES)?;
    let clip = |p: &str| -> Result<Vec<f32>, String> {
        let f: &PathBuf = &clips.iter().find(|(x, _)| x == p).ok_or("clip missing")?.1;
        crate::e2e::load_trimmed(f)
    };

    let tw = spawn_testwin(&sky)?;
    let pipe = format!("skyclimb-voice-e2e-{}", std::process::id());
    let cfg = BrainConfig {
        claude: a.value("--claude").unwrap_or_else(|| "claude".into()),
        model: a.value("--claude-model").unwrap_or_else(|| "sonnet".into()),
        server: McpServer::Skyclimb { exe: sky.clone() },
        pipe: pipe.clone(),
        // No stop chord in this server (the owner's own sessions may hold it); test points on.
        // --quiet-ms 0: the owner keeps working at this machine, and the takeover guard would read his
        // mouse as taking over our test window. Every step here is a UIA call on our own window.
        server_args: vec![
            "--test-control".into(),
            "--stop-key".into(),
            "off".into(),
            "--quiet-ms".into(),
            "0".into(),
        ],
        server_env: vec![("SKYCLIMB_TEST_ONLY_PID".into(), tw.pid.to_string())],
        extra_prompt: Some(PROMPT.into()),
        attach: false,
    };
    let opts = CoreOpts {
        input: Input::Feed,
        stt: SttChoice::Local {
            model_dir,
            stt: crate::stt::SttOpts {
                offline_only: crate::speech_model(&a)?.offline(),
                ..crate::stt::SttOpts::default()
            },
            listen: crate::listen::ListenOpts::default(),
        },
        release: crate::release::ReleaseOpts::default(),
        brain: BrainChoice::Claude(cfg),
        control: ControlChoice::Pipe(pipe.clone()),
        console_transcripts: false,
        perceive: false,
        keyterm_titles: false,
        autostart: false,
        unload_after: None,
        speak: crate::speech::Verbosity::Brief,
        speak_silent: true,
        barge_db: -32.0,
        instant: true,
        allowed: Some(vec![(tw.hwnd, tw.pid)]),
        report: true,
        listen_at_start: crate::ui::Listen::Listening,
        mic: None,
        cues: Some(false),
        keys: Default::default(),
        persist: false,
        // The card's code is fixed so the spoken answer can carry it ("yes, four seven").
        fixed_code: Some("47".into()),
        voiceid_profile: None,
        other_audio: Some(crate::media::OtherAudio::manual()),
    };
    let (tx, rx) = mpsc::channel();
    let core_tx = tx.clone();
    let core = std::thread::Builder::new()
        .name("core".into())
        .spawn(move || app::run(opts, core_tx, rx, None, String::new()))
        .map_err(|e| e.to_string())?;
    let feeder = Feeder::start(tx.clone());

    let result = (|| -> Result<Vec<Row>, String> {
        let t0 = Instant::now();
        obs.wait(0, Duration::from_secs(120), |n, _| n == "primed")
            .ok_or("Claude Code was not ready within 120 s")?;
        let primed_ms = t0.elapsed().as_millis();
        // The server's pipe (Claude Code started it before the priming turn).
        let mut link = crate::control::Pipe { name: pipe.clone() };
        let t1 = Instant::now();
        loop {
            match crate::control::Link::send(&mut link, "status") {
                Ok(r) if r.starts_with("mode") => break,
                Ok(r) => return Err(format!("control pipe answered {r:?}")),
                Err(_) if t1.elapsed() < Duration::from_secs(20) => std::thread::sleep(Duration::from_millis(200)),
                Err(e) => return Err(format!("control pipe: {e}")),
            }
        }
        println!("Claude Code primed after {primed_ms} ms; engine pipe {pipe} answers");
        // From here the engine resolves "this" only at test points inside the test window.
        let (x, y) = probe(&sky, tw.pid, &["center", "Subject:"])?
            .split_once(' ')
            .and_then(|(x, y)| Some((x.parse::<i32>().ok()?, y.parse::<i32>().ok()?)))
            .ok_or("no Subject: label")?;
        crate::control::Link::send(&mut link, &format!("testpoint {x} {y} {}", tw.pid))?;
        obs.wait(0, Duration::from_secs(10), |n, v| n == "guide_subscribed" && v["ok"] == json!(true))
            .ok_or("the pop-up did not subscribe to guide events")?;

        let mut rows = Vec::new();

        // (a) One spoken multi-step task, done in one batch.
        fresh(&tx, &mut obs, &sky, tw.pid, &mut link);
        if want("batch") {
            let from = obs.log.len();
            let mut r = Row {
                name: "a batch",
                ..Row::default()
            };
            let end = timing::ms(feeder.say(&clip(BATCH)?));
            let done = until_state(&sky, tw.pid, Duration::from_secs(60), |st| {
                st["subject"].as_str().is_some_and(|x| x.eq_ignore_ascii_case("quarterly report")) && st["status"] == json!("Exported PDF")
            });
            obs.wait(from, Duration::from_secs(30), |n, _| n == "turn_end");
            r.done_ms = done.map(|d| d - end);
            r.fill(obs.since(from), end);
            r.ok = done.is_some();
            let batches = r.tools.iter().filter(|t| *t == "batch").count();
            r.notes.push(format!("{batches} batch call(s); state {}", state(&sky, tw.pid)));
            rows.push(r);
        }

        fresh(&tx, &mut obs, &sky, tw.pid, &mut link);
        // (b) Approval: "send it", the question, "yes send it".
        if want("approval") {
            let from = obs.log.len();
            let mut r = Row {
                name: "b approval",
                ..Row::default()
            };
            let end = timing::ms(feeder.say(&clip(SEND)?));
            let asked = obs.wait(from, Duration::from_secs(60), |n, _| n == "approval_asked");
            if let Some(i) = asked {
                let q = obs.log[from..]
                    .iter()
                    .rfind(|(n, _, v)| n == "say" && v["urgent"] == json!(true))
                    .map(|(_, _, v)| s(v, "text"))
                    .unwrap_or_default();
                r.notes.push(format!(
                    "asked {} ms after speech end, question spoken: {q:?}",
                    (obs.log[i].1 - end).round()
                ));
                // A spoken answer counts only once the question has been said in full.
                obs.wait(i, Duration::from_secs(20), |n, _| n == "approval_said");
                std::thread::sleep(Duration::from_millis(300));
                let yes_end = timing::ms(feeder.say(&clip(if q.contains("four seven") { YES } else { "yes" })?));
                let ans = obs.wait(from, Duration::from_secs(10), |n, _| n == "approval_answer");
                if let Some(j) = ans {
                    r.notes.push(format!(
                        "answer {} ({} ms after \"yes\" ended)",
                        obs.log[j].2["approved"],
                        (obs.log[j].1 - yes_end).round()
                    ));
                }
            } else {
                r.notes.push("no approval was asked".into());
            }
            let done = until_state(&sky, tw.pid, Duration::from_secs(60), |st| st["status"] == json!("Sent"));
            obs.wait(from, Duration::from_secs(30), |n, v| n == "turn_end" && !s(v, "reply").is_empty());
            r.done_ms = done.map(|d| d - end);
            r.fill(obs.since(from), end);
            r.ok = done.is_some() && asked.is_some();
            rows.push(r);
        }

        fresh(&tx, &mut obs, &sky, tw.pid, &mut link);
        // (d) "what is this" with the test point on Send.
        if want("point") {
            let from = obs.log.len();
            let mut r = Row {
                name: "d point",
                ..Row::default()
            };
            let (x, y) = probe(&sky, tw.pid, &["center", "Send"])?
                .split_once(' ')
                .and_then(|(x, y)| Some((x.parse::<i32>().ok()?, y.parse::<i32>().ok()?)))
                .ok_or("no Send button")?;
            crate::control::Link::send(&mut link, &format!("testpoint {x} {y} {}", tw.pid))?;
            let end = timing::ms(feeder.say(&clip(WHAT)?));
            let te = obs.wait(from, Duration::from_secs(60), |n, v| {
                n == "turn_end" && !v["cancelled"].as_bool().unwrap_or(false)
            });
            // The answer is spoken right after the turn ends.
            if let Some(i) = te {
                obs.wait(i, Duration::from_secs(2), |n, _| n == "say");
            }
            let ev = obs.since(from).to_vec();
            let pointed = ev.iter().find(|(n, _, _)| n == "pointed").map(|(_, _, v)| s(v, "text"));
            let reply = te.map(|i| s(&obs.log[i].2, "reply")).unwrap_or_default();
            let spoken = ev.iter().any(|(n, _, v)| n == "say" && !s(v, "text").is_empty());
            r.done_ms = te.map(|i| obs.log[i].1 - end);
            r.fill(&ev, end);
            r.ok = pointed.as_deref().is_some_and(|p| p.contains("Send")) && reply.to_lowercase().contains("send") && spoken;
            r.notes
                .push(format!("engine pointed at {pointed:?}; reply {reply:?}; spoken {spoken}"));
            rows.push(r);
        }

        fresh(&tx, &mut obs, &sky, tw.pid, &mut link);
        // (e) A long task, stopped by voice while the model works on it.
        if want("stop") {
            let from = obs.log.len();
            let mut r = Row {
                name: "e stop",
                ..Row::default()
            };
            let before = state(&sky, tw.pid)["notes"].clone();
            let end = timing::ms(feeder.say(&clip(LONG)?));
            obs.wait(from, Duration::from_secs(20), |n, _| n == "sent");
            std::thread::sleep(Duration::from_millis(1200));
            let stop_end = timing::ms(feeder.say(&clip(STOP)?));
            let st = obs.wait(from, Duration::from_secs(10), |n, _| n == "interrupt_sent" || n == "stop_local");
            let cancelled = obs.wait(from, Duration::from_secs(20), |n, v| {
                n == "turn_end" && v["cancelled"] == json!(true)
            });
            std::thread::sleep(Duration::from_secs(4));
            let after = state(&sky, tw.pid)["notes"].clone();
            r.done_ms = st.map(|i| obs.log[i].1 - stop_end);
            r.fill(obs.since(from), end);
            r.ok = st.is_some() && cancelled.is_some() && before == after;
            r.notes.push(format!(
                "stop handled {} ms after \"stop\" ended; turn cancelled {}; notes unchanged 4 s later {}",
                r.done_ms.map_or("-".into(), |v| format!("{v:.0}")),
                cancelled.is_some(),
                before == after
            ));
            rows.push(r);
        }
        fresh(&tx, &mut obs, &sky, tw.pid, &mut link);
        // (g) Resume by voice with the two digits shown on the bar (fixed to 47 in this run).
        if want("resume") || want("stop") {
            let from = obs.log.len();
            let mut r = Row {
                name: "g resume",
                ..Row::default()
            };
            let end = timing::ms(feeder.say(&clip(RESUME)?));
            let u = obs.wait(from, Duration::from_secs(8), |n, v| n == "utterance" && s(v, "path") == "resume");
            let status = crate::control::Link::send(&mut link, "status").unwrap_or_default();
            r.done_ms = u.map(|i| obs.log[i].1 - end);
            r.fill(obs.since(from), end);
            r.ok = u.is_some() && !status.contains("stopped g");
            r.notes.push(format!("engine status after: {status:?}"));
            rows.push(r);
        }
        fresh(&tx, &mut obs, &sky, tw.pid, &mut link);
        // (c) Guide: the model starts it; the simulated user follows, asks why, goes back, asks for a
        // repeat and has the last step done for them.
        if want("guide") {
            let from = obs.log.len();
            let mut r = Row {
                name: "c guide",
                ..Row::default()
            };
            let end = timing::ms(feeder.say(&clip(SHOW)?));
            let t = Instant::now();
            let (mut asked_why, mut went_back, mut repeated, mut did_step) = (false, false, false, false);
            let mut steps_seen = 0;
            let mut sync = Vec::new();
            let mut cursor = from;
            let mut finished = false;
            while t.elapsed() < Duration::from_secs(150) && !finished {
                let Some(i) = obs.wait(cursor, Duration::from_secs(40), |n, v| {
                    n == "guide_event" && matches!(s(v, "event").as_str(), "step" | "finished" | "stopped" | "failed")
                }) else {
                    r.notes.push("no further guide event within 40 s".into());
                    break;
                };
                cursor = i + 1;
                let v = obs.log[i].2.clone();
                let at = obs.log[i].1;
                match s(&v, "event").as_str() {
                    "finished" => {
                        finished = true;
                        continue;
                    }
                    "stopped" | "failed" => {
                        r.notes.push(format!("guide {}: {}", s(&v, "event"), s(&v, "text")));
                        break;
                    }
                    _ => {}
                }
                steps_seen += 1;
                let say = v["say"].as_str().unwrap_or("").to_string();
                let text = format!("{} {}", say, s(&v, "text")).to_lowercase();
                // The step's line is spoken right after its marks are up.
                if let Some(j) = obs.wait(i, Duration::from_secs(3), |n, x| {
                    n == "say" && !say.is_empty() && s(x, "text") == say
                }) {
                    sync.push((obs.log[j].1 - at).round());
                }
                r.notes.push(format!("step {}/{}: {say:?}", v["step"], v["of"]));
                std::thread::sleep(Duration::from_millis(400));
                let sim = |args: &[&str]| probe(&sky, tw.pid, args);
                // The simulated user follows the screen: what is open decides the next move.
                let st = state(&sky, tw.pid);
                let open = st["open"].to_string();
                let dialog = open.contains("Export\"") || st["format"].is_string();
                let pdf = st["format"] == json!("PDF");
                if dialog && pdf {
                    // Format already PDF: the Save step. Have it done by voice.
                    did_step = true;
                    let k = obs.log.len();
                    feeder.say(&clip(DO_STEP)?);
                    let ok = obs
                        .wait(k, Duration::from_secs(6), |n, x| n == "guide_command" && s(x, "cmd") == "DoStep")
                        .is_some();
                    r.notes.push(format!("said \"do this step for me\": sent do-step {ok}"));
                } else if dialog {
                    if !repeated {
                        repeated = true;
                        let k = obs.log.len();
                        let _ = tx.send(Ev::Line("repeat".into(), Instant::now()));
                        let ok = obs
                            .wait(k, Duration::from_secs(3), |n, x| n == "say" && s(x, "text") == say)
                            .is_some();
                        r.notes.push(format!("typed \"repeat\": line said again {ok}"));
                    }
                    sim(&["combo", "1"])?;
                } else if !open.contains("File menu") {
                    sim(&["invoke", "File"])?;
                } else if text.contains("file") && !text.contains("export") {
                    // After "go back" the File menu is still open: the user picks Export… from it,
                    // and the guide jumps over the step that is already done.
                    sim(&["invoke", "Export\u{2026}"])?;
                    r.notes.push("menu still open after going back: picked Export… directly".into());
                } else if open.contains("File menu") {
                    if !asked_why {
                        asked_why = true;
                        let k = obs.log.len();
                        let _ = tx.send(Ev::Line("why".into(), Instant::now()));
                        let ok = obs.wait(k, Duration::from_secs(3), |n, _| n == "say").is_some();
                        r.notes.push(format!("typed \"why\": answered aloud {ok}"));
                    }
                    if !went_back {
                        went_back = true;
                        let k = obs.log.len();
                        feeder.say(&clip(BACK)?);
                        let ok = obs
                            .wait(k, Duration::from_secs(6), |n, x| n == "guide_event" && s(x, "event") == "back")
                            .is_some();
                        r.notes.push(format!("said \"go back\": engine went back {ok}"));
                        continue;
                    }
                    sim(&["invoke", "Export\u{2026}"])?;
                } else {
                    r.notes.push(format!("did not recognise the step {text:?}; skipping it by voice"));
                    let _ = tx.send(Ev::Line("next".into(), Instant::now()));
                }
            }
            let done = until_state(&sky, tw.pid, Duration::from_secs(10), |st| st["status"] == json!("Exported PDF"));
            // What the engine told the model on the way: real names of guessed controls, lists or menus
            // to open first, missing controls, the watchdog.
            let told: Vec<String> = obs
                .since(from)
                .iter()
                .filter(|(n, _, v)| {
                    n == "guide_event" && matches!(s(v, "event").as_str(), "renamed" | "via" | "missing" | "stuck" | "wrong" | "jumped")
                })
                .map(|(_, _, v)| format!("{}: {}", s(v, "event"), s(v, "text")))
                .collect();
            r.notes.extend(told);
            let spoke_ends = obs.since(from).iter().filter(|(n, _, _)| n == "spoke_end").count();
            r.done_ms = done.map(|d| d - end);
            r.fill(obs.since(from), end);
            r.ok = finished && done.is_some() && went_back && did_step;
            r.notes.push(format!(
                "{steps_seen} step events; say after marks (ms): {sync:?}; spoke-end sent {spoke_ends} times"
            ));
            rows.push(r);
            // Whatever happened, the next scenarios start in act mode with the dialog closed.
            if state(&sky, tw.pid)["open"].to_string().contains("Export\"") {
                let _ = probe(&sky, tw.pid, &["invoke", "Cancel"]);
            }
            let _ = crate::control::Link::send(&mut link, "guide stop");
            let _ = tx.send(Ev::Line("act mode".into(), Instant::now()));
            std::thread::sleep(Duration::from_millis(800));
            let st = crate::control::Link::send(&mut link, "status").unwrap_or_default();
            println!("after the guide: engine {st:?}");
        }
        fresh(&tx, &mut obs, &sky, tw.pid, &mut link);
        // The instant scenarios act on the window in front: bring our test window forward for them
        // (only our own window), and give the previous one back afterwards.
        let prev_fg = crate::sys::foreground();
        let front = |obs_note: &mut Vec<String>| {
            let rep = ops::focus(tw.hwnd);
            std::thread::sleep(Duration::from_millis(300));
            let fg = crate::sys::foreground();
            obs_note.push(format!(
                "test window brought forward: {:?}, in front now {}",
                rep.status,
                fg == tw.hwnd
            ));
        };
        // (h) A rambling instant command: filler dropped, run locally with no model turn.
        if want("ramble") {
            let from = obs.log.len();
            let mut r = Row {
                name: "h ramble",
                ..Row::default()
            };
            front(&mut r.notes);
            let before = ops::list_windows().value.into_iter().find(|w| w.hwnd == tw.hwnd).map(|w| w.frame);
            let end = timing::ms(feeder.say(&clip(RAMBLE)?));
            let u = obs.wait(from, Duration::from_secs(8), |n, v| {
                n == "utterance" && s(v, "path").starts_with("instant")
            });
            std::thread::sleep(Duration::from_millis(500));
            let after = ops::list_windows().value.into_iter().find(|w| w.hwnd == tw.hwnd).map(|w| w.frame);
            let model = obs.since(from).iter().any(|(n, _, _)| n == "sent");
            if let Some(i) = u {
                let v = &obs.log[i].2;
                r.first_action_ms = v["last_word_to_fire_ms"].as_f64();
                r.done_ms = v["last_word_to_done_ms"].as_f64();
            }
            r.fill(obs.since(from), end);
            r.ok = u.is_some() && !model && before != after;
            r.notes
                .push(format!("frame before {before:?}, after {after:?}; model turn used {model}"));
            // Put it back where it was for the next scenarios.
            let _ = tx.send(Ev::Line("undo that".into(), Instant::now()));
            std::thread::sleep(Duration::from_millis(800));
            rows.push(r);
        }
        fresh(&tx, &mut obs, &sky, tw.pid, &mut link);
        // (i) "show numbers for buttons", then "click one": the engine's voice operation clicks the
        // control tagged 1 through the normal act path.
        if want("numbers") {
            let from = obs.log.len();
            let mut r = Row {
                name: "i numbers",
                ..Row::default()
            };
            front(&mut r.notes);
            let before = state(&sky, tw.pid);
            let end = timing::ms(feeder.say(&clip(NUMBERS)?));
            let shown = obs.wait(from, Duration::from_secs(8), |n, v| {
                n == "direct_done" && s(v, "reply").contains("hints shown")
            });
            let k = obs.log.len();
            let click_end = timing::ms(feeder.say(&clip(CLICK_ONE)?));
            let picked = obs.wait(k, Duration::from_secs(8), |n, _| n == "direct_done");
            std::thread::sleep(Duration::from_millis(600));
            let after = state(&sky, tw.pid);
            let reply = picked.map(|i| s(&obs.log[i].2, "reply")).unwrap_or_default();
            r.first_action_ms = shown.map(|i| obs.log[i].1 - end);
            r.done_ms = picked.map(|i| obs.log[i].1 - click_end);
            r.fill(obs.since(from), end);
            let model = obs.since(from).iter().any(|(n, _, _)| n == "sent");
            r.ok = shown.is_some() && picked.is_some() && before != after && !model;
            r.notes.push(format!(
                "tags shown {}; click reply {reply:?}; window state changed {}; model turn used {model}",
                shown.map(|i| s(&obs.log[i].2, "reply")).unwrap_or_default(),
                before != after
            ));
            feeder.say(&clip(HIDE)?);
            // Close whatever the click opened (a menu) so the next scenario starts clean.
            let _ = probe(&sky, tw.pid, &["invoke", "File"]);
            std::thread::sleep(Duration::from_millis(400));
            rows.push(r);
        }
        fresh(&tx, &mut obs, &sky, tw.pid, &mut link);
        // (j) Dictation into the notes field, "scratch that" removes exactly the last phrase.
        if want("dictation") {
            let from = obs.log.len();
            let mut r = Row {
                name: "j dictation",
                ..Row::default()
            };
            front(&mut r.notes);
            if let Err(e) = probe(&sky, tw.pid, &["focus", "Notes"]) {
                r.notes.push(format!("could not focus the notes field: {e}"));
            }
            let before = state(&sky, tw.pid)["notes"].as_str().unwrap_or("").to_string();
            let end = timing::ms(feeder.say(&clip(DICTATE)?));
            std::thread::sleep(Duration::from_millis(400));
            feeder.say(&clip(HELLO)?);
            std::thread::sleep(Duration::from_millis(1200));
            let mid = state(&sky, tw.pid)["notes"].as_str().unwrap_or("").to_string();
            feeder.say(&clip(SCRATCH)?);
            std::thread::sleep(Duration::from_millis(1200));
            let scratched = state(&sky, tw.pid)["notes"].as_str().unwrap_or("").to_string();
            feeder.say(&clip(GOODBYE)?);
            std::thread::sleep(Duration::from_millis(1200));
            let fin = feeder.say(&clip(END_DICTATION)?);
            std::thread::sleep(Duration::from_millis(800));
            let after = state(&sky, tw.pid)["notes"].as_str().unwrap_or("").to_string();
            let model = obs.since(from).iter().any(|(n, _, _)| n == "sent");
            r.done_ms = Some(timing::ms(fin) - end);
            r.fill(obs.since(from), end);
            let low = |x: &str| x.to_lowercase();
            r.ok = low(&mid).contains("hello world")
                && scratched == before
                && low(&after).contains("see you soon")
                && !low(&after).contains("hello")
                && !low(&after).contains("dictation")
                && !model;
            r.notes.push(format!(
                "notes before {before:?}; after hello {mid:?}; after scratch that {scratched:?}; at the end {after:?}; model turn used {model}"
            ));
            rows.push(r);
        }
        // (k) Simple commands said naturally take the instant path: no model turn. The launch is
        // refused by the engine in a test run (launches are off), so nothing is opened.
        if want("natural") {
            let from = obs.log.len();
            let mut r = Row {
                name: "k natural",
                ..Row::default()
            };
            front(&mut r.notes);
            let end = timing::ms(feeder.say(&clip(NATURAL_SCROLL)?));
            let d = obs.wait(from, Duration::from_secs(10), |n, _| n == "direct_done");
            let scroll_reply = d.map(|i| s(&obs.log[i].2, "reply")).unwrap_or_default();
            r.done_ms = d.map(|i| obs.log[i].1 - end);
            let k = obs.log.len();
            let open_end = timing::ms(feeder.say(&clip(NATURAL_OPEN)?));
            let o = obs.wait(k, Duration::from_secs(10), |n, _| n == "direct_done");
            let open_reply = o.map(|i| s(&obs.log[i].2, "reply")).unwrap_or_default();
            let open_ms = o.map(|i| obs.log[i].1 - open_end);
            std::thread::sleep(Duration::from_millis(300));
            r.fill(obs.since(from), end);
            let model = obs.since(from).iter().any(|(n, _, _)| n == "sent");
            let scrolled = scroll_reply.starts_with("DONE") || scroll_reply.starts_with("VERIFIED");
            r.ok = scrolled && open_reply.contains("launch is off") && !model;
            r.notes.push(format!(
                "scroll: {} ms, reply {scroll_reply:?}; open: {} ms, reply {open_reply:?}; model turn used {model}",
                r.done_ms.map_or("-".into(), |v| format!("{v:.0}")),
                open_ms.map_or("-".into(), |v| format!("{v:.0}"))
            ));
            rows.push(r);
        }
        if want("ramble") || want("numbers") || want("dictation") || want("natural") {
            // Give the owner's window back.
            let fg = crate::sys::foreground();
            if prev_fg != 0 && prev_fg != fg && fg == tw.hwnd {
                let _ = ops::focus(prev_fg);
            }
        }
        fresh(&tx, &mut obs, &sky, tw.pid, &mut link);
        // (f) An instant command goes straight to the engine's pipe with no model turn, through the
        // normal act path on the foreground window. When the test window is in front it scrolls
        // there; when another window is, the engine's test-run guard refuses without acting.
        if want("direct") {
            let from = obs.log.len();
            let mut r = Row {
                name: "f direct",
                ..Row::default()
            };
            let end = timing::ms(feeder.say(&clip(SCROLL)?));
            let d = obs.wait(from, Duration::from_secs(10), |n, _| n == "direct_done");
            r.done_ms = d.map(|i| obs.log[i].1 - end);
            r.fill(obs.since(from), end);
            let reply = d.map(|i| s(&obs.log[i].2, "reply")).unwrap_or_default();
            let model = obs.since(from).iter().any(|(n, _, _)| n == "sent");
            let ran_here = (reply.starts_with("DONE") || reply.starts_with("VERIFIED")) && reply.contains(TITLE);
            r.ok = (reply.contains("acts only in its test window") || ran_here) && !model;
            r.notes.push(format!("engine reply {reply:?}; model turn used {model}"));
            rows.push(r);
        }
        Ok(rows)
    })();

    let _ = tx.send(Ev::Quit);
    drop(feeder);
    let _ = core.join();
    drop(tw);
    // What the model sent and got back, and what was heard and said (test window content only).
    obs.drain();
    let trace = crate::paths::data_dir().join("e2e-real-trace.txt");
    let lines: Vec<String> = obs
        .log
        .iter()
        .filter(|(n, _, _)| {
            matches!(
                n.as_str(),
                "clause_stable"
                    | "tool_input"
                    | "tool_result"
                    | "say"
                    | "guide_event"
                    | "guide_command"
                    | "approval_asked"
                    | "approval_answer"
                    | "turn_end"
                    | "direct_done"
            )
        })
        .map(|(n, t, v)| {
            format!(
                "{t:>9.0} {n:<15} {}",
                if v["text"].is_null() { v.to_string() } else { s(v, "text") }
            )
        })
        .collect();
    if std::fs::write(&trace, lines.join("\n")).is_ok() {
        println!("trace: {}", trace.display());
    }
    let rows = result?;
    println!();
    println!("| scenario | heard | tool calls | speech end to first action | to verified | tokens in/out | turns | first try |");
    println!("|---|---|---|---|---|---|---|---|");
    let (mut tin, mut tout, mut turns) = (0, 0, 0);
    for r in &rows {
        tin += r.tokens_in;
        tout += r.tokens_out;
        turns += r.turns;
        println!(
            "| {} | {} | {} {} | {} | {} | {}/{} | {} | {} |",
            r.name,
            r.heard.iter().map(|h| format!("{h:?}")).collect::<Vec<_>>().join(", "),
            r.tools.len(),
            if r.tools.is_empty() {
                String::new()
            } else {
                format!("({})", r.tools.join(", "))
            },
            r.first_action_ms.map_or("-".into(), |v| format!("{v:.0} ms")),
            r.done_ms.map_or("-".into(), |v| format!("{v:.0} ms")),
            r.tokens_in,
            r.tokens_out,
            r.turns,
            if r.ok { "yes" } else { "no" }
        );
    }
    println!("\ntotal tokens in {tin} / out {tout}, {turns} turns (priming included in the first row it fell in)");
    for r in &rows {
        println!("\n{}:", r.name);
        for n in &r.notes {
            println!("  {n}");
        }
    }
    if let Some(c) = obs
        .log
        .iter()
        .rev()
        .find(|(n, _, _)| n == "usage")
        .map(|(_, _, v)| v["session_cost_usd"].clone())
    {
        println!("\nsession cost estimate (Claude Code's total_cost_usd): {c}");
    }
    Ok(())
}
