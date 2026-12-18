//! End-to-end check: speech clips generated to WAV files (Windows voices, written to disk, never
//! played), fed in real time through the whole pipeline (recogniser, instant commands, release
//! gate, stub brain, stub engine link, silent speaker) against two helper windows this run
//! creates. Instant commands may touch only those two windows.
//!
//! `skyclimb-voice e2e [--clips DIR] [--only NAME] [--speech-model kroko]`

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;
use skyclimb_winops as ops;

use crate::app::{self, BrainChoice, ControlChoice, CoreOpts, Input, SttChoice};

struct Scenario {
    name: &'static str,
    /// Phrases and the silence after each, in ms.
    parts: &'static [(&'static str, u64)],
    what: &'static str,
    /// Pop-up actions during the run: after phrase N has been said, wait M ms, then act.
    acts: &'static [(usize, u64, Act)],
    /// What must hold at the end; None reports only.
    want: Option<Check>,
    /// Another program is playing sound for the whole run (V-1).
    audio: bool,
    /// "Recognise my voice" with a profile enrolled from the clips' own voice.
    voiceid: bool,
}

/// A phrase said by a different synthetic voice from the one the clips (and the enrolled
/// profile) use.
const OTHER: &str = "[other] ";
/// `make_clips_voiced`: any installed voice other than the one the own clips use.
const OTHER_VOICE: &str = "(other)";

/// A scenario's pass condition.
type Check = fn(&Outcome) -> Result<(), String>;

/// A pop-up action the check performs as the window would.
#[derive(Clone, Copy, Debug)]
enum Act {
    /// The mic button while asleep or off.
    Wake,
    /// Yes on the card, bound to the question the core published for painting.
    CardYes,
    /// Yes for a question that is not the one painted.
    CardStale,
    /// The settings window picks an installed neural reply voice.
    NeuralVoice,
    /// The settings window turns the wake phrase on ("okay sky").
    WakePhrase,
}

/// What a scenario ended with.
struct Outcome {
    paths: Vec<String>,
    windows: String,
    ui: crate::ui::UiState,
    /// Voice operations the stand-in engine received.
    sent: Vec<String>,
    /// The settings window was asked to open.
    settings: bool,
    /// Which engine said each reply.
    spoken: Vec<String>,
}

fn has(o: &Outcome, path: &str) -> bool {
    o.paths.iter().any(|p| p == path)
}

fn want_sleep(o: &Outcome) -> Result<(), String> {
    // Asleep, the second "maximize amber" is not heard; after the click it is.
    let instant = o.paths.iter().filter(|p| p.starts_with("instant") || *p == "pre_parsed").count();
    if !has(o, "control") {
        return Err("\"go to sleep\" was not taken as a pop-up command".into());
    }
    if instant != 1 {
        return Err(format!("{instant} window commands ran; want 1 (the one after waking)"));
    }
    if !o.windows.contains("Amber maximized") {
        return Err("Amber is not maximized after waking".into());
    }
    Ok(())
}

fn want_mic_off(o: &Outcome) -> Result<(), String> {
    if !has(o, "control") {
        return Err("\"turn the mic off\" was not taken as a pop-up command".into());
    }
    if o.ui.listen != crate::ui::Listen::MicOff {
        return Err(format!("the pop-up shows {:?}, not mic off", o.ui.listen));
    }
    if o.windows.contains("Amber maximized") {
        return Err("a command was heard with the mic off".into());
    }
    Ok(())
}

fn want_resume(o: &Outcome) -> Result<(), String> {
    let bare = o.paths.iter().position(|p| p == "resume_no_code");
    let coded = o.paths.iter().position(|p| p == "resume");
    if !matches!((bare, coded), (Some(a), Some(b)) if a < b) {
        return Err(format!(
            "want a bare resume refused, then the coded one taken (paths {:?})",
            o.paths
        ));
    }
    if !has(o, "resume") {
        return Err(format!("no resume record (paths {:?})", o.paths));
    }
    if o.ui.stopped.is_some() {
        return Err("still stopped after \"resume\"".into());
    }
    Ok(())
}

