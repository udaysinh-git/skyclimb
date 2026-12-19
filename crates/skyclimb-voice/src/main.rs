//! skyclimb-voice: a small always-on-top pop-up that listens while a hotkey toggle is on, cuts the
//! live transcript into clauses and hands each clause to a warm headless Claude Code session
//! that drives the desktop through the skyclimb MCP tools.

#![deny(unsafe_code)]

mod app;
mod audio;
mod backend;
mod bench;
mod brain;
mod commands;
mod control;
#[allow(unsafe_code)]
mod cues;
mod demo;
mod e2e;
mod e2e_real;
mod eleven;
mod enrol;
mod eval;
mod gallery;
mod host;
mod intent;
mod listen;
#[allow(unsafe_code)]
mod media;
mod model;
mod onnx_ext;
mod paint;
mod paths;
mod phrases;
mod pool;
#[allow(unsafe_code)]
mod popup;
mod release;
mod score;
mod screenctx;
mod segment;
mod settings;
mod shots;
mod speech;
#[allow(unsafe_code)]
mod startup;
mod stt;
#[allow(unsafe_code)]
mod sys;
mod timing;
#[allow(unsafe_code)]
mod tray;
mod ui;
mod vad;

use std::path::PathBuf;
use std::sync::mpsc;

use brain::{BrainConfig, McpServer};
use listen::ListenOpts;
use sys::Hotkey;

const USAGE: &str = "\
skyclimb-voice: talk to your desktop agent

USAGE
  skyclimb-voice [options]                 pop-up; hotkey toggles the microphone
  skyclimb-voice listen [options]          microphone test: pop-up plus console transcript and
                                           timings; no Claude Code, no actions, nothing written
                                           to disk but the timing log (without text)
  skyclimb-voice bench [options]           which speech backend suits your voice: read prompts,
                                           compare accuracy and latency (see bench --help)
  skyclimb-voice --text [options]          instructions from stdin, one per line (no audio)
  skyclimb-voice --wav FILE [options]      play a WAV file through the speech path
  skyclimb-voice download-model [--yes]    fetch the speech model (asks first, shows size)
  skyclimb-voice transcribe [--model-dir D] FILE.wav...   offline recogniser check
  skyclimb-voice prepare-model DIR         move the weights of large .onnx files in DIR to
                                           .weights files ONNX Runtime maps instead of copying
  skyclimb-voice print-command [options]   print the Claude Code command line and exit
  skyclimb-voice e2e [options]             end-to-end check from generated WAV files against
                                           helper windows, stub brain, silent speech
  skyclimb-voice stt-check [--stt B]       report whether backend B is usable (key found: yes/no)
  skyclimb-voice voices                    the reply voices that can be installed, and which are
  skyclimb-voice install-voice ID          download (pinned, SHA-256 checked, resumable) and install
  skyclimb-voice remove-voice ID           delete an installed voice
  skyclimb-voice replay FILE              route each phrase offline as the pop-up would (FILE: a
                                           timing log kept with --debug-transcripts, or one phrase
                                           per line); touches no window, starts no model
  skyclimb-voice doctor                    check the speech model, microphone (by name, not opened),
                                           hotkeys, Claude Code and its login, and the engine
  skyclimb-voice e2e --real [--only a,b]   the same against the real engine and Claude Code
                                           (sonnet, skyclimb tools only) in its own test window
  skyclimb-voice shots [DIR]               render every pop-up state to PNG files offscreen
                                           (dark and light, 100% and 150%)
  skyclimb-voice --ui-demo                 show the pop-up and walk it through its states with
                                           made-up events: no microphone, no Claude Code
  skyclimb-voice help [COMMAND]            this text, or the options of one command

OPTIONS
  --stt local|elevenlabs speech backend (default local, offline). elevenlabs needs
                         ELEVENLABS_API_KEY in the process or user environment.
  --keyterm-titles       allow window titles in recogniser keyterms (default: app and
                         control names only)
  --no-perceive          do not have the session read the screen when listening starts
  --hotkey SPEC          listen or sleep (default Ctrl+Alt+Space)
  --no-hotkeys           register no hotkeys at all (voice, the bar and the tray only)
  --cancel-hotkey SPEC   stop the agent (default Ctrl+Alt+Backspace; 'none' to disable)
                         Esc pressed twice within 600 ms while it works also stops it.
  --listen-at-start S    listening (default), asleep or off
  --mic NAME|N|default   the microphone to use this run: part of its name, its number in
                         `doctor`, or default (Windows' default device). Not saved.
  --cues on|off          short sounds: one when a task ends, needs you, stopped (default: the
                         Sounds setting, off unless turned on)
  --font FAMILY          the pop-up's font this run, for example Tahoma (default: the
                         font setting, else Segoe UI)
  --skyclimb EXE         skyclimb MCP server executable (default: skyclimb.exe next to this one)
  --stub-mcp FILE.mjs    use the lab stub MCP server instead (needs node)
  --stub-log FILE        where the stub logs tool calls
  --claude PATH          Claude Code executable (default: claude)
  --model NAME           parakeet or kroko picks the recogniser (default parakeet); any
                         other name is the Claude model (default sonnet)
  --speech-model M       parakeet | kroko
  --claude-model NAME    Claude model
  --no-brain             do not start Claude Code; clauses are only logged
  --stub-brain           in-process stand-in for Claude Code (tests; no model, no tools)
  --stub-control         answer engine control messages locally (tests)
  --no-instant           send every clause to the model (no local window commands)
  --approvals LEVEL      ask before risky steps: strict (always), ask (only the dangerous
                         ones, the default) or bypass (never); kept in the settings file
  --bypass               the same as --approvals bypass
  --speak off|brief|full spoken replies (default off; brief: approvals, errors, answers to
                         questions, guide steps; full: every reply). Status is never spoken
  --speak-silent         speech goes to the device as silent buffers (tests)
  --barge-db X           level that counts as talking over our speech (default -32 dBFS)
  --type-hotkey SPEC     switch the pop-up box to typing (default Ctrl+Alt+T; 'none')
  --show                 show the pop-up in --text / --wav runs too
  --debug-transcripts    include transcript text in the timing log and console
  --echo-timing          also print timing events to stderr
