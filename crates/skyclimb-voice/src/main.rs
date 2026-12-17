//! skyclimb-voice: a small always-on-top pop-up that listens while a hotkey toggle is on, cuts the
//! live transcript into clauses and hands each clause to a warm headless Claude Code session
//! that drives the desktop through the skyclimb MCP tools.

#![deny(unsafe_code)]

mod app;
mod audio;
mod backend;
mod bench;
mod brain;
mod eleven;
mod eval;
mod intent;
mod listen;
mod model;
mod paths;
mod release;
mod score;
mod segment;
mod stt;
#[allow(unsafe_code)]
mod sys;
mod timing;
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
  skyclimb-voice print-command [options]   print the Claude Code command line and exit
  skyclimb-voice stt-check [--stt B]       report whether backend B is usable (key found: yes/no)
  skyclimb-voice help [COMMAND]            this text, or the options of one command

OPTIONS
  --stt local|elevenlabs speech backend (default local, offline). elevenlabs needs
                         ELEVENLABS_API_KEY in the process or user environment.
  --keyterm-titles       allow window titles in recogniser keyterms (default: app and
                         control names only)
  --no-perceive          do not have the session read the screen when listening starts
  --hotkey SPEC          toggle listening (default Ctrl+Alt+Space)
  --cancel-hotkey SPEC   cancel the agent task (default Ctrl+Alt+Backspace; 'none' to disable)
                         Esc pressed twice within 600 ms while listening also cancels.
  --skyclimb EXE         skyclimb MCP server executable (default: skyclimb.exe next to this one)
  --stub-mcp FILE.mjs    use the lab stub MCP server instead (needs node)
  --stub-log FILE        where the stub logs tool calls
  --claude PATH          Claude Code executable (default: claude)
  --model NAME           Claude model (default: sonnet)
  --no-brain             do not start Claude Code; clauses are only logged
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
    "bench",
    "download-model",
    "transcribe",
    "print-command",
    "stt-check",
    "help",
    "bench-worker",
];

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
        model: a.value("--model").unwrap_or_else(|| "sonnet".into()),
        server,
    }))
}

fn model_dir(a: &Args, may_download: bool) -> Result<PathBuf, String> {
    if let Some(d) = a.value("--model-dir") {
        return Ok(PathBuf::from(d));
    }
    if may_download {
        model::KROKO_EN.ensure(a.flag("--yes"))
    } else {
        Ok(model::KROKO_EN.dir())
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
        Some("bench-worker") => return bench::worker(stt_choice(&a, false)?, release_opts(&a)?, a.flag("--fast")),
        Some("download-model") => {
            let dir = model::KROKO_EN.ensure(a.flag("--yes"))?;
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
            };
            return eval::run(&dir, &wavs, &o);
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
                    let dir = model::KROKO_EN.dir();
                    let ok = stt::ModelFiles::find(&dir).is_ok();
                    println!("local model installed: {} ({})", if ok { "yes" } else { "no" }, dir.display());
                }
            }
            return Ok(());
        }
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
        brain: if listen_mode { None } else { brain_config(&a)? },
        console_transcripts: listen_mode,
        perceive: !a.flag("--no-perceive"),
        keyterm_titles: a.flag("--keyterm-titles"),
        autostart: listen_mode,
    };

    let toggle_label = a.value("--hotkey").unwrap_or_else(|| "Ctrl+Alt+Space".into());
    let toggle = parse_hotkey(&toggle_label)?;
    let cancel_label = a.value("--cancel-hotkey").unwrap_or_else(|| "Ctrl+Alt+Backspace".into());
    let cancel = if cancel_label.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(parse_hotkey(&cancel_label)?)
    };
    let hint = format!("{toggle_label} to talk");

    let (tx, rx) = mpsc::channel();
    let show = matches!(input, app::Input::Mic) || a.flag("--show");
    if !show {
        app::run(opts, tx, rx, None, hint);
        return Ok(());
    }

    let core_tx = tx.clone();
    let mut core: Option<std::thread::JoinHandle<()>> = None;
    let mut rx_slot = Some(rx);
    let mut opts_slot = Some(opts);
    sys::run_popup(
        sys::PopupOpts {
            toggle,
            toggle_label: toggle_label.clone(),
            cancel,
        },
        tx,
        |handle, report| {
            let mut hint = hint.clone();
            if !report.toggle_ok {
                eprintln!(
                    "Could not register the hotkey {toggle_label}: another program probably uses it. Pick another with --hotkey, e.g. --hotkey Ctrl+Alt+F9."
                );
                hint = format!("{toggle_label} unavailable: click here to talk");
            }
            if !report.cancel_ok {
                eprintln!("Could not register the cancel hotkey {cancel_label}; use Esc twice or pick another with --cancel-hotkey.");
            }
            if report.toggle_ok {
                eprintln!("Ready. {toggle_label} toggles listening, {cancel_label} or Esc twice cancels, right-click the pop-up to quit.");
            }
            let (opts, rx) = (opts_slot.take().expect("opts"), rx_slot.take().expect("rx"));
            let toggle_failed = !report.toggle_ok;
            let tx2 = core_tx.clone();
            core = std::thread::Builder::new()
                .name("core".into())
                .spawn(move || {
                    let _ = toggle_failed;
                    app::run(opts, tx2, rx, Some(handle), hint)
                })
                .ok();
        },
    )?;
    if let Some(c) = core {
        let _ = c.join();
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("skyclimb-voice: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