fn want_card(o: &Outcome) -> Result<(), String> {
    if o.ui.card.is_some() || o.ui.approval.is_some() {
        return Err("the question is still open after Yes on the card".into());
    }
    if has(o, "approval_yes") {
        return Err("answered by voice, not by the card".into());
    }
    Ok(())
}

fn want_code_yes(o: &Outcome) -> Result<(), String> {
    if !has(o, "approval_yes") {
        return Err(format!("\"yes, four seven\" did not approve (paths {:?})", o.paths));
    }
    Ok(())
}

fn want_bare_yes_refused(o: &Outcome) -> Result<(), String> {
    if has(o, "approval_yes") {
        return Err("a bare yes approved while other audio played".into());
    }
    if !has(o, "approval_no_code") {
        return Err(format!("the bare yes was not asked for its code (paths {:?})", o.paths));
    }
    Ok(())
}

fn want_wrong_code_refused(o: &Outcome) -> Result<(), String> {
    if has(o, "approval_yes") {
        return Err("a yes with the wrong code approved".into());
    }
    if !has(o, "approval_wrong_code") {
        return Err(format!("the wrong code was not reported (paths {:?})", o.paths));
    }
    Ok(())
}

fn want_act_code(o: &Outcome) -> Result<(), String> {
    let ask = o.paths.iter().position(|p| p == "act_mode_code");
    let done = o.paths.iter().position(|p| p == "act_mode");
    if !matches!((ask, done), (Some(a), Some(b)) if a < b) {
        return Err(format!(
            "want act mode asked for its code, then switched with it (paths {:?})",
            o.paths
        ));
    }
    if o.ui.guide {
        return Err("still in guide mode".into());
    }
    Ok(())
}

fn want_dictation_ignored(o: &Outcome) -> Result<(), String> {
    if let Some(t) = o.sent.iter().find(|m| m.starts_with("type fg=")) {
        return Err(format!("dictated words were typed while audio played without \"Sky\": {t}"));
    }
    if !has(o, "ignored_unaddressed") {
        return Err(format!("nothing was ignored (paths {:?})", o.paths));
    }
    Ok(())
}

fn want_dictation_stop(o: &Outcome) -> Result<(), String> {
    let typed: Vec<&String> = o.sent.iter().filter(|m| m.starts_with("type fg=")).collect();
    if typed.iter().any(|t| t.to_lowercase().contains("stop")) {
        return Err(format!("the stop words were typed: {typed:?}"));
    }
    if typed.is_empty() {
        return Err(format!("the dictated words were not typed; sent {:?}", o.sent));
    }
    if !has(o, "stop") {
        return Err(format!("\"stop it\" did not stop (paths {:?})", o.paths));
    }
    Ok(())
}

fn want_ramble(o: &Outcome) -> Result<(), String> {
    if !o.paths.iter().any(|p| p.starts_with("instant")) {
        return Err(format!(
            "the rambling command did not run as an instant command (paths {:?})",
            o.paths
        ));
    }
    if !o.windows.contains("Amber left half") {
        return Err("Amber is not on the left".into());
    }
    Ok(())
}

fn want_numbers(o: &Outcome) -> Result<(), String> {
    let show = o.sent.iter().position(|m| m.starts_with("hints show fg="));
    let pick = o
        .sent
        .iter()
        .position(|m| m.starts_with("hints pick fg=") && m.ends_with(":click|7"));
    match (show, pick) {
        (Some(a), Some(b)) if a < b => Ok(()),
        _ => Err(format!("want hints show, then hints pick of 7; sent {:?}", o.sent)),
    }
}

fn want_dictation(o: &Outcome) -> Result<(), String> {
    let typed: Vec<&String> = o.sent.iter().filter(|m| m.starts_with("type fg=")).collect();
    let erased: Vec<&String> = o.sent.iter().filter(|m| m.starts_with("erase fg=")).collect();
    let (Some(t), Some(e)) = (typed.first(), erased.first()) else {
        return Err(format!("want a type and an erase; sent {:?}", o.sent));
    };
    let text = t.split_once(" :").map_or("", |x| x.1);
    let n: usize = e.split_once(" :").map_or("", |x| x.1).parse().unwrap_or(0);
    if n != text.chars().count() {
        return Err(format!("scratch that erased {n} characters of {text:?}"));
    }
    if o.paths.iter().any(|p| p == "model") {
        return Err("dictated words went to the model".into());
    }
    Ok(())
}