SPEECH OPTIONS (also accepted by listen, bench, --wav)
  --model-dir DIR        use a different streaming transducer directory
  --yes                  download the speech model without asking
  --pause-ms N           silence that ends a clause (default 350)
  --stable-ms N          words must be unchanged this long at the cut (default 250)
  --consequential-pause-ms N  silence before delete/send/buy... clauses go (default 700)
  --hold-max-ms N        silence before an incomplete clause is sent anyway (default 1500)
  --preview-ms N         preview decode interval while speaking, 0 = off (default 250)
  --threads N            recogniser threads (default 1; more threads spin and cost CPU)
  --beam N               modified beam search with N paths (default 0 = greedy); needed for
                         hotwords (screen keyterms and --hotwords)
  --hotwords FILE        phrases to boost, one per line (beam search only)
  --hotwords-score X     boost per token (default 1.5)
  --ort-arena on|off     ONNX Runtime CPU memory arena (default off)
  --ort-mem-pattern on|off  memory pattern planning (default off)
  --ort-prepack on|off   weight pre-packing (default off; on copies mapped weights back
                         into private memory)
  --ort-opt N            graph optimisation level 0, 1, 2 or 99 (default: runtime default)
  --offline-model        --model-dir holds a non-streaming model (Parakeet, SpeedASR): the
                         open clause is re-decoded for partials and once more at the pause
  --second-pass DIR      re-decode each finished clause with this non-streaming model
  --second-max-secs S    longest clause the second pass takes (default 8)
  --second-lazy          load the second-pass model at its first use
  --unload-after-secs N  free the speech model after N s without listening (default 120,
                         0 = never); it reloads (about 1 s) at the next toggle
ELEVENLABS OPTIONS
  --eleven-model M       scribe_v3_live (default) or scribe_v2_realtime
  --eleven-release R     commit (default): wait for the committed transcript. partial:
                         at the pause, release the latest partial once one has arrived that
                         should cover the end of speech (about 100 ms sooner, but on short
                         commands it often lacks the last word); the commit is still compared.
  --eleven-commit C      local (default): our pause detector sends a manual commit.
                         both: the same plus the server VAD as a fallback. server: the
                         server VAD only. turn: scribe_v3_live turn prediction.
  --eleven-vad-secs S    server VAD silence for server/both/turn (default 1.0, 0.192 to 3)
  --eleven-preroll-ms N  silence sent as the socket opens (default 2000): the service only
                         starts transcribing after 2 s of session audio. Billed as audio.
  --eleven-chunk-ms N    audio per message, 100 to 1000 (default 100)
  --eleven-cover-ms N    a partial counts as covering speech end this long after it (300)
  --eleven-region R      default | us | eu | in | sg (default: default; in/eu/sg need a
                         data-residency account)
  --eleven-language L    language code hint (default en)
  --eleven-zero-retention  send enable_logging=false (enterprise accounts only)

Timing log: %LOCALAPPDATA%\\skyclimb\\voice\\timing.jsonl";

const BENCH_USAGE: &str = "\
skyclimb-voice bench: compare the speech backends on your own voice

USAGE
  skyclimb-voice bench [options]
  skyclimb-voice bench --wav-dir DIR [options]

Shows one prompt at a time. Press Enter (or Space) and read it aloud; recording stops at a
pause, on Enter, or after 10 s; r redoes a take, s skips a prompt, q finishes early. A level
meter shows the microphone is live. Takes stay in memory. Then every backend gets the same
audio fed in real time, and the bench prints a table per prompt, a summary (word error rate,
exact matches, critical-word errors, first-words and release latency p50 / worst, peak
memory) and a one-line verdict.