fn want_settings(o: &Outcome) -> Result<(), String> {
    if o.settings {
        Ok(())
    } else {
        Err("\"open settings\" did not ask for the settings window".into())
    }
}

fn want_neural(o: &Outcome) -> Result<(), String> {
    if o.spoken.is_empty() {
        return Err("no reply was spoken".into());
    }
    Ok(())
}

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "split",
        parts: &[("split these two windows left and right", 0)],
        what: "tile both helpers side by side, locally",
        acts: &[],
        want: None,
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "maximize_undo",
        parts: &[("maximize this window", 1500), ("put it back", 0)],
        what: "maximize the foreground helper, then layout undo",
        acts: &[],
        want: None,
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "hesitation",
        parts: &[("put amber on the left", 450), ("and indigo on the right", 0)],
        what: "snap amber left early, then settle into a two-window tile",
        acts: &[],
        want: None,
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "correction",
        parts: &[("maximize amber", 250), ("actually leave it", 0)],
        what: "maximize runs early, the correction reverts it and hands off",
        acts: &[],
        want: None,
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "compound",
        parts: &[("put amber on the left and then find the latest invoice", 0)],
        what: "snap locally, hand the rest to the (stub) model; nothing launched",
        acts: &[],
        want: None,
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "stop",
        parts: &[("find the latest invoice", 1500), ("stop", 0)],
        what: "a 5 s stub task, interrupted by voice",
        acts: &[],
        want: None,
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "approval_yes",
        parts: &[("send the report to ravi", 10000), ("yes, four seven", 2000)],
        what: "stub approval, answered yes with the card's code by voice after the question was said",
        acts: &[],
        want: Some(want_code_yes),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "approval_audio_bare_yes",
        parts: &[("sky, send the report to ravi", 10000), ("yes", 2000)],
        what: "other audio plays: a bare spoken yes does not approve; the code is needed",
        acts: &[],
        want: Some(want_bare_yes_refused),
        audio: true,
        voiceid: false,
    },
    Scenario {
        name: "voiceid_owner_yes",
        parts: &[("send the report to ravi", 10000), ("yes, please go ahead", 2000)],
        what: "the enrolled voice says yes in a whole phrase: approved without the code",
        acts: &[],
        want: Some(want_code_yes),
        audio: false,
        voiceid: true,
    },
    Scenario {
        name: "voiceid_other_voice",
        parts: &[("send the report to ravi", 10000), ("[other] yes, please go ahead", 2000)],
        what: "another voice says the same yes: not recognised, the code is needed",
        acts: &[],
        want: Some(want_bare_yes_refused),
        audio: false,
        voiceid: true,
    },
    Scenario {
        name: "voiceid_short_yes",
        parts: &[("send the report to ravi", 10000), ("yes", 2000)],
        what: "the enrolled voice says a bare yes: too short to recognise, the code is needed",
        acts: &[],
        want: Some(want_bare_yes_refused),
        audio: false,
        voiceid: true,
    },
    Scenario {
        name: "approval_wrong_code",
        parts: &[("send the report to ravi", 10000), ("yes, four eight", 2000)],
        what: "a yes with the wrong code leaves the question open",
        acts: &[],
        want: Some(want_wrong_code_refused),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "act_mode_code",
        parts: &[("guide mode", 2000), ("act mode", 2500), ("act mode, four seven", 2500)],
        what: "a spoken switch to act mode asks for its code and switches with it",
        acts: &[],
        want: Some(want_act_code),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "dictation_audio",
        parts: &[("start dictation", 1500), ("hello world", 1500), ("stop dictation", 1500)],
        what: "other audio plays: dictated words without \"Sky\" are not typed",
        acts: &[],
        want: Some(want_dictation_ignored),
        audio: true,
        voiceid: false,
    },
    Scenario {
        name: "dictation_stop",
        parts: &[("start dictation", 1500), ("hello world", 1500), ("stop it", 1500)],
        what: "while dictating, \"stop it\" stops and is never typed",
        acts: &[],
        want: Some(want_dictation_stop),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "approval_early",
        parts: &[("send the report to ravi", 1200), ("yes go ahead", 0)],
        what: "a yes that starts while the question is still being said is not taken",
        acts: &[],
        want: None,
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "approval_unclear",
        parts: &[("send the report to ravi", 1200), ("maybe after lunch", 0)],
        what: "stub approval, unclear answer leaves it pending",
        acts: &[],
        want: None,
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "queued",
        parts: &[("find the latest invoice", 1600), ("rename the report to final", 0)],
        what: "second task while the first runs: queued, run after",
        acts: &[],
        want: None,
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "pointing",
        parts: &[("what is this", 0)],
        what: "pointing word dated and resolved through the (stub) engine",
        acts: &[],
        want: None,
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "sleep",
        parts: &[("go to sleep", 1500), ("maximize amber", 1200), ("maximize amber", 2500)],
        what: "asleep by voice ignores a command; the mic button wakes it and the next one runs",
        acts: &[(1, 300, Act::Wake)],
        want: Some(want_sleep),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "mic_off",
        parts: &[("turn the mic off", 1500), ("maximize amber", 2000)],
        what: "mic off by voice; nothing after it is heard",
        acts: &[],
        want: Some(want_mic_off),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "resume",
        parts: &[
            ("find the latest invoice", 1500),
            ("stop", 2500),
            ("resume", 2000),
            ("resume, four seven", 2500),
        ],
        what: "stop by voice; a bare resume asks for the code, the resume with the code resumes",
        acts: &[],
        want: Some(want_resume),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "approval_card",
        parts: &[("send the report to ravi", 9000)],
        what: "stub approval answered with Yes on the card: a click for another question first does nothing",
        acts: &[(0, 4500, Act::CardStale), (0, 5200, Act::CardYes)],
        want: Some(want_card),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "ramble",
        parts: &[("okay so can you put amber on the left please thanks", 0)],
        what: "a rambling instant command: ramble reads it, the grammar runs it locally",
        acts: &[],
        want: Some(want_ramble),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "numbers",
        parts: &[("show numbers", 1500), ("click seven", 1500)],
        what: "number tags shown, then number 7 clicked through the engine's voice operation",
        acts: &[],
        want: Some(want_numbers),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "dictation",
        parts: &[
            ("start dictation", 1500),
            ("hello world", 1500),
            ("scratch that", 1500),
            ("stop dictation", 1500),
        ],
        what: "dictated words typed through the engine, scratch that erases exactly them",
        acts: &[],
        want: Some(want_dictation),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "settings",
        parts: &[("open settings", 1500)],
        what: "the settings window opened by voice",
        acts: &[],
        want: Some(want_settings),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "neural_reply",
        parts: &[("hide numbers", 1500), ("what is the weather like", 9000)],
        what: "a neural reply voice chosen in settings; the reply is said (silent speaker)",
        acts: &[(0, 200, Act::NeuralVoice)],
        want: Some(want_neural),
        audio: false,
        voiceid: false,
    },
    Scenario {
        name: "wake_phrase",
        parts: &[
            ("hide numbers", 1500),
            ("go to sleep", 2500),
            ("maximize amber", 2000),
            ("okay sky maximize amber", 3000),
        ],
        what: "wake phrase on: asleep, only the spotter hears; \"okay sky\" wakes it and the words after it run",
        acts: &[(0, 200, Act::WakePhrase)],
        want: Some(want_sleep),
        audio: false,
        voiceid: false,
    },
];

/// Helper window process: `e2e-helper TITLE` (closes itself after 60 s).
pub fn helper(title: &str) -> Result<(), String> {
    ops::testwindow(title)
}

struct Helpers(Vec<Child>);

impl Drop for Helpers {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Two helper windows, "Amber" and "Indigo"; returns them with their (hwnd, pid) pairs.
fn spawn_helpers(dir: &Path) -> Result<(Helpers, Vec<(isize, u32)>), String> {
    // Window lookups by name skip skyclimb-voice.exe windows (our own pop-up), so the helpers
    // run from a copy with another name.
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = dir.join("skyclimb-e2e-helper.exe");
    let stale = std::fs::metadata(&exe).map(|m| m.len()).ok() != std::fs::metadata(&me).map(|m| m.len()).ok();
    if stale {
        std::fs::copy(&me, &exe).map_err(|e| format!("helper copy: {e}"))?;
    }
    let mut h = Helpers(Vec::new());
    for name in ["Amber", "Indigo"] {
        let child = Command::new(&exe)
            .args(["e2e-helper", &format!("{name} - Skyclimb test")])
            .env_remove("SKYCLIMB_TEST_DESKTOP")
            .spawn()
            .map_err(|e| e.to_string())?;
        h.0.push(child);
    }
    let start = Instant::now();
    loop {
        let pids: Vec<u32> = h.0.iter().map(Child::id).collect();
        let found: Vec<(isize, u32)> = ops::list_windows()
            .value
            .into_iter()
            .filter(|w| pids.contains(&w.pid) && w.title.ends_with("- Skyclimb test"))
            .map(|w| (w.hwnd, w.pid))
            .collect();
        if found.len() == 2 {
            return Ok((h, found));
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err("helper windows did not appear (session locked or no desktop?)".into());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Where each helper window is now (only our helpers are described).
fn helper_layout(allowed: &[(isize, u32)]) -> String {
    let mons = ops::monitors().value;
    ops::list_windows()
        .value
        .into_iter()
        .filter(|w| allowed.contains(&(w.hwnd, w.pid)))
        .map(|w| {
            let name = w.title.split(" - ").next().unwrap_or("").to_string();
            let work = mons.get(w.monitor).map(|m| m.work);
            let half = |m: ops::Rect, f: ops::Rect| {
                (f.right - f.left) * 2 <= (m.right - m.left) + 8 && (f.bottom - f.top) >= (m.bottom - m.top) - 8
            };
            let place = match (work, w.state) {
                (_, ops::Show::Maximized) => "maximized",
                (_, ops::Show::Minimized) => "minimized",
                (Some(m), _) if half(m, w.frame) && (w.frame.left - m.left).abs() <= 8 => "left half",
                (Some(m), _) if half(m, w.frame) && (w.frame.right - m.right).abs() <= 8 => "right half",
                _ => "normal",
            };
            format!("{name} {place}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Writes every phrase to `dir\NN.wav` with a Windows voice (file output only, nothing is
/// played). Existing files are kept.
fn make_clips(dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let phrases: Vec<&str> = SCENARIOS.iter().flat_map(|s| s.parts.iter().map(|p| p.0)).collect();
    make_clips_for(dir, &phrases)
}

/// `make_clips` for any phrases.
pub fn make_clips_for(dir: &Path, phrases: &[&str]) -> Result<Vec<(String, PathBuf)>, String> {
    let (other, own): (Vec<&str>, Vec<&str>) = phrases.iter().partition(|p| p.starts_with(OTHER));
    let mut out = make_clips_voiced(dir, &own, "(own)")?;
    if !other.is_empty() {
        let o: Vec<&str> = other.iter().map(|p| &p[OTHER.len()..]).collect();
        for (p, f) in make_clips_voiced(&dir.join("other"), &o, OTHER_VOICE)? {
            out.push((format!("{OTHER}{p}"), f));
        }
    }
    Ok(out)
}

/// The clips spoken by the first installed Windows voice whose name matches `voice` (a pattern).
fn make_clips_voiced(dir: &Path, phrases: &[&str], voice: &str) -> Result<Vec<(String, PathBuf)>, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut phrases: Vec<&str> = phrases.to_vec();
    phrases.sort();
    phrases.dedup();
    let out: Vec<(String, PathBuf)> = phrases
        .iter()
        .map(|p| (p.to_string(), dir.join(format!("{}.wav", p.replace(' ', "_")))))
        .collect();
    let missing: Vec<&(String, PathBuf)> = out.iter().filter(|(_, f)| !f.is_file()).collect();
    if missing.is_empty() {
        return Ok(out);
    }
    let mut ps = format!(
        "Add-Type -AssemblyName System.Speech\n\
         $s = New-Object System.Speech.Synthesis.SpeechSynthesizer\n\
         $fmt = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000, [System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen, [System.Speech.AudioFormat.AudioChannel]::Mono)\n\
         $all = $s.GetInstalledVoices() | ForEach-Object {{ $_.VoiceInfo.Name }}\n\
         $own = $all | Where-Object {{ $_ -match 'Heera|Ravi' }} | Select-Object -First 1\n\
         if (-not $own) {{ $own = $s.Voice.Name }}\n\
         $v = if ('{voice}' -eq '(other)') {{ $all | Where-Object {{ $_ -ne $own }} | Select-Object -First 1 }} else {{ $own }}\n\
         if (-not $v) {{ throw 'no second voice installed' }}\n\
         $s.SelectVoice($v)\n\
         $s.Rate = 1\n",
    );
    for (p, f) in missing {
        ps.push_str(&format!(
            "$s.SetOutputToWaveFile('{}', $fmt); $s.Speak('{}')\n",
            f.display().to_string().replace('\'', "''"),
            p.replace('\'', "''")
        ));
    }
    ps.push_str("$s.SetOutputToNull(); $s.Dispose()\n");
    let script = dir.join("make.ps1");
    std::fs::write(&script, ps).map_err(|e| e.to_string())?;
    let st = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .status()
        .map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("clip generation failed".into());
    }
    Ok(out)
}

/// Enrols the clips' synthetic voice from the enrolment phrases into a profile in `dir`.
fn enrol_test_voice(dir: &Path) -> Result<PathBuf, String> {
    use skyclimb_voiceid::{EnrolConfig, Enroller, model};
    // Five phrases, and the sixth when the synthetic voice reads them faster than 10 s in total.
    let phrases = skyclimb_voiceid::enroll::PHRASES;
    let clips = make_clips_for(&dir.join("enrol"), phrases)?;
    let m = model::DEFAULT;
    let emb = skyclimb_voiceid::Embedder::load(&m.dir(), skyclimb_voiceid::LoadOpts::default()).map_err(|e| e.to_string())?;
    let mut en = Enroller::new(emb, m, EnrolConfig::default());
    for (p, f) in &clips {
        en.add(&load_trimmed(f)?).map_err(|e| format!("enrolling {p:?}: {e}"))?;
    }
    let profile = en.finish().map_err(|e| e.to_string())?;
    let path = dir.join("test-voice-profile.json");
    profile.save(&path)?;
    Ok(path)
}

/// The scenario's audio, and when each phrase ends (ms from the start).
fn audio_for(s: &Scenario, clips: &[(String, PathBuf)]) -> Result<(Vec<f32>, Vec<u64>), String> {
    let mut a = Vec::new();
    let mut ends = Vec::new();
    for (p, gap) in s.parts {
        let f = &clips.iter().find(|(x, _)| x == p).ok_or("clip missing")?.1;
        a.extend_from_slice(&load_trimmed(f)?);
        ends.push(a.len() as u64 / 16);
        a.extend(std::iter::repeat_n(0.0, (*gap as usize) * 16));
    }
    Ok((a, ends))
}

/// A generated clip with its silence trimmed to 30 ms at each end (the voices add about 100 ms
/// before a phrase and 700 ms after it).
pub fn load_trimmed(f: &Path) -> Result<Vec<f32>, String> {
    let clip = crate::eval::load_wav_16k(f)?;
    let loud = |x: &f32| x.abs() > 0.02;
    let first = clip.iter().position(loud).unwrap_or(0).saturating_sub(480);
    let last = (clip.iter().rposition(loud).unwrap_or(clip.len()) + 480).min(clip.len());
    Ok(clip[first..last].to_vec())
}

fn num(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_f64).map_or("-".into(), |x| format!("{x:.0}"))
}

pub fn run(args: &[String]) -> Result<(), String> {
    let a = crate::Args(args.to_vec());
    let clips_dir = a
        .value("--clips")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::paths::data_dir().join("e2e-clips"));
    let only = a.value("--only");
    let spec = crate::speech_model(&a)?.spec();
    let model_dir = spec.dir();
    crate::stt::ModelFiles::find(&model_dir).map_err(|e| format!("{e} (run skyclimb-voice download-model)"))?;
    crate::timing::init(a.flag("--debug-transcripts"), a.flag("--echo-timing"));
    let clips = make_clips(&clips_dir)?;
    println!("clips in {}; recogniser {}", clips_dir.display(), crate::speech_model(&a)?.name());
    // "Recognise my voice": a profile enrolled from the clips' voice, in the clips folder (never
    // the owner's profile).
    let profile = if SCENARIOS.iter().any(|s| s.voiceid && only.as_deref().is_none_or(|o| o == s.name)) {
        match enrol_test_voice(&clips_dir) {
            Ok(p) => Some(p),
            Err(e) => {
                println!("voice recognition scenarios skipped: {e}");
                None
            }
        }
    } else {
        None
    };
    let stt = SttChoice::Local {
        model_dir,
        stt: crate::stt::SttOpts {
            offline_only: crate::speech_model(&a)?.offline(),
            ..crate::stt::SttOpts::default()
        },
        listen: crate::listen::ListenOpts::default(),
    };

    let mut rows = Vec::new();
    let mut failed: Vec<&str> = Vec::new();
    for s in SCENARIOS.iter().filter(|s| only.as_deref().is_none_or(|o| o == s.name)) {
        if s.voiceid && profile.is_none() {
            failed.push(s.name);
            continue;
        }
        let (audio, ends) = audio_for(s, &clips)?;
        let audio = Arc::new(audio);
        let (helpers, allowed) = match spawn_helpers(&clips_dir) {
            Ok(x) => x,
            Err(e) => {
                println!("{:<17} skipped: {e}", s.name);
                continue;
            }
        };
        let before = helper_layout(&allowed);
        crate::control::STUB_SENT.lock().unwrap_or_else(|e| e.into_inner()).clear();
        crate::speech::STARTED.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let (tx, rx) = mpsc::channel();
        let other = crate::media::OtherAudio::manual();
        other.force(Some(s.audio));
        let opts = CoreOpts {
            input: Input::Audio(audio),
            stt: stt.clone(),
            release: crate::release::ReleaseOpts::default(),
            brain: BrainChoice::Stub,
            control: ControlChoice::Stub,
            console_transcripts: false,
            perceive: false,
            keyterm_titles: false,
            autostart: false,
            unload_after: None,
            speak: crate::speech::Verbosity::Brief,
            speak_silent: true,
            barge_db: -32.0,
            instant: true,
            allowed: Some(allowed.clone()),
            report: true,
            listen_at_start: crate::ui::Listen::Listening,
            mic: None,
            cues: Some(false),
            keys: Default::default(),
            persist: false,
            fixed_code: Some("47".into()),
            voiceid_profile: profile.clone().filter(|_| s.voiceid),
            other_audio: Some(other.clone()),
        };
        let t = Instant::now();
        // The pop-up as the core sees it, without a window: the check reads what would be painted
        // and acts the way the window's controls do.
        let popup = crate::popup::PopupHandle::headless();
        let mut acts: Vec<(u64, Act)> = s.acts.iter().map(|&(i, d, a)| (ends[i] + d, a)).collect();
        acts.sort_by_key(|x| x.0);
        let actor = {
            let (tx, popup) = (tx.clone(), popup.clone());
            std::thread::spawn(move || {
                let mut log = Vec::new();
                if acts.is_empty() {
                    return log;
                }
                // The audio starts when the recogniser does (after the model loads), with 0.3 s
                // of silence first (`play_samples`).
                while !popup.snapshot().capturing && t.elapsed() < Duration::from_secs(60) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let t0 = Instant::now() + Duration::from_millis(300);
                for (at, act) in acts {
                    let wait = (t0 + Duration::from_millis(at)).saturating_duration_since(Instant::now());
                    std::thread::sleep(wait);
                    let ev = match act {
                        Act::Wake => Some(app::Ev::Listen(app::ListenCmd::Wake)),
                        Act::CardStale => Some(app::Ev::Approve {
                            yes: true,
                            id: "a999".into(),
                            nonce: "0".into(),
                        }),
                        Act::NeuralVoice => {
                            let root = skyclimb_speak::neural::manifest::voice_root();
                            let v = skyclimb_speak::neural::installed_voices(&root)
                                .into_iter()
                                .find(|v| v.model.starts_with("piper"))
                                .map(|v| format!("{}{}/{}", crate::host::NEURAL_PREFIX, v.model, v.id));
                            v.map(|voice| {
                                let s = skyclimb_ui::Settings {
                                    voice: Some(voice),
                                    ..skyclimb_ui::Settings::default()
                                };
                                app::Ev::Settings(Box::new(s), vec![skyclimb_ui::Field::Voice])
                            })
                        }
                        Act::WakePhrase => {
                            let s = skyclimb_ui::Settings {
                                listen_mode: skyclimb_ui::settings::ListenMode::Wake,
                                ..skyclimb_ui::Settings::default()
                            };
                            Some(app::Ev::Settings(Box::new(s), vec![skyclimb_ui::Field::ListenMode]))
                        }
                        Act::CardYes => popup
                            .snapshot()
                            .approval_key
                            .map(|(id, nonce)| app::Ev::Approve { yes: true, id, nonce }),
                    };
                    log.push(format!(
                        "{:.1} s {act:?}{}",
                        t.elapsed().as_secs_f64(),
                        if ev.is_none() { " (no card shown)" } else { "" }
                    ));
                    if let Some(ev) = ev
                        && tx.send(ev).is_err()
                    {
                        break;
                    }
                }
                log
            })
        };
        let recs = app::run(opts, tx, rx, Some(popup.clone()), String::new());
        let acted = actor.join().unwrap_or_default();
        let after = helper_layout(&allowed);
        drop(helpers);
        println!(
            "\n== {} ({:.1} s): {}\n   windows before: {before}\n   windows after:  {after}",
            s.name,
            t.elapsed().as_secs_f64(),
            s.what
        );
        for r in &recs {
            let text = r["text"].as_str().unwrap_or("");
            println!(
                "   heard {:?} -> {} [{}] {:?}\n     last word to fire {} ms, to done {} ms, model called: {}{}",
                text,
                r["path"].as_str().unwrap_or("?"),
                r["class"].as_str().unwrap_or(""),
                r["line"].as_str().unwrap_or(""),
                num(r, "last_word_to_fire_ms"),
                num(r, "last_word_to_done_ms"),
                if r["model_called"].as_bool() == Some(true) { "yes" } else { "no" },
                if r["pre_parsed"].as_bool() == Some(true) {
                    " (pre-parsed)"
                } else {
                    ""
                }
            );
            rows.push((s.name, r.clone()));
        }
        if recs.is_empty() {
            println!("   nothing recognised");
        }
        for a in &acted {
            println!("   pop-up: {a}");
        }
        if let Some(check) = s.want {
            let o = Outcome {
                paths: recs.iter().map(|r| r["path"].as_str().unwrap_or("").to_string()).collect(),
                windows: after.clone(),
                ui: popup.snapshot(),
                sent: crate::control::STUB_SENT.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                settings: popup.settings_wanted().is_some(),
                spoken: crate::speech::STARTED.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            };
            println!("   engine got {:?}; replies said by {:?}", o.sent, o.spoken);
            match check(&o) {
                Ok(()) => println!("   PASS"),
                Err(e) => {
                    println!("   FAIL: {e}");
                    failed.push(s.name);
                }
            }
        }
    }
    println!(
        "\n{} utterance records; timing log: {}",
        rows.len(),
        crate::paths::timing_log().display()
    );
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("failed: {}", failed.join(", ")))
    }
}