OPTIONS
  --stt LIST            backends to compare (default local,elevenlabs); elevenlabs is
                        skipped with a note when no key is set
  --prompts FILE        prompts, one per line (# starts a comment); default: the built-in
                        list of 20 desktop commands
  --count N             use only the first N prompts (or WAV files)
  --wav-dir DIR         score WAV files instead of recording; each X.wav needs X.txt with
                        the words spoken
  --keep-audio DIR      also save the takes as DIR\\takeNN.wav + .txt (re-run them later
                        with --wav-dir DIR); without it no audio is written anywhere
  --save-text           include transcripts in the result file
  Speech and ElevenLabs options from skyclimb-voice --help apply to the runs.

Result file: %LOCALAPPDATA%\\skyclimb\\voice\\bench\\<UTC time>.json (scores and timings;
transcripts only with --save-text).";

const COMMANDS: &[&str] = &[
    "listen",
    "restart-selftest",
    "bench",
    "download-model",
    "transcribe",
    "print-command",
    "stt-check",
    "replay",
    "voices",
    "install-voice",
    "remove-voice",
    "help",
    "bench-worker",
    "prepare-model",
    "e2e",
    "e2e-helper",
    "doctor",
    "shots",
];

/// `skyclimb-voice doctor`: what the pop-up needs, checked without opening the microphone or
/// starting Claude Code's model. One line per check, `ok` or `missing`/`taken` and a hint.
/// Exit status 1 when something the pop-up cannot run without is missing.
/// The settings window's engine options for a session, all of them as saved (the owner's
/// decision: every option is a plain toggle kept in the settings file). Drag, window pictures,
/// paste typing, notes, the task file and audit names also change live (`option NAME on|off`).
fn session_engine_args(s: &skyclimb_ui::Settings) -> Vec<String> {
    skyclimb_ui::flags::engine_args(s)
}
fn doctor(a: &Args) -> Result<(), String> {
    let mut bad = false;
    println!("skyclimb-voice {}", env!("CARGO_PKG_VERSION"));
    // Speech model.
    let m = speech_model(a)?;
    let dir = m.spec().dir();
    match stt::ModelFiles::find(&dir) {
        Ok(_) => println!("ok       speech model {} ({})", m.name(), dir.display()),
        Err(_) => {
            bad = true;
            println!(
                "missing  speech model {}: run `skyclimb-voice download-model --yes` (or `skyclimb up`)",
                m.name()
            );
        }
    }
    // The settings window's file: read the way the pop-up reads it (never fails; bad values reset).
    let sp = skyclimb_ui::settings::default_path();
    let ui = if sp.is_file() {
        let (s, r) = skyclimb_ui::Settings::load(&sp);
        if r.unreadable {
            println!("note     settings file was unreadable and was set aside as settings.bad.json; defaults in use");
        } else if !r.reset.is_empty() {
            println!("note     settings file: reset to defaults: {}", r.reset.join(", "));
        } else {
            println!("ok       settings file {}", sp.display());
        }
        s
    } else {
        println!("ok       no settings file yet (defaults: always listening, Windows voice)");
        skyclimb_ui::Settings::default()
    };
    // Reply voices: the Windows ones, then installed neural ones. The chosen one must exist.
    let voices = host::all_voices();
    let neural = voices.iter().filter(|v| v.name.starts_with(host::NEURAL_PREFIX)).count();
    println!("ok       reply voices: {} Windows, {neural} neural", voices.len() - neural);
    let root = skyclimb_speak::neural::manifest::voice_root();
    for (dir, m) in gallery::installed(&root) {
        // Sizes only (fast); the install checked every SHA-256.
        match m.verify(&dir, false) {
            Ok(()) => println!(
                "ok       voice {} ({} speakers, {} MB on disk)",
                m.name,
                m.voices.len(),
                m.total_bytes() / 1_000_000
            ),
            Err(e) => {
                println!("broken   voice {}: {e}; remove it and install it again in Settings, Voice", m.name);
            }
        }
    }
    let mut partial: Vec<String> = Vec::new();
    for f in gallery::catalog() {
        let n = gallery::partial_bytes(&root, &f.id);
        if n > 0 {
            partial.push(format!("{} ({} MB)", f.id, n / 1_000_000));
        }
    }
    if !partial.is_empty() {
        println!("ok       unfinished voice downloads, resumed by Install: {}", partial.join(", "));
    }
    let vm = skyclimb_voiceid::model::DEFAULT;
    println!(
        "ok       voice recognition: model {}, profile {}",
        if vm.is_installed(&vm.dir()) {
            "installed"
        } else {
            "not downloaded"
        },
        if skyclimb_ui::settings::voice_enrolled() { "saved" } else { "none" }
    );
    if let Some(v) = &ui.voice {
        if voices.iter().any(|x| &x.name == v) {
            println!("ok       reply voice {v}");
        } else {
            bad = true;
            println!("missing  reply voice {v}: pick another in Settings, Voice");
        }
    }
    // The wake phrase option (off by default) needs its spotter model.
    if ui.listen_mode == skyclimb_ui::settings::ListenMode::Wake {
        let wd = skyclimb_wake::model::GIGASPEECH_3M.dir();
        if skyclimb_wake::model::GIGASPEECH_3M.is_installed(&wd) {
            println!("ok       wake phrase \"{}\" and its model ({})", ui.wake_phrase, wd.display());
        } else {
            bad = true;
            println!("missing  wake phrase model: run `skyclimb-wake download-model` or turn the wake phrase off");
        }
    } else {
        println!("ok       wake phrase off (always listening)");
    }
    // The tray icon: the notification area is there (Explorer's taskbar window exists).
    if sys::taskbar_present() {
        println!("ok       notification area present for the tray icon");
    } else {
        println!("note     no taskbar found: the tray icon will appear when Explorer starts");
    }
    // Microphone: the default capture device is looked up by name only, never opened.
    match audio::default_device_name() {
        Some(n) => println!("ok       microphone: {n}"),
        None => {
            bad = true;
            println!("missing  microphone: Windows reports no default recording device");
        }
    }
    let (mics, _) = audio::list();
    for (i, m) in mics.iter().enumerate() {
        println!("         microphone {}: {} (--mic {})", i + 1, m.name, i + 1);
    }
    // Hotkeys: registered and released at once, so nothing stays held.
    for (what, spec, flag) in [
        ("talk", "Ctrl+Alt+Space", "--hotkey"),
        ("cancel", "Ctrl+Alt+Backspace", "--cancel-hotkey"),
        ("type", "Ctrl+Alt+T", "--type-hotkey"),
    ] {
        let label = a.value(flag).unwrap_or_else(|| spec.to_string());
        let h = parse_hotkey(&label)?;
        if sys::hotkey_free(h) {
            println!("ok       {what} hotkey {label} is free");
        } else if sys::hotkey_claimed(h) {
            println!("taken    {what} hotkey {label}: a skyclimb pop-up or server is running and holds it");
        } else {
            println!("taken    {what} hotkey {label}: another program holds it; pick another with {flag} SPEC");
        }
    }
    // Claude Code: found and logged in (`claude auth status` exits 0 when logged in). Never logs in.
    let claude = a.value("--claude").unwrap_or_else(|| "claude".into());
    match std::process::Command::new(&claude).arg("--version").output() {
        Ok(o) if o.status.success() => {
            let v = String::from_utf8_lossy(&o.stdout).trim().to_string();
            println!("ok       Claude Code {v}");
            match std::process::Command::new(&claude).args(["auth", "status"]).output() {
                Ok(s) if s.status.success() => println!("ok       Claude Code is logged in"),
                Ok(_) => {
                    bad = true;
                    println!("missing  Claude Code is not logged in: run `claude` once and log in");
                }
                Err(e) => println!("unknown  Claude Code login state ({e})"),
            }
        }
        _ => {
            bad = true;
            println!("missing  Claude Code (`{claude}` not found): install it from https://code.claude.com, then log in");
        }
    }
    let sky = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("skyclimb.exe");
    if sky.is_file() {
        println!("ok       engine {}", sky.display());
    } else {
        bad = true;
        println!("missing  engine: skyclimb.exe must sit next to skyclimb-voice.exe (the control pipe only accepts that layout)");
    }
    if bad {
        std::process::exit(1);
    }
    Ok(())
}

/// Every option the pop-up reads (checked against this file by a test). An option not here is
/// an error with its name, so `skyclimb up --typo` says so instead of quitting silently.
const POPUP_FLAGS: &[&str] = &[
    "--after-pid",
    "--approval",
    "--approvals",
    "--barge-db",
    "--beam",
    "--bypass",
    "--cancel-hotkey",
    "--claude",
    "--claude-model",
    "--consequential-pause-ms",
    "--count",
    "--cues",
    "--debug-transcripts",
    "--echo-timing",
    "--eleven-chunk-ms",
    "--eleven-commit",
    "--eleven-cover-ms",
    "--eleven-language",
    "--eleven-model",
    "--eleven-preroll-ms",
    "--eleven-region",
    "--eleven-release",
    "--eleven-vad-secs",
    "--eleven-zero-retention",
    "--fast",
    "--font",
    "--from",
    "--help",
    "--hold-max-ms",
    "--hotkey",
    "--hotwords",
    "--hotwords-score",
    "--keep-audio",
    "--keyterm-titles",
    "--listen-at-start",
    "--mic",
    "--model",
    "--model-dir",
    "--no-brain",
    "--no-hotkeys",
    "--no-instant",
    "--no-perceive",
    "--offline-model",
    "--ort-arena",
    "--ort-mem-pattern",
    "--ort-opt",
    "--ort-prepack",
    "--out",
    "--pad-ms",
    "--pause-ms",
    "--preview-ms",
    "--prompts",
    "--real",
    "--root",
    "--save-text",
    "--second-lazy",
    "--second-max-secs",
    "--second-pass",
    "--session-opts",
    "--show",
    "--show-text",
    "--skyclimb",
    "--speak",
    "--speak-silent",
    "--speech-model",
    "--stable-ms",
    "--stage",
    "--startup",
    "--step-ms",
    "--stt",
    "--stub-brain",
    "--stub-control",
    "--stub-log",
    "--stub-mcp",
    "--text",
    "--threads",
    "--trim-ws",
    "--type-hotkey",
    "--ui-demo",
    "--unload-after-secs",
    "--wav",
    "--wav-dir",
    "--yes",
];

/// The first option in `args` the pop-up does not know.
fn unknown_flag(args: &[String]) -> Option<&str> {
    args.iter()
        .map(String::as_str)
        .find(|a| a.starts_with("--") && a.len() > 2 && !POPUP_FLAGS.contains(a))
}

struct Args(Vec<String>);

impl Args {
    fn flag(&self, k: &str) -> bool {
        self.0.iter().any(|a| a == k)
    }
    fn value(&self, k: &str) -> Option<String> {
        self.0.iter().position(|a| a == k).and_then(|i| self.0.get(i + 1)).cloned()
    }
    fn num<T: std::str::FromStr>(&self, k: &str, default: T) -> Result<T, String> {
        match self.value(k) {
            Some(v) => v.parse().map_err(|_| format!("{k}: not a number: {v}")),
            None => Ok(default),
        }
    }
}

/// Parses "Ctrl+Alt+Space" style hotkeys. Always adds MOD_NOREPEAT.
fn parse_hotkey(spec: &str) -> Result<Hotkey, String> {
    const MOD_ALT: u32 = 0x1;
    const MOD_CONTROL: u32 = 0x2;
    const MOD_SHIFT: u32 = 0x4;
    const MOD_WIN: u32 = 0x8;
    const MOD_NOREPEAT: u32 = 0x4000;
    let mut mods = MOD_NOREPEAT;
    let mut vk = None;
    for part in spec.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "super" => mods |= MOD_WIN,
            key => {
                let code = match key {
                    "space" => 0x20,
                    "backspace" | "back" => 0x08,
                    "enter" | "return" => 0x0D,
                    "tab" => 0x09,
                    "esc" | "escape" => 0x1B,
                    "pause" => 0x13,
                    "insert" | "ins" => 0x2D,
                    "delete" | "del" => 0x2E,
                    "home" => 0x24,
                    "end" => 0x23,
                    "pageup" | "pgup" => 0x21,
                    "pagedown" | "pgdn" => 0x22,
                    k if k.len() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()) => k.to_ascii_uppercase().as_bytes()[0] as u32,
                    k if k.starts_with('f') && k[1..].parse::<u32>().is_ok_and(|n| (1..=24).contains(&n)) => {
                        0x6F + k[1..].parse::<u32>().unwrap_or(1)
                    }
                    other => return Err(format!("unknown key '{other}' in hotkey '{spec}'")),
                };
                if vk.replace(code).is_some() {
                    return Err(format!("hotkey '{spec}' names more than one key"));
                }
            }
        }
    }
    let vk = vk.ok_or_else(|| format!("hotkey '{spec}' has no key"))?;
    if mods & 0xF == 0 {
        return Err(format!("hotkey '{spec}' needs at least one of Ctrl, Alt, Shift, Win"));
    }
    Ok(Hotkey { mods, vk })
}

fn brain_config(a: &Args) -> Result<Option<BrainConfig>, String> {
    if a.flag("--no-brain") {
        return Ok(None);
    }
    let server = if let Some(stub) = a.value("--stub-mcp") {
        let script = PathBuf::from(stub);
        if !script.is_file() {
            return Err(format!("--stub-mcp: {} not found", script.display()));
        }
        McpServer::Stub {
            script,
            log: a.value("--stub-log").map(PathBuf::from),
        }
    } else {
        let exe = match a.value("--skyclimb") {
            Some(p) => PathBuf::from(p),
            None => std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("skyclimb.exe"),
        };
        if !exe.is_file() {
            return Err(format!(
                "skyclimb MCP server not found at {}; build it or pass --skyclimb / --stub-mcp",
                exe.display()
            ));
        }
        McpServer::Skyclimb { exe }
    };
    Ok(Some(BrainConfig {
        claude: a.value("--claude").unwrap_or_else(|| "claude".into()),
        model: claude_model(a),
        server,
        pipe: brain::pipe_name(),
        server_args: Vec::new(),
        server_env: Vec::new(),
        // My words: names the recogniser may misspell, so the model can read them right.
        extra_prompt: skyclimb_vocab::prompt_line(
            &skyclimb_ui::Settings::load(&skyclimb_ui::settings::default_path())
                .0
                .words
                .iter()
                .map(|w| skyclimb_vocab::Word::from_parts(&w.word, &w.sounds_like, w.auto))
                .collect::<Vec<_>>(),
        ),
        attach: false,
    }))
}

/// The recogniser: `--speech-model`, or `--model` when it names a recogniser (parakeet, kroko).
/// Default Parakeet.
fn speech_model(a: &Args) -> Result<model::SpeechModel, String> {
    if let Some(v) = a.value("--speech-model") {
        return model::SpeechModel::parse(&v).ok_or_else(|| format!("--speech-model: unknown recogniser '{v}' (parakeet, kroko)"));
    }
    Ok(a.value("--model")
        .and_then(|v| model::SpeechModel::parse(&v))
        .unwrap_or(model::SpeechModel::Parakeet))
}

/// The Claude model: `--claude-model`, or `--model` when it does not name a recogniser.
fn claude_model(a: &Args) -> String {
    a.value("--claude-model")
        .or_else(|| a.value("--model").filter(|v| model::SpeechModel::parse(v).is_none()))
        .unwrap_or_else(|| "opus".into())
}

fn model_dir(a: &Args, may_download: bool) -> Result<PathBuf, String> {
    if let Some(d) = a.value("--model-dir") {
        return Ok(PathBuf::from(d));
    }
    let spec = speech_model(a)?.spec();
    if may_download {
        spec.ensure(a.flag("--yes"))
    } else {
        Ok(spec.dir())
    }
}

fn listen_opts(a: &Args) -> Result<ListenOpts, String> {
    Ok(ListenOpts {
        pause_ms: a.num("--pause-ms", 350)?,
        preview_ms: a.num("--preview-ms", 250)?,
        ..ListenOpts::default()
    })
}

fn release_opts(a: &Args) -> Result<release::ReleaseOpts, String> {
    Ok(release::ReleaseOpts {
        stable_ms: a.num("--stable-ms", 250.0)?,
        consequential_pause_ms: a.num("--consequential-pause-ms", 700)?,
        hold_max_ms: a.num("--hold-max-ms", 1500)?,
    })
}

fn eleven_opts(a: &Args, l: &ListenOpts) -> Result<eleven::ElevenOpts, String> {
    let d = eleven::ElevenOpts::default();
    Ok(eleven::ElevenOpts {
        region: a.value("--eleven-region").unwrap_or(d.region),
        model_id: a.value("--eleven-model").unwrap_or(d.model_id),
        language: Some(a.value("--eleven-language").unwrap_or_else(|| "en".into())),
        zero_retention: a.flag("--eleven-zero-retention"),
        pause_ms: l.pause_ms,
        stop_pause_ms: l.stop_pause_ms,
        commit: match a.value("--eleven-commit").as_deref().unwrap_or("local") {
            "local" => eleven::Commit::Local,
            "server" => eleven::Commit::Server,
            "both" => eleven::Commit::Both,
            "turn" => eleven::Commit::Turn,
            other => return Err(format!("--eleven-commit: unknown value '{other}' (local, server, both, turn)")),
        },
        vad_silence_secs: a.num("--eleven-vad-secs", d.vad_silence_secs)?,
        preroll_ms: a.num("--eleven-preroll-ms", d.preroll_ms)?,
        chunk_ms: a.num("--eleven-chunk-ms", d.chunk_ms)?,
        early_release: match a.value("--eleven-release").as_deref() {
            None => d.early_release,
            Some("commit") => false,
            Some("partial") => true,
            Some(other) => return Err(format!("--eleven-release: unknown value '{other}' (commit, partial)")),
        },
        cover_ms: a.num("--eleven-cover-ms", d.cover_ms)?,
    })
}

fn on_off(a: &Args, k: &str, default: bool) -> Result<bool, String> {
    match a.value(k).as_deref() {
        None => Ok(default),
        Some("1" | "on" | "yes") => Ok(true),
        Some("0" | "off" | "no") => Ok(false),
        Some(v) => Err(format!("{k}: expected on or off, got {v}")),
    }
}

fn stt_opts(a: &Args) -> Result<stt::SttOpts, String> {
    let d = stt::SttOpts::default();
    let beam: i32 = a.num("--beam", d.beam.unwrap_or(0))?;
    let hotwords = match a.value("--hotwords") {
        Some(f) => std::fs::read_to_string(&f)
            .map_err(|e| format!("--hotwords {f}: {e}"))?
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(String::from)
            .collect(),
        None => d.hotwords,
    };
    let second = match a.value("--second-pass") {
        Some(dir) if dir != "none" => Some(stt::SecondPassOpts {
            dir: PathBuf::from(dir),
            max_secs: a.num("--second-max-secs", 8.0)?,
            lazy: a.flag("--second-lazy"),
        }),
        _ => None,
    };
    Ok(stt::SttOpts {
        threads: a.num("--threads", d.threads)?,
        pad_ms: a.num("--pad-ms", d.pad_ms)?,
        beam: (beam > 0).then_some(beam),
        hotwords_score: a.num("--hotwords-score", d.hotwords_score)?,
        hotwords,
        ort: stt::OrtOpts {
            arena: on_off(a, "--ort-arena", d.ort.arena)?,
            mem_pattern: on_off(a, "--ort-mem-pattern", d.ort.mem_pattern)?,
            prepack: on_off(a, "--ort-prepack", d.ort.prepack)?,
            opt_level: match a.value("--ort-opt") {
                Some(v) => Some(v.parse().map_err(|_| format!("--ort-opt: not a number: {v}"))?),
                None => d.ort.opt_level,
            },
        },
        second,
        // A --model-dir needs --offline-model to say what it holds; the named models know.
        offline_only: a.flag("--offline-model") || (a.value("--model-dir").is_none() && speech_model(a)?.offline()),
    })
}

fn stt_choice(a: &Args, may_download: bool) -> Result<app::SttChoice, String> {
    let l = listen_opts(a)?;
    match a.value("--stt").as_deref().unwrap_or("local") {
        "local" => Ok(app::SttChoice::Local {
            model_dir: model_dir(a, may_download)?,
            stt: stt_opts(a)?,
            listen: l,
        }),
        "elevenlabs" => Ok(app::SttChoice::Eleven(eleven_opts(a, &l)?)),
        "windows" => Err(
            "the Windows built-in recogniser is not offered: its dictation needs the online speech service and a focused text box".into(),
        ),
        other => Err(format!("--stt: unknown backend '{other}' (local, elevenlabs)")),
    }
}

fn bench_opts(a: &Args) -> Result<bench::BenchOpts, String> {
    let list = a.value("--stt").unwrap_or_else(|| "local,elevenlabs".into());
    let mut backends = Vec::new();
    for b in list.split(',').map(str::trim).filter(|b| !b.is_empty()) {
        let ok = match b {
            "local" => {
                let dir = model_dir(a, false)?;
                stt::ModelFiles::find(&dir).map(|_| ()).map_err(|_| {
                    format!(
                        "speech model not installed in {} (run skyclimb-voice download-model)",
                        dir.display()
                    )
                })
            }
            "elevenlabs" => {
                if eleven::api_key().is_some() {
                    Ok(())
                } else {
                    Err(format!("no {} in the process or user environment", eleven::KEY_VAR))
                }
            }
            other => return Err(format!("--stt: unknown backend '{other}' (local, elevenlabs)")),
        };
        if !backends.iter().any(|(x, _): &(String, _)| x == b) {
            backends.push((b.to_string(), ok));
        }
    }
    // Everything else goes to the workers; bench's own options and the backend list do not.
    const OWN: &[&str] = &["--stt", "--prompts", "--count", "--keep-audio", "--wav-dir", "--out"];
    let mut forward = Vec::new();
    let mut it = a.0.iter().skip(1);
    while let Some(x) = it.next() {
        if OWN.contains(&x.as_str()) {
            it.next();
        } else if x != "--save-text" {
            forward.push(x.clone());
        }
    }
    let count = match a.value("--count") {
        Some(v) => Some(v.parse().map_err(|_| format!("--count: not a number: {v}"))?),
        None => None,
    };
    Ok(bench::BenchOpts {
        prompts_file: a.value("--prompts").map(PathBuf::from),
        count,
        backends,
        keep_audio: a.value("--keep-audio").map(PathBuf::from),
        save_text: a.flag("--save-text"),
        wav_dir: a.value("--wav-dir").map(PathBuf::from),
        out: a.value("--out").map(PathBuf::from),
        forward,
    })
}

fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '"', '\t']) {
        return arg.to_string();
    }
    format!("\"{}\"", arg.replace('"', "\\\""))
}

fn run() -> Result<(), String> {
    let a = Args(std::env::args().skip(1).collect());
    let first = a.0.first().map(String::as_str);
    if first == Some("help") || a.flag("--help") || a.flag("-h") || a.flag("/?") {
        let topic = if first == Some("help") {
            a.0.get(1).map(String::as_str)
        } else {
            first
        };
        println!("{}", if topic == Some("bench") { BENCH_USAGE } else { USAGE });
        return Ok(());
    }
    if let Some(f) = first
        && !f.starts_with('-')
        && !COMMANDS.contains(&f)
    {
        return Err(format!("unknown command '{f}'; see skyclimb-voice --help"));
    }
    match first {
        Some("bench") => return bench::run(bench_opts(&a)?),
        // `skyclimb restart-check`'s stand-in pop-up: no window, microphone or model.
        Some("restart-selftest") => {
            if a.value("--stage").as_deref() == Some("2") {
                if !a.flag("--debug-transcripts") {
                    return Err("restart-selftest: the restarted pop-up lost its options".into());
                }
                if let Some(pid) = a.value("--after-pid").and_then(|p| p.parse::<u32>().ok()) {
                    startup::wait_for(pid);
                }
                println!("restart-selftest: second start with its options");
                return Ok(());
            }
            let mut old = a.0[1..].to_vec();
            old.splice(0..0, ["restart-selftest".to_string(), "--stage".into(), "2".into()]);
            startup::respawn(&startup::restart_args(&old, std::process::id()))?;
            if !startup::EXIT_FOR_RESTART.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("restart-selftest: no launcher to hand the restart to (run skyclimb restart-check)".into());
            }
            println!("restart-selftest: first start, asking the launcher to restart");
            return Ok(());
        }
        Some("e2e") if a.flag("--real") => return e2e_real::run(&a.0[1..]),
        Some("e2e") => return e2e::run(&a.0[1..]),
        Some("e2e-helper") => return e2e::helper(a.0.get(1).map(String::as_str).unwrap_or("Skyclimb test")),
        Some("bench-worker") => return bench::worker(stt_choice(&a, false)?, release_opts(&a)?, a.flag("--fast")),
        Some("download-model") => {
            let spec = speech_model(&a)?.spec();
            let dir = match a.value("--from") {
                Some(src) => spec.install_from(std::path::Path::new(&src))?,
                None => spec.ensure(a.flag("--yes"))?,
            };
            println!("speech model ready in {}", dir.display());
            return Ok(());
        }
        Some("transcribe") => {
            let dir = model_dir(&a, true)?;
            let wavs: Vec<String> = a.0.iter().filter(|x| x.to_ascii_lowercase().ends_with(".wav")).cloned().collect();
            let o = eval::EvalOpts {
                listen: listen_opts(&a)?,
                stt: stt_opts(&a)?,
                show_text: a.flag("--show-text"),
                trim_ws: a.flag("--trim-ws"),
                approval: a.flag("--approval"),
            };
            return eval::run(&dir, &wavs, &o);
        }
        Some("prepare-model") => {
            let dir = PathBuf::from(a.0.get(1).ok_or("usage: skyclimb-voice prepare-model DIR")?);
            for (f, n) in model::externalize_dir(&dir)? {
                println!(
                    "{}: {:.1} MB of weights moved to {}",
                    f,
                    n as f64 / 1_048_576.0,
                    f.replace(".onnx", ".weights")
                );
            }
            return Ok(());
        }
        Some("voices") => {
            let root = a
                .value("--root")
                .map(PathBuf::from)
                .unwrap_or_else(skyclimb_speak::neural::manifest::voice_root);
            for f in gallery::catalog() {
                let state = if gallery::is_installed(&root, &f.id) {
                    "installed"
                } else {
                    "available"
                };
                println!("{:<34} {state:<10} {}", f.id, gallery::cost_line(&f));
            }
            return Ok(());
        }
        Some("install-voice") => {
            let id =
                a.0.get(1)
                    .ok_or("usage: skyclimb-voice install-voice ID [--root DIR] (ids: skyclimb-voice voices)")?;
            let fam = gallery::family(id).ok_or_else(|| format!("no voice {id:?} in the gallery (see skyclimb-voice voices)"))?;
            let root = a
                .value("--root")
                .map(PathBuf::from)
                .unwrap_or_else(skyclimb_speak::neural::manifest::voice_root);
            eprintln!(
                "Installing {} ({} MB download) into {}",
                fam.title,
                fam.download_bytes().div_ceil(1_000_000),
                root.display()
            );
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let mut last = String::new();
            let r = gallery::install(&fam, &root, &cancel, &mut |_, line| {
                if line != last {
                    eprint!("\r  {line}          ");
                    last = line;
                }
            });
            eprintln!();
            return match r {
                Ok(dir) => {
                    println!("installed {}", dir.display());
                    Ok(())
                }
                Err(gallery::Stop::Cancelled) => Err("cancelled".into()),
                Err(gallery::Stop::Failed(e)) => Err(e),
            };
        }
        Some("remove-voice") => {
            let id = a.0.get(1).ok_or("usage: skyclimb-voice remove-voice ID [--root DIR]")?;
            let root = a
                .value("--root")
                .map(PathBuf::from)
                .unwrap_or_else(skyclimb_speak::neural::manifest::voice_root);
            gallery::remove(&root, id)?;
            println!("removed {id}");
            return Ok(());
        }
        Some("replay") => {
            let path =
                a.0.get(1)
                    .ok_or("usage: skyclimb-voice replay <timing.jsonl or a text file, one phrase per line>")?;
            let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
            for heard in replay_phrases(&text) {
                // As the pop-up does: the address word goes before anything reads the words.
                let line = phrases::addressed(&heard).unwrap_or(heard);
                let mut c = commands::Commands::offline();
                let d = c.clause_end(&line, 2000, std::time::Instant::now());
                // The pop-up's own phrases ("what time is it", "go to sleep") are taken before
                // anything goes to the model.
                let route = match phrases::control(&line) {
                    Some(c) if matches!(d, None | Some(commands::Decision::Model)) => format!("popup:{c:?}"),
                    _ => app::route_name(d.as_ref()),
                };
                let grammar = c.grammar_text().unwrap_or_default();
                println!("{route:<24} {line:?} -> grammar {grammar:?}");
            }
            return Ok(());
        }
        Some("stt-check") => {
            match a.value("--stt").as_deref().unwrap_or("local") {
                "elevenlabs" => {
                    let found = eleven::api_key().is_some();
                    println!("key found: {}", if found { "yes" } else { "no" });
                    if found {
                        println!("live test: skyclimb-voice --wav FILE.wav --stt elevenlabs --no-brain --echo-timing");
                    }
                }
                _ => {
                    let dir = speech_model(&a)?.spec().dir();
                    let ok = stt::ModelFiles::find(&dir).is_ok();
                    println!("local model installed: {} ({})", if ok { "yes" } else { "no" }, dir.display());
                }
            }
            return Ok(());
        }
        Some("doctor") => return doctor(&a),
        Some("shots") => {
            let dir =
                a.0.get(1)
                    .filter(|d| !d.starts_with('-'))
                    .map_or_else(|| PathBuf::from("shots"), PathBuf::from);
            return shots::run(&dir);
        }
        _ if a.flag("--ui-demo") => return demo::run(a.num("--step-ms", 900u64)?),
        Some("print-command") => {
            let cfg = brain_config(&a)?.ok_or("--no-brain given")?;
            let env: Vec<String> = cfg.env().iter().map(|(k, v)| format!("{k}={v}")).collect();
            println!("cwd: {}", paths::claude_cwd().display());
            println!("env: {} (ANTHROPIC_API_KEY removed)", env.join(" "));
            println!(
                "{} {}",
                cfg.claude,
                cfg.args().iter().map(|s| quote(s)).collect::<Vec<_>>().join(" ")
            );
            println!("\nsystem prompt: {} words", brain::SYSTEM_PROMPT.split_whitespace().count());
            return Ok(());
        }
        _ => {}
    }

    let listen_mode = a.0.first().map(String::as_str) == Some("listen");
    // The pop-up proper (no command, microphone input): the settings window's saved choices
    // apply as flags after the command line's own.
    let popup_run = first.is_none() && !a.flag("--text") && a.value("--wav").is_none();
    if first.is_none()
        && let Some(f) = unknown_flag(&a.0)
    {
        return Err(format!("unknown option '{f}'; see skyclimb-voice --help for the options"));
    }
    if a.flag("--startup") {
        startup::detach_console();
    }
    if let Some(pid) = a.value("--after-pid").and_then(|p| p.parse::<u32>().ok()) {
        startup::wait_for(pid);
    }
    let a = if popup_run {
        let p = skyclimb_ui::settings::default_path();
        let mut all = a.0.clone();
        if p.is_file() {
            all.extend(startup::saved_args(&skyclimb_ui::Settings::load(&p).0));
        }
        Args(all)
    } else {
        a
    };
    let session_flags = startup::session_opts(a.value("--session-opts").as_deref())?;
    let input = if a.flag("--text") {
        app::Input::Text
    } else if let Some(w) = a.value("--wav") {
        app::Input::Wav(PathBuf::from(w))
    } else {
        app::Input::Mic
    };
    let text_mode = matches!(input, app::Input::Text);
    timing::init(a.flag("--debug-transcripts"), a.flag("--echo-timing"));
    sys::kill_children_on_exit();

    let opts = app::CoreOpts {
        input: input.clone(),
        stt: if text_mode {
            app::SttChoice::Local {
                model_dir: PathBuf::new(),
                stt: stt::SttOpts::default(),
                listen: listen_opts(&a)?,
            }
        } else {
            stt_choice(&a, true)?
        },
        release: release_opts(&a)?,
        brain: if listen_mode {
            app::BrainChoice::None
        } else if a.flag("--stub-brain") {
            app::BrainChoice::Stub
        } else {
            brain_config(&a)?.map_or(app::BrainChoice::None, app::BrainChoice::Claude)
        },
        control: if listen_mode || a.flag("--no-brain") {
            app::ControlChoice::None
        } else if a.flag("--stub-control") || a.flag("--stub-brain") || a.value("--stub-mcp").is_some() {
            app::ControlChoice::Stub
        } else {
            app::ControlChoice::Pipe(brain::pipe_name())
        },
        console_transcripts: listen_mode,
        perceive: !a.flag("--no-perceive"),
        keyterm_titles: a.flag("--keyterm-titles"),
        autostart: listen_mode,
        unload_after: match a.num("--unload-after-secs", 120u64)? {
            0 => None,
            n => Some(std::time::Duration::from_secs(n)),
        },
        speak: match a.value("--speak") {
            // Silent unless asked: the same default as the settings window's Replies.
            None => speech::Verbosity::Off,
            Some(v) => speech::Verbosity::parse(&v).ok_or_else(|| format!("--speak: unknown value '{v}' (off, brief, full)"))?,
        },
        speak_silent: a.flag("--speak-silent"),
        barge_db: a.num("--barge-db", -32.0f32)?,
        instant: !a.flag("--no-instant") && !listen_mode,
        allowed: None,
        report: false,
        listen_at_start: match a.value("--listen-at-start").as_deref() {
            None | Some("listening") | Some("on") => ui::Listen::Listening,
            Some("asleep") | Some("sleep") => ui::Listen::Asleep,
            Some("off") => ui::Listen::MicOff,
            Some(v) => return Err(format!("--listen-at-start: unknown value '{v}' (listening, asleep, off)")),
        },
        mic: match a.value("--mic") {
            None => None,
            Some(v) => Some(mic_choice(&v)?),
        },
        cues: match a.value("--cues").as_deref() {
            None => None,
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some(v) => return Err(format!("--cues: unknown value '{v}' (on, off)")),
        },
        keys: Default::default(),
        persist: matches!(input, app::Input::Mic) && !listen_mode,
        fixed_code: None,
        voiceid_profile: None,
        // The audio session meters are read only for the microphone pop-up.
        other_audio: (matches!(input, app::Input::Mic) && !listen_mode).then(media::OtherAudio::start),
    };
    let mut opts = opts;
    // The pop-up listens from the start (unless told otherwise); `listen` always does.
    opts.autostart = listen_mode || opts.listen_at_start == ui::Listen::Listening;

    let toggle_label = a.value("--hotkey").unwrap_or_else(|| "Ctrl+Alt+Space".into());
    let toggle = parse_hotkey(&toggle_label)?;
    let cancel_label = a.value("--cancel-hotkey").unwrap_or_else(|| "Ctrl+Alt+Backspace".into());
    let cancel = if cancel_label.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(parse_hotkey(&cancel_label)?)
    };
    let type_label = a.value("--type-hotkey").unwrap_or_else(|| "Ctrl+Alt+T".into());
    let typing = if type_label.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(parse_hotkey(&type_label)?)
    };
    // Hands-free: --no-hotkeys registers none, and the bar names none.
    // The settings window's file, when there is one (hotkeys off there means none here too).
    // `--bypass` or `--approvals ask|strict|bypass` from the command line: the owner's choice,
    // kept in the settings file like the same choice in the settings window.
    let approvals_flag = if a.flag("--bypass") {
        Some("bypass".to_string())
    } else {
        a.value("--approvals")
    };
    if let Some(v) = approvals_flag {
        let level =
            skyclimb_ui::settings::Approvals::parse(&v).ok_or_else(|| format!("--approvals: unknown value '{v}' (ask, strict, bypass)"))?;
        let p = skyclimb_ui::settings::default_path();
        let (mut s, r) = skyclimb_ui::Settings::load(&p);
        if !r.missing && r.from_version < skyclimb_ui::settings::VERSION {
            startup::MIGRATED.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        s.approvals = level;
        s.save(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    let ui_settings = {
        let p = skyclimb_ui::settings::default_path();
        (popup_run || p.is_file()).then(|| {
            let mut s = skyclimb_ui::Settings::load(&p).0;
            startup::overlay(&mut s);
            s
        })
    };
    let no_hotkeys = a.flag("--no-hotkeys") || ui_settings.as_ref().is_some_and(|s| !s.hotkeys_on);
    let hint = if no_hotkeys { String::new() } else { toggle_label.clone() };
    opts.keys = if no_hotkeys {
        Default::default()
    } else {
        [
            toggle_label.clone(),
            if typing.is_some() { type_label.clone() } else { String::new() },
            if cancel.is_some() { cancel_label.clone() } else { String::new() },
        ]
    };

    let (tx, rx) = mpsc::channel();
    let show = matches!(input, app::Input::Mic) || a.flag("--show");
    if !show {
        app::run(opts, tx, rx, None, hint);
        return Ok(());
    }

    // The pop-up's font: `--font NAME` for this run, else the saved setting, else the system face.
    let saved = settings::load();
    let font = a.value("--font").or(saved.font);
    let font_smoothing = saved.font_smoothing;
    let core_tx = tx.clone();
    let mut core: Option<std::thread::JoinHandle<()>> = None;
    let mut rx_slot = Some(rx);
    let mut opts_slot = Some(opts);
    popup::run_popup(
        popup::PopupOpts {
            toggle,
            toggle_label: toggle_label.clone(),
            cancel,
            typing,
            keep_place: false,
            monitor: None,
            font: font.clone(),
            font_smoothing,
            no_hotkeys,
            tray: true,
            bar: ui_settings.as_ref().map_or(popup::BarPrefs::fixed(), popup::BarPrefs::of),
        },
        tx,
        |handle, report| {
            let mut hint = hint.clone();
            if !report.toggle_ok {
                eprintln!(
                    "Could not register the hotkey {toggle_label}: another program probably uses it. Pick another with --hotkey, e.g. --hotkey Ctrl+Alt+F9."
                );
                hint = String::new();
            }
            if !report.cancel_ok {
                let who = if cancel.is_some_and(sys::hotkey_claimed) {
                    "another skyclimb pop-up or server holds it"
                } else {
                    "another program holds it"
                };
                eprintln!(
                    "Could not register the cancel hotkey {cancel_label} ({who}); use Esc twice or pick another with --cancel-hotkey."
                );
            }
            if no_hotkeys {
                eprintln!(
                    "Ready and listening. Say what you want done, \"stop\" to stop, or \"what can I say\". The bar and the tray icon have the menu."
                );
            } else if report.toggle_ok {
                eprintln!(
                    "Ready and listening. {toggle_label} sleeps or wakes, {type_label} types instead, {cancel_label} or Esc twice stops. Right-click the bar for the menu, or say \"what can I say\"."
                );
            }
            let (mut opts, rx) = (opts_slot.take().expect("opts"), rx_slot.take().expect("rx"));
            // One owner per chord: the pop-up holds the cancel chord and sends `stop` on its server's
            // pipe, so that server must not try to register the same chord.
            // With --no-hotkeys the pop-up holds no chord, so the engine keeps its own stop key.
            if let (true, false, Some(h), app::BrainChoice::Claude(cfg)) = (report.cancel_ok, no_hotkeys, cancel, &mut opts.brain) {
                sys::claim_hotkey(h);
                cfg.server_args.extend(["--stop-key".to_string(), "off".to_string()]);
            }
            // Engine settings from the settings window, all of them (defaults when there is no
            // file yet: everything on).
            if let (Some(s), app::BrainChoice::Claude(cfg)) = (&ui_settings, &mut opts.brain) {
                cfg.server_args.extend(session_engine_args(s));
                cfg.server_env.extend(skyclimb_ui::flags::engine_env(s));
            }
            // The loosening options confirmed in the settings window of the pop-up that restarted
            // this one (see `startup`).
            if let app::BrainChoice::Claude(cfg) = &mut opts.brain {
                cfg.server_args.extend(session_flags.iter().cloned());
            }
            let toggle_failed = !report.toggle_ok;
            let tx2 = core_tx.clone();
            core = std::thread::Builder::new()
                .name("core".into())
                .spawn(move || {
                    let _ = toggle_failed;
                    app::run(opts, tx2, rx, Some(handle), hint);
                })
                .ok();
        },
    )?;
    if let Some(c) = core {
        let _ = c.join();
    }
    Ok(())
}

/// `--mic`: "default", a number from `doctor`'s list, or part of a device name.
fn mic_choice(v: &str) -> Result<settings::MicChoice, String> {
    if v.eq_ignore_ascii_case("default") {
        return Ok(settings::MicChoice::Default);
    }
    let (mics, _) = audio::list();
    let pick = match v.parse::<usize>() {
        Ok(n) if n >= 1 => mics.get(n - 1),
        _ => audio::by_name(v, &mics),
    };
    match pick {
        Some(m) => Ok(settings::MicChoice::Device {
            id: m.id.clone(),
            name: m.name.clone(),
        }),
        None => {
            let names: Vec<String> = mics.iter().enumerate().map(|(i, m)| format!("{} {}", i + 1, m.name)).collect();
            Err(format!(
                "--mic {v}: no single microphone matches. Microphones: {}",
                names.join("; ")
            ))
        }
    }
}

/// The phrases to replay: from a timing log, the `text` of `route` events (or of released
/// clauses in older logs) where transcripts were kept; from any other file, each non-empty line.
fn replay_phrases(text: &str) -> Vec<String> {
    let json: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect();
    if json.is_empty() {
        return text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
    }
    let has_route = json.iter().any(|v| v["ev"] == "route" && v["text"].is_string());
    let want = if has_route { "route" } else { "clause_released" };
    json.iter()
        .filter(|v| v["ev"] == want)
        .filter_map(|v| v["text"].as_str().map(String::from))
        .collect()
}

fn main() {
    // A panic ends the process (release builds abort): first write where it happened to the
    // local timing log, so a session that ended early can be diagnosed. Location and message
    // only; `skyclimb up` starts the pop-up again.
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        timing::event(
            "crash",
            std::time::Instant::now(),
            serde_json::json!({ "at": at, "thread": thread, "message": msg.chars().take(200).collect::<String>() }),
        );
        default(info);
    }));
    if let Err(e) = run() {
        eprintln!("skyclimb-voice: {e}");
        std::process::exit(1);
    }
    // "Restart now" under `skyclimb up`: the launcher starts the new pop-up.
    if startup::EXIT_FOR_RESTART.load(std::sync::atomic::Ordering::SeqCst) {
        std::process::exit(startup::RESTART_EXIT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_file_decides_every_engine_option() {
        // The owner's decision: everything on by default, bypass included, each a plain toggle.
        let mut s = skyclimb_ui::Settings::default();
        let a = session_engine_args(&s).join(" ");
        for f in ["--approvals bypass", "--drag on", "--paste-typing on", "--notes on", "--mode act"] {
            assert!(a.contains(f), "{f} in {a}");
        }
        assert!(!a.contains("unpaired"), "{a}");
        s.approvals = skyclimb_ui::settings::Approvals::Strict;
        s.drag = false;
        let a = session_engine_args(&s).join(" ");
        assert!(a.contains("--approvals strict") && !a.contains("--drag"), "{a}");
    }
    #[test]
    fn every_option_read_is_known_and_typos_are_caught() {
        let src = include_str!("main.rs");
        for m in [".flag(\"", ".value(\"", ".num(\""] {
            for part in src.split(m).skip(1) {
                let f = part.split('"').next().unwrap_or_default();
                if f.starts_with("--") {
                    assert!(POPUP_FLAGS.contains(&f), "{f} is read but not in POPUP_FLAGS");
                }
            }
        }
        let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(unknown_flag(&v("--bypass --debug-transcripts --claude-model opus")), None);
        assert_eq!(unknown_flag(&v("--bypass --claude-modle opus")), Some("--claude-modle"));
    }

    #[test]
    fn hotkeys() {
        let h = parse_hotkey("Ctrl+Alt+Space").unwrap();
        assert_eq!((h.mods, h.vk), (0x4003, 0x20));
        assert_eq!(parse_hotkey("ctrl+shift+F9").unwrap().vk, 0x78);
        assert_eq!(parse_hotkey("Win+K").unwrap().vk, b'K' as u32);
        assert!(parse_hotkey("Space").is_err());
        assert!(parse_hotkey("Ctrl+Alt+Nope").is_err());
    }
}
