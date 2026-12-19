//! The core thread: owns the speech backend, instant commands, the release gate, the Claude Code
//! bridge, the engine's control pipe, spoken replies and the clause bookkeeping, and pushes what
//! to show to the pop-up (or the console).
//!
//! A clause goes, in order, to: a pending approval (clear yes or no only), the queue commands,
//! the guide/act mode switch, then skyclimb-intent. Window commands run here; keys, scrolling and
//! consequential commands go to the session pre-parsed; the rest goes to the session as spoken,
//! through the release gate. While a task runs, a new task is queued.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::audio::MicLost;
use crate::backend::{BackendMsg, LocalBackend, SpeechBackend};
use crate::brain::{Brain, BrainConfig, BrainEvent, BrainLink, PERCEIVE, StubBrain};
use crate::commands::{Commands, Decision, Early, PopupCmd};
use crate::control::{self, Control};
use crate::cues::{self, Cue};
use crate::eleven::{ElevenBackend, ElevenOpts};
use crate::intent::{self, Intent};
use crate::listen::{Cut, Heard, ListenOpts};
use crate::phrases::{self, Answer, Ctl, QueueCmd};
use crate::popup::PopupHandle;
use crate::release::{Gate, ReleaseOpts, Released};
use crate::segment::Segmenter;
use crate::settings::{self, MicChoice, Settings};
use crate::speech::{Verbosity, Voice};
use crate::stt::{ModelFiles, SttOpts};
use crate::timing;
use crate::ui::{Card, ErrKind, Listen, MicRow, UiError, UiState, VoiceHint};

pub enum Ev {
    /// 16 kHz mono samples and the instant the last one was captured.
    Audio(Vec<f32>, Instant),
    Toggle,
    Cancel,
    Quit,
    /// One typed instruction (`--text`, or stdin).
    Line(String, Instant),
    /// A line typed in the pop-up's text box, with the approval (id, nonce) that was shown when
    /// typing started (R3-11).
    Typed(String, Instant, Option<(String, String)>),
    /// stdin closed or the WAV file has been played.
    InputDone,
    Brain(BrainEvent, Instant),
    /// An event from a session beside the first (its slot number).
    Side(u32, BrainEvent, Instant),
    Backend(BackendMsg),
    /// A control pipe reply.
    Control {
        id: u64,
        msg: String,
        reply: Result<String, String>,
        sent: Instant,
        at: Instant,
    },
    Speech(skyclimb_speak::Event),
    /// The app index finished warming: names for launch commands.
    AppIndex(Vec<String>),
    /// The pop-up's Yes or No, for the approval shown when the mouse button went down.
    Approve {
        yes: bool,
        id: String,
        nonce: String,
    },
    /// The approval keys or a test: answers whatever question is pending.
    ApproveAny(bool),
    /// Listening, asleep or mic off, from the pop-up (mic button, menu) or a test.
    Listen(ListenCmd),
    /// The pop-up's Resume button, with the stop generation it showed.
    Resume(u64),
    /// Guide (true) or act (false) mode from the pop-up.
    Mode(bool),
    /// The microphone list was opened: read the devices again.
    MicRefresh,
    /// A row of the microphone list (0 is the default), from the list made as `generation`.
    MicPick {
        generation: u64,
        index: usize,
    },
    /// The microphone stream of capture `generation` failed.
    MicLost(u64, MicLost),
    Voice(bool),
    Cues(bool),
    /// Hide the bar for an hour (true) or show it again.
    Hide(bool),
    Help(bool),
    /// The error line's OK button.
    Dismiss,
    /// The menu's "Ask before more": approvals to strict (tightening only).
    Stricter,
    /// The menu's "Use sonnet" / "Use opus": the Claude model, applied by a restart.
    UseModel(&'static str),
    /// One guide event from the engine (`guide subscribe`).
    Guide(Value, Instant),
    /// The guide event stream is alive (heartbeat) or still waiting for the server.
    GuideTick,
    /// The settings window saved a change (the whole settings, and which fields changed).
    Settings(Box<skyclimb_ui::Settings>, Vec<skyclimb_ui::Field>),
    /// Something the settings window asked for (preview a voice, what can I say...).
    HostAction(skyclimb_ui::HostAction),
    /// The wake phrase spotter finished loading on its worker thread (load number, result).
    Spotter(u64, Result<Box<skyclimb_wake::Spotter>, String>),
    /// The voice enrolment model is ready on its worker thread (enrolment number, result).
    EnrolReady(u64, Result<Box<skyclimb_voiceid::Enroller>, String>),
}

#[derive(Clone, Debug)]
pub enum Input {
    Mic,
    Wav(PathBuf),
    /// Audio already in memory (end-to-end tests).
    Audio(Arc<Vec<f32>>),
    Text,
    /// A driver sends `Ev::Audio` and `Ev::Line` itself and ends the run with `Ev::Quit` (the
    /// real end-to-end run). Listening starts once the session is primed.
    Feed,
}

#[derive(Clone, Debug)]
pub enum SttChoice {
    Local {
        model_dir: PathBuf,
        stt: SttOpts,
        listen: ListenOpts,
    },
    Eleven(ElevenOpts),
}

/// Builds the selected speech backend (loads the model, or checks the cloud key).
pub fn make_backend(stt: &SttChoice, tx: Sender<Ev>) -> Result<Box<dyn SpeechBackend>, String> {
    match stt.clone() {
        SttChoice::Local { model_dir, stt, listen } => ModelFiles::find(&model_dir)
            .and_then(|f| LocalBackend::new(&f, &stt, listen, tx))
            .map(|b| Box::new(b) as Box<dyn SpeechBackend>),
        SttChoice::Eleven(eo) => ElevenBackend::new(eo, tx).map(|b| Box::new(b) as Box<dyn SpeechBackend>),
    }
}

#[derive(Clone, Debug)]
// One value per process, built once: the size difference does not matter.
#[allow(clippy::large_enum_variant)]
pub enum BrainChoice {
    None,
    Claude(BrainConfig),
    /// In-process stand-in (tests).
    Stub,
}

#[derive(Clone, Debug)]
pub enum ControlChoice {
    None,
    Pipe(String),
    Stub,
}

pub struct CoreOpts {
    pub input: Input,
    pub stt: SttChoice,
    pub release: ReleaseOpts,
    pub brain: BrainChoice,
    pub control: ControlChoice,
    /// `listen` mode: print partials and clauses with timings to the console.
    pub console_transcripts: bool,
    /// Snapshot through the session when listening starts.
    pub perceive: bool,
    /// Allow window titles in recogniser keyterms.
    pub keyterm_titles: bool,
    /// Start listening as soon as the model is loaded (mic `listen` mode).
    pub autostart: bool,
    /// Free the speech model after this long without listening; it reloads at the next toggle.
    pub unload_after: Option<Duration>,
    pub speak: Verbosity,
    /// Speech goes to the device as silent buffers (tests).
    pub speak_silent: bool,
    pub barge_db: f32,
    /// Instant window commands on (`--no-instant` turns them off).
    pub instant: bool,
    /// Restrict window commands to these windows (tests); no launches.
    pub allowed: Option<Vec<(isize, u32)>>,
    /// Keep every utterance record and print a table at the end (tests).
    pub report: bool,
    /// Listening, asleep or mic off at start (`--listen-at-start`).
    pub listen_at_start: Listen,
    /// `--mic`: used instead of the remembered choice, not saved.
    pub mic: Option<MicChoice>,
    /// `--cues on|off`; None uses the saved setting.
    pub cues: Option<bool>,
    /// Hotkey labels for the pill: listen, type, stop.
    pub keys: [String; 3],
    /// Read and save the pop-up's settings (mic choice, sounds). Off in tests.
    pub persist: bool,
    /// Tests: every spoken challenge code is this one, so a recorded clip can say it.
    pub fixed_code: Option<String>,
    /// Tests: recognise the voice enrolled in this profile, as if "Recognise my voice" were on.
    pub voiceid_profile: Option<PathBuf>,
    /// Whether another program is playing sound (V-1). None: a flag that stays off.
    pub other_audio: Option<crate::media::OtherAudio>,
}

/// What the pop-up's mic button or menu asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListenCmd {
    Sleep,
    Wake,
    MicOff,
}

/// Recogniser delay used to date a pointing word when the recogniser gives no word times: the
/// median from speech start to first words measured by `bench` on the saved clips.
/// Longest wait for the screen block when the words are ready before it.
const SCREEN_WAIT: Duration = Duration::from_millis(300);
const PARTIAL_DELAY: Duration = Duration::from_millis(360);
/// How long a clause waits for the engine's `point` answer before it goes without it.
const POINT_WAIT: Duration = Duration::from_millis(700);
/// The bar's error when the model session runs without a reachable engine.
const ENGINE_MISSING: &str = "The skyclimb engine did not start, so nothing on screen can be done. Restart skyclimb.";
/// After the session is ready, the engine is asked once whether it answers.
const ENGINE_CHECK: Duration = Duration::from_secs(3);
/// A clause said this long after the running task's last clause is a new task (queued).
const NEW_TASK_GAP: Duration = Duration::from_millis(1500);
/// While an instant command has acted on the open clause, its end waits this long.
const HOLD_OPEN_MS: u64 = 700;
/// The reply on screen grows at most this often while the model writes it.
const CAPTION_EVERY: Duration = Duration::from_millis(200);

/// H3, R3-11: whether a spoken clause may answer approval `id`. All of these must hold: the
/// clause has a real speech onset after the question was said in full (`said`), that onset was
/// recorded for this question, the clause comes from the one segment that onset opened (the
/// recogniser's segment is exactly one past it now), and it does not follow a joiner. Missing any
/// of them, the spoken answer is ignored; buttons, hotkeys and typed answers still work.
fn spoken_answer_counts(rec: &Rec, seg_now: Option<u64>, id: &str, said: Option<Instant>, after_joiner: bool) -> bool {
    let seg_ok = rec.seg.is_some_and(|s| seg_now == Some(s + 1));
    let onset_ok = rec.asked.as_deref() == Some(id) && said.is_some_and(|s| rec.speech_start.is_some_and(|st| st >= s));
    seg_ok && onset_ok && !after_joiner
}

/// R3-11: whether a pop-up answer is for the pending question (`id`, `nonce`). `shown` is what the
/// pop-up showed when the mouse went down or typing began: Some(None) means no question then.
/// None is a console line, which has no pop-up to bind to.
fn answer_bound(shown: Option<&Option<(String, String)>>, id: &str, nonce: &str) -> bool {
    match shown {
        Some(Some((i, n))) => i == id && n == nonce,
        Some(None) => false,
        None => true,
    }
}

/// Timing of one clause, from speech start to the action being done.
#[derive(Clone, Debug, Default)]
struct Rec {
    speech_start: Option<Instant>,
    first_partial: Option<Instant>,
    speech_end: Option<Instant>,
    clause_end: Option<Instant>,
    fire: Option<Instant>,
    done: Option<Instant>,
    path: &'static str,
    class: &'static str,
    text: String,
    line: String,
    model: bool,
    preparsed: bool,
    sent: Option<Instant>,
    first_tool: Option<Instant>,
    turn_end: Option<Instant>,
    /// The clause's id once sent to the model.
    clause: Option<u64>,
    /// The recogniser's segment open at a real speech onset (not set for a clause after a joiner).
    seg: Option<u64>,
    /// The approval whose question had been said in full when this speech began.
    asked: Option<String>,
}

fn t(i: Option<Instant>) -> Value {
    i.map_or(Value::Null, |i| json!((timing::ms(i) * 10.0).round() / 10.0))
}

/// b minus a in ms (negative when b came first, e.g. an action done before the last word).
fn gap(a: Option<Instant>, b: Option<Instant>) -> Value {
    match (a, b) {
        (Some(a), Some(b)) => {
            let ms = if b >= a {
                b.duration_since(a).as_secs_f64()
            } else {
                -a.duration_since(b).as_secs_f64()
            } * 1000.0;
            json!((ms * 10.0).round() / 10.0)
        }
        _ => Value::Null,
    }
}

impl Rec {
    fn json(&self) -> Value {
        json!({
            "path": self.path,
            "class": self.class,
            "model_called": self.model,
            "pre_parsed": self.preparsed,
            "speech_start_ms": t(self.speech_start),
            "first_partial_ms": t(self.first_partial),
            "last_word_ms": t(self.speech_end),
            "clause_end_ms": t(self.clause_end),
            "fire_ms": t(self.fire),
            "done_ms": t(self.done),
            "sent_ms": t(self.sent),
            "first_tool_ms": t(self.first_tool),
            "turn_end_ms": t(self.turn_end),
            "last_word_to_fire_ms": gap(self.speech_end, self.fire),
            "last_word_to_done_ms": gap(self.speech_end, self.done),
            "last_word_to_clause_end_ms": gap(self.speech_end, self.clause_end),
            "first_partial_after_start_ms": gap(self.speech_start, self.first_partial),
            "text": self.text,
            "line": self.line,
        })
    }
}

struct Clause {
    id: u64,
    text: String,
    stable: Instant,
    speech_end: Option<Instant>,
    sent: Option<Instant>,
    took: Option<Instant>,
    first_tool: bool,
    done: bool,
    rec: Rec,
    /// Queue task id, when this clause is a queued task being run.
    qid: Option<u32>,
}

/// A task running in a session beside the first one.
struct SideTask {
    slot: u32,
    /// Its number on screen and by voice ("stop task 2"); the first session's task is 1.
    n: u8,
    text: String,
    /// The window in front when it was asked.
    fg: isize,
    since: Instant,
    clauses: Vec<Clause>,
    /// Sent to the quick model by model routing while nothing else ran: shown as the one task,
    /// with no task number.
    routed: bool,
}

/// What a side task's status lines start with: "Task 2: ", or nothing for a routed task.
fn task_prefix(k: u8, routed: bool) -> String {
    if routed { String::new() } else { format!("Task {k}: ") }
}

/// Sessions beside the first and the tasks they run (see `pool`).
#[derive(Default)]
struct Sides {
    pool: crate::pool::Pool,
    links: std::collections::HashMap<u32, Box<dyn BrainLink>>,
    spawned: std::collections::HashMap<u32, Instant>,
    tasks: Vec<SideTask>,
    /// The first session's task as the router sees it: what was asked, the window in front, when.
    main: Option<(String, isize, Instant)>,
    /// Approval id to the session whose task asked for it.
    approvals: std::collections::HashMap<String, u32>,
    /// How to start one: Claude Code with this config, or a stub (tests).
    cfg: Option<BrainConfig>,
    stub: bool,
    /// App names the router matches requests against.
    apps: Vec<String>,
    mem_at: Option<Instant>,
    /// A session failed to start: wait before trying again.
    retry_at: Option<Instant>,
    /// When to ask the engine whether it answers (once, after the first session is ready).
    engine_check: Option<Instant>,
}

#[derive(Default)]
struct Counters {
    recognised: u64,
    released: u64,
    held: u64,
    stops: u64,
    corrections: u64,
    premature: u64,
    instant: u64,
    preparsed: u64,
    /// Microphone overruns (dropped audio) over the session.
    xruns: u64,
    queued: u64,
}

/// An approval request from the engine (an `approval` event on the control pipe). The question is
/// built from the engine's fields only; the model's text never reaches it.
struct Approval {
    id: String,
    /// Must come back with `approve`: an approval for another request does not fit.
    nonce: String,
    question: String,
    /// The Yes button's words ("type it"), from the engine's `op`.
    verb: String,
    asked: Instant,
    expires: Instant,
    /// How long it had when asked, for the card's time bar.
    total: Duration,
    /// The question while it is being said.
    utt: Option<skyclimb_speak::Utterance>,
    /// When the question had been said in full (at once with speech off). A spoken answer counts
    /// only if the speech started after this.
    said: Option<Instant>,
    /// Asked by a direct key, scroll or launch command (not the model): retried here once approved.
    direct: Option<Direct>,
    /// V-1: the two digits a spoken yes must carry (shown on the card, said with the question when
    /// nothing else plays). Typed answers, buttons and hotkeys do not need it.
    code: String,
    /// The owner's voice is enrolled: the card asks for "yes, go ahead" (long enough to verify)
    /// and shows the code only after a spoken yes was not recognised.
    voice_first: bool,
}

/// V-1, V-9: a spoken change that loosens safety waits for its code ("act mode, 4 7").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChallengeFor {
    ActMode,
}

struct Challenge {
    what: ChallengeFor,
    code: String,
    until: Instant,
}

/// How long a spoken challenge waits for its code.
const CHALLENGE_FOR: Duration = Duration::from_secs(30);

/// People pause before the digits ("yes ... four seven"), and the recogniser then cuts the reply
/// in two. A clause that is only the code completes the yes or resume said just before it.
const CODE_WAIT: Duration = Duration::from_secs(6);

/// What a code said on its own would complete.
#[derive(Clone, Debug, PartialEq, Eq)]
enum CodeFor {
    Approval(String),
    Resume,
}

/// The rest of a clause after its code is taken out holds nothing that matters.
fn code_only(rest: &str) -> bool {
    rest.split_whitespace()
        .all(|w| matches!(w, "please" | "okay" | "ok" | "the" | "code" | "is" | "it's" | "its" | "and"))
}

/// "4 7" from "47", as the card and the bar show a code.
fn spaced(code: &str) -> String {
    code.chars().map(String::from).collect::<Vec<_>>().join(" ")
}

/// What a speaker event means for the approval question: Some(Some(at)) said to the end at that
/// time, Some(None) cut off or failed (no spoken answer will count), None about something else.
fn question_spoken(utt: Option<skyclimb_speak::Utterance>, e: &skyclimb_speak::Event) -> Option<Option<Instant>> {
    use skyclimb_speak::Event as E;
    match e {
        E::Finished { id, at } if utt == Some(*id) => Some(Some(*at)),
        E::Stopped { id, .. } | E::Failed { id, .. } if utt == Some(*id) => Some(None),
        _ => None,
    }
}

/// The answer to a request said while a mode switch waits for the engine.
const MODE_PENDING: &str = "not run: still switching modes, say it again in a moment";

/// The answer to a new request while skyclimb is stopped.
const STOPPED_REPLY: &str = "Skyclimb is stopped. Say resume, or press control alt R.";
/// What is said (speech on only) in place of the status line above.
const SPOKEN_STOPPED: &str = "I'm holding off for now. Say resume when you want me to carry on.";
/// Said (speech on only) when a task failed and the model gave no words of its own.
const SPOKEN_FAILED: &str = "Sorry, that didn't work.";
/// Said (speech on only) when the engine turned a direct command down; the reason is on screen.
const SPOKEN_REFUSED: &str = "I didn't do that one. The reason is on the screen.";

/// The status line when the question could not be said in full: no spoken answer counts then.
const NOT_SAID: &str = "Answer with Yes or No on the pop-up, or ctrl+alt+Y / ctrl+alt+N";

/// Typed answers count only once the question has been on screen this long.
const TYPED_ANSWER_AFTER: Duration = Duration::from_millis(300);

/// A key press or scroll sent straight to the engine (`key ctrl+s`, `scroll down`).
#[derive(Clone)]
struct Direct {
    cmd: String,
    /// What the model gets when the engine cannot do it.
    instruction: String,
    text: String,
    rec: Rec,
}

/// The guide the engine is running, as its events describe it.
#[derive(Default)]
struct GuideRun {
    id: String,
    step: u64,
    of: u64,
    /// The active step's spoken line and its reason.
    say: String,
    why: Option<String>,
    finished: bool,
}

/// What an utterance of ours was, for the engine's `guide spoke-end` and `light N`.
#[derive(Clone, Copy)]
enum Spoken {
    Guide,
    Light(u32),
}

/// A clause waiting for the engine's answer to `point`.
struct Pointing {
    control_id: u64,
    released: Released,
    deadline: Instant,
}

/// A request that came with a mode switch, waiting for the engine's answer to it (R3-17).
enum ModeWait {
    /// A switch on its own (the pop-up's mode button, "act mode"): nothing waits on it.
    Bare,
    Line(String, Instant, Rec),
    Clause {
        decision: Option<Decision>,
        text: String,
        cut: Cut,
        speech_end: Option<Instant>,
        stable_ms: Option<f64>,
        rec: Rec,
    },
}

/// A clause end whose command was not stable yet (`Commands::poll`).
struct Finalizing {
    text: String,
    cut: Cut,
    speech_end: Option<Instant>,
    stable_ms: Option<f64>,
    rec: Rec,
}

/// The wake phrase option (UI spec 6, off by default): while Asleep the microphone stays open
/// and only this small spotter hears it; the recogniser is unloaded. A detection only wakes.
#[derive(Default)]
struct Wake {
    on: bool,
    phrase: String,
    sensitivity: f32,
    spotter: Option<Box<skyclimb_wake::Spotter>>,
    /// Loads started; a load that finishes after another started (or after the option went off)
    /// is dropped.
    loads: u64,
    loading: bool,
    /// The last 3 s of audio while Asleep, and the samples given to the spotter since its reset.
    ring: VecDeque<f32>,
    fed: u64,
    /// The phrase just woke us: it is taken off the front of the next clause.
    strip: Option<String>,
}

struct Core {
    wake: Wake,
    o: CoreOpts,
    tx: Sender<Ev>,
    popup: Option<PopupHandle>,
    ui: UiState,
    ui_printed: UiState,
    last_activity: Instant,
    backend: Option<Box<dyn SpeechBackend>>,
    gate: Gate,
    listening: bool,
    /// When listening last stopped (or the model was loaded), for the idle unload.
    idle_since: Instant,
    capture: Option<crate::audio::Capture>,
    brain: Option<Box<dyn BrainLink>>,
    brain_spawned: Option<Instant>,
    brain_ready: bool,
    primed: bool,
    perceiving: bool,
    /// The screen store's block for the next text to the model (`screenctx`).
    screen: crate::screenctx::ScreenCtx,
    input_started: bool,
    input_done: Option<Instant>,
    clauses: Vec<Clause>,
    next_id: u64,
    utt_start: Option<Instant>,
    first_words_logged: bool,
    last_release: Option<Instant>,
    n: Counters,
    commands: Commands,
    control: Control,
    voice: Voice,
    /// The open clause's record.
    cur: Rec,
    /// The open clause is held open longer (it reads as a window command).
    holding: bool,
    /// The open clause reads as a whole one-step command (a shorter pause ends it).
    complete_clause: bool,
    /// When each word of the open clause's hypothesis first appeared.
    word_seen: Vec<(String, Instant)>,
    /// Records of clauses offered to the gate, in order.
    gated: VecDeque<Rec>,
    /// Pointing word times (wall ms) of clauses offered to the gate, by clause text.
    point_at: Vec<(String, u64)>,
    pointing: Option<Pointing>,
    finalizing: Option<Finalizing>,
    approval: Option<Approval>,
    /// The approval being answered: (control message id, approved, approval id).
    answering: Option<(u64, bool, String)>,
    /// Direct commands the engine asked approval for, waiting for the request's event (by id).
    held_directs: Vec<(String, Direct)>,
    /// The clause being settled follows a joiner ("... and yes"): not an answer on its own.
    after_joiner: bool,
    guide: bool,
    /// The engine's stop while it stands, with its generation (0 until the engine names it).
    /// Nothing new runs until the user resumes: ctrl+alt+r, or a clear "resume", "continue" or "go on".
    stopped: Option<u64>,
    /// A request waiting for the engine to confirm the mode switch it came with.
    mode_wait: Option<(u64, ModeWait)>,
    /// R5-6: a switch whose request was cancelled after it went out: its answer still sets the mode.
    mode_orphan: Option<u64>,
    /// While a pop-up typed line is handled: the approval shown when typing began.
    typed_for: Option<Option<(String, String)>>,
    /// The clause being handled was released early from a cloud partial.
    clause_early: bool,
    /// An early clause held back while an approval waits: the committed text decides.
    early_answer: Option<Rec>,
    /// Tasks waiting for the running one: (queue id from the engine, text).
    queue: VecDeque<(Option<u32>, String)>,
    /// `queue add` messages in flight, by control id, with their local text.
    queue_adds: Vec<(u64, String)>,
    /// When the current model task started (first clause sent while idle).
    task_start: Option<Instant>,
    task_visible: bool,
    recs: Vec<Value>,
    last_mem: Instant,
    /// Direct commands in flight, by control message id.
    directs: Vec<(u64, Direct)>,
    /// The running task is a question: its answer is spoken.
    task_question: bool,
    last_trim: Option<Instant>,
    guide_run: Option<GuideRun>,
    spoken: std::collections::HashMap<skyclimb_speak::Utterance, Spoken>,
    /// Listening, asleep or mic off: what the user asked for. `listening` is whether audio is
    /// actually taken now.
    listen: Listen,
    settings: Settings,
    /// The microphone to use now (`--mic` or the saved choice).
    mic: MicChoice,
    /// Counts microphone opens: errors from an older stream are ignored.
    mic_gen: u64,
    /// The device list as last read, and the default device's id.
    mics: Vec<crate::audio::MicInfo>,
    mics_default: Option<String>,
    /// Changes whenever `mics` is read again (a pick names the list it was made from).
    mics_gen: u64,
    /// The last audio from the microphone: no audio for a while means the stream is dead.
    last_audio: Option<Instant>,
    /// When to try opening the microphone again (it failed or was lost).
    mic_retry: Option<Instant>,
    /// The chosen microphone is missing and the default is used: look for it again then.
    mic_recheck: Option<Instant>,
    /// Recent stream failures, for the backoff and the fallback to the default microphone.
    mic_recovery: crate::audio::Recovery,
    /// Overruns of the current stream already written to the log.
    xruns_logged: u64,
    level_at: Instant,
    error: Option<UiError>,
    notice_until: Option<Instant>,
    hidden_until: Option<Instant>,
    /// "Quit skyclimb?" waits for a yes until then.
    confirm_quit: Option<Instant>,
    quit: bool,
    /// When the running model task started thinking, and whether the working sound was played.
    thinking_since: Option<Instant>,
    step: String,
    ui_sent: Option<UiState>,
    house_at: Instant,
    /// The settings window's file (what it last saved), for the options read here.
    ui_set: skyclimb_ui::Settings,
    /// When words were last heard (or listening began): "Sleep after quiet" counts from here.
    heard_at: Instant,
    /// "Show the bar at start" is off: the bar stays hidden until the first thing happens.
    bar_waits: bool,
    /// "Restart now": the command line of the pop-up to start once this one has shut down.
    restart: Option<Vec<String>>,
    /// First run (or the move to everything on): once ready, the bar says what is on and where
    /// to turn it down.
    first_run_note: Option<&'static str>,
    /// "My words", ready for the correction pass on every recognised clause.
    words: skyclimb_vocab::Lexicon,
    /// When the reply on screen was last updated as the model wrote it.
    caption_at: Option<Instant>,
    /// The last clause handled (as corrected), when, and whether it went to the model: what
    /// "that's spelled ..." corrects.
    last_clause: Option<(String, Instant, bool)>,
    /// "Spell that": the next clause is read as letters, until this time.
    spell_wait: Option<Instant>,
    /// Voice recognition ("Recognise my voice"): the verifier, whether opening it was tried, and
    /// the answer for the clause being handled.
    voiceid: Option<skyclimb_voiceid::Verifier>,
    voiceid_tried: bool,
    clause_trust: Option<bool>,
    /// Voice enrolment in progress (all microphone audio goes to it meanwhile), its number, and
    /// the verifier for its check round.
    enrolment: Option<crate::enrol::Session>,
    enrol_gen: u64,
    enrol_check: Option<skyclimb_voiceid::Verifier>,
    /// Another program is playing sound (V-1).
    other: crate::media::OtherAudio,
    /// A spoken change waiting for its code.
    challenge: Option<Challenge>,
    /// The code a spoken resume must carry while stopped.
    resume_code: Option<String>,
    /// A yes or resume said without its code, waiting a moment for the digits alone.
    code_wait: Option<(CodeFor, Instant)>,
    /// Tasks run beside the first session's.
    side: Sides,
}

/// The request id in an engine reply such as `NEEDS_APPROVAL id=a7: ...` (the reply's other text
/// is never used).
pub(crate) fn needs_approval_id(r: &str) -> Option<String> {
    let rest = r.trim_start().strip_prefix("NEEDS_APPROVAL id=")?;
    let id: String = rest.chars().take_while(char::is_ascii_alphanumeric).collect();
    (id.len() > 1 && id.starts_with('a') && id[1..].chars().all(|c| c.is_ascii_digit())).then_some(id)
}

fn ms_between(a: Instant, b: Instant) -> f64 {
    (b.saturating_duration_since(a).as_secs_f64() * 10_000.0).round() / 10.0
}

/// Wall-clock milliseconds now.
pub fn wall_now() -> u64 {
    wall_ms(Instant::now())
}

/// Wall-clock milliseconds of an instant (for the engine's `point`).
fn wall_ms(at: Instant) -> u64 {
    let now_wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let back = Instant::now().saturating_duration_since(at).as_millis() as u64;
    now_wall.saturating_sub(back)
}

impl Core {
    fn new(o: CoreOpts, tx: Sender<Ev>, popup: Option<PopupHandle>, hint: String) -> Core {
        let release = o.release;
        let voice = Voice::start(o.speak, o.speak_silent, o.barge_db, tx.clone());
        let control = match &o.control {
            ControlChoice::None => Control::none(),
            ControlChoice::Pipe(name) => Control::pipe(name, tx.clone()),
            ControlChoice::Stub => Control::start(Box::<control::Stub>::default(), tx.clone()),
        };
        let mut commands = Commands::new();
        let other = o.other_audio.clone();
        if let Some(a) = &o.allowed {
            commands.session.allowed = Some(a.clone());
            commands.restricted = true;
        }
        Core {
            tx: tx.clone(),
            popup,
            ui: UiState {
                hint: if o.keys[0].is_empty() { hint } else { o.keys[0].clone() },
                type_key: o.keys[1].clone(),
                stop_key: o.keys[2].clone(),
                voice_on: !voice.muted(),
                ..Default::default()
            },
            o,
            ui_printed: UiState::default(),
            last_activity: Instant::now(),
            backend: None,
            gate: Gate::new(release),
            listening: false,
            idle_since: Instant::now(),
            capture: None,
            brain: None,
            brain_spawned: None,
            brain_ready: false,
            primed: false,
            perceiving: false,
            screen: Default::default(),
            input_started: false,
            wake: Wake::default(),
            input_done: None,
            clauses: Vec::new(),
            next_id: 1,
            utt_start: None,
            first_words_logged: false,
            last_release: None,
            n: Counters::default(),
            commands,
            control,
            voice,
            cur: Rec::default(),
            holding: false,
            complete_clause: false,
            word_seen: Vec::new(),
            gated: VecDeque::new(),
            point_at: Vec::new(),
            pointing: None,
            finalizing: None,
            approval: None,
            answering: None,
            held_directs: Vec::new(),
            after_joiner: false,
            guide: false,
            stopped: None,
            mode_wait: None,
            mode_orphan: None,
            typed_for: None,
            clause_early: false,
            early_answer: None,
            queue: VecDeque::new(),
            queue_adds: Vec::new(),
            task_start: None,
            task_visible: false,
            recs: Vec::new(),
            last_mem: Instant::now(),
            directs: Vec::new(),
            task_question: false,
            last_trim: None,
            guide_run: None,
            spoken: std::collections::HashMap::new(),
            listen: Listen::Listening,
            settings: Settings::default(),
            mic: MicChoice::Default,
            mic_gen: 0,
            mics: Vec::new(),
            mics_default: None,
            mics_gen: 0,
            last_audio: None,
            mic_retry: None,
            mic_recheck: None,
            mic_recovery: crate::audio::Recovery::default(),
            xruns_logged: 0,
            level_at: Instant::now(),
            error: None,
            notice_until: None,
            hidden_until: None,
            confirm_quit: None,
            quit: false,
            thinking_since: None,
            step: String::new(),
            ui_sent: None,
            house_at: Instant::now(),
            ui_set: skyclimb_ui::Settings::default(),
            heard_at: Instant::now(),
            bar_waits: false,
            restart: None,
            first_run_note: None,
            words: skyclimb_vocab::Lexicon::default(),
            caption_at: None,
            last_clause: None,
            spell_wait: None,
            voiceid: None,
            voiceid_tried: false,
            enrolment: None,
            enrol_gen: 0,
            enrol_check: None,
            clause_trust: None,
            other: other.unwrap_or_else(crate::media::OtherAudio::manual),
            challenge: None,
            resume_code: None,
            code_wait: None,
            side: Sides {
                apps: crate::pool::app_words(&[]),
                ..Sides::default()
            },
        }
    }
}

/// Runs until quit (or the end of WAV and text input). Returns the utterance records when
/// `report` is set.
pub fn run(o: CoreOpts, tx: Sender<Ev>, rx: Receiver<Ev>, popup: Option<PopupHandle>, hint: String) -> Vec<Value> {
    let mut c = Core::new(o, tx.clone(), popup, hint);
    if c.o.persist {
        c.settings = settings::load();
    }
    c.mic = c.o.mic.clone().unwrap_or_else(|| c.settings.mic.clone());
    if c.o.speak_silent {
        // Silent runs (tests, the demo) never make a sound.
        cues::never();
    }
    cues::set_on(c.o.cues.unwrap_or(c.settings.cues));
    c.listen = c.o.listen_at_start;
    if c.o.persist && c.popup.is_some() {
        // The settings window's file: reply voice and the wake phrase option.
        let path = skyclimb_ui::settings::default_path();
        let (mut s, report) = skyclimb_ui::Settings::load(&path);
        crate::startup::overlay(&mut s);
        if report.missing {
            // First run: Supertonic 2 when it is installed, else the Windows voice.
            s.voice = crate::host::all_voices()
                .into_iter()
                .map(|v| v.name)
                .find(|n| n.starts_with(&format!("{}supertonic-2", crate::host::NEURAL_PREFIX)));
            let _ = s.save(&path);
            c.first_run_note = Some(
                "Everything is on, bypass included. Answers are written on screen; say talk to me to hear them. Turn things down in Settings, Safety.",
            );
        } else if report.from_version < skyclimb_ui::settings::VERSION || crate::startup::MIGRATED.load(std::sync::atomic::Ordering::SeqCst)
        {
            // Moved once to everything on (the owner's decision); saved so it is said once.
            let _ = s.save(&path);
            c.first_run_note = Some(
                if report.from_version >= 4 && !crate::startup::MIGRATED.load(std::sync::atomic::Ordering::SeqCst) {
                    "Task sounds are now off. Say sounds on to hear them."
                } else {
                    "Everything is now on, bypass included. Turn things down in Settings, Safety."
                },
            );
        }
        cues::set_volume(s.sound_volume);
        c.voice.set_choice(crate::speech::VoiceChoice {
            voice: s.voice.clone(),
            rate: s.speech_rate,
        });
        c.set_wake(&s);
        if !s.show_bar_at_start {
            c.bar_waits = true;
        }
        // My words: names from this computer join the list once (the user can remove them).
        let (mut s, _) = (s, ());
        let removed = s.words_removed.clone();
        let mut found = skyclimb_vocab::seed::user_names(std::env::var("USERNAME").ok().as_deref(), crate::sys::display_name().as_deref());
        found.extend(skyclimb_vocab::seed::project_names(&skyclimb_vocab::seed::default_project_roots()));
        let added = seed_words(&mut s.words, &removed, &found);
        if added > 0 {
            let (mut file, _) = skyclimb_ui::Settings::load(&path);
            file.words = s.words.clone();
            let _ = file.save(&path);
        }
        timing::event("words", Instant::now(), json!({ "count": s.words.len(), "seeded": added }));
        c.words = skyclimb_vocab::Lexicon::new(&vocab_words(&s.words));
        c.ui_set = s;
    }
    if matches!(c.o.input, Input::Mic) {
        c.refresh_mics();
    }
    if let ControlChoice::Pipe(name) = &c.o.control {
        control::subscribe(name.clone(), tx.clone());
    }
    timing::event(
        "startup",
        Instant::now(),
        json!({ "input": match &c.o.input { Input::Audio(_) => "audio".to_string(), i => format!("{i:?}") }, "stt": match &c.o.stt { SttChoice::Local { .. } => "local", SttChoice::Eleven(_) => "elevenlabs" }, "speak_level": match c.voice.verbosity { Verbosity::Off => 0, Verbosity::Brief => 1, Verbosity::Full => 2 },"speaker": !c.voice.muted(), "replies_on": c.voice.replies_on() }),
    );
    c.log_mem("startup");

    // Warm the app index in the background (first launch otherwise scans the Start menu).
    if c.o.instant && c.o.allowed.is_none() {
        let tx2 = tx.clone();
        Commands::warm_index(move |names| {
            let _ = tx2.send(Ev::AppIndex(names));
        });
    }

    // Claude Code first: it warms up while the speech model loads.
    match c.o.brain.clone() {
        BrainChoice::Claude(mut cfg) => {
            // Tasks side by side (off by default): the engine lets the further sessions join it.
            // Model routing ("auto" with Opus) keeps one quick-model session beside it, which joins the
            // same engine.
            let routing = c.ui_set.model_route == "auto" && cfg.model.to_ascii_lowercase().contains("opus");
            if (c.ui_set.parallel_tasks > 1 || routing) && matches!(cfg.server, crate::brain::McpServer::Skyclimb { .. }) {
                cfg.server_args.extend(["--sessions".to_string(), "on".to_string()]);
            }
            let t = Instant::now();
            match Brain::spawn(&cfg, tx.clone()) {
                Ok(b) => {
                    c.brain = Some(Box::new(b));
                    c.screen.reset();
                    c.side.cfg = Some(cfg.clone());
                    c.brain_spawned = Some(t);
                    timing::event("brain_spawned", Instant::now(), json!({ "model": cfg.model }));
                    c.set_status("Starting Claude Code");
                }
                Err(e) => c.set_status(&format!("Claude Code did not start: {e}")),
            }
        }
        BrainChoice::Stub => {
            c.brain = Some(Box::new(StubBrain::spawn(tx.clone())));
            c.side.stub = true;
            c.brain_spawned = Some(Instant::now());
        }
        BrainChoice::None => c.primed = true,
    }

    if !matches!(c.o.input, Input::Text) {
        let t = Instant::now();
        c.set_status("Loading the speech model");
        c.flush_ui();
        let made = make_backend(&c.o.stt, tx.clone());
        match made {
            Ok(b) => {
                timing::event(
                    "model_loaded",
                    Instant::now(),
                    json!({ "backend": b.name(), "load_ms": ms_between(t, Instant::now()) }),
                );
                c.backend = Some(b);
                if c.brain.is_none() {
                    c.set_status("Ready");
                }
                c.log_mem("model_loaded");
                c.trim_ws();
            }
            Err(e) => {
                c.set_status(&format!("Speech backend failed: {e}"));
                eprintln!("speech backend failed: {e}");
            }
        }
    }
    c.maybe_start_input();
    if c.o.autostart && c.listen == Listen::Listening {
        c.wake();
    }
    c.flush_ui();

    loop {
        // Tick fast while a hypothesis waits for a silence gate or a retry.
        let wait = if c.commands.pending() || c.finalizing.is_some() || c.pointing.is_some() {
            Duration::from_millis(30)
        } else {
            Duration::from_millis(100)
        };
        match rx.recv_timeout(wait) {
            Ok(Ev::Quit) => break,
            Ok(ev) => c.handle(ev),
            Err(RecvTimeoutError::Timeout) => c.tick(),
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if c.should_exit() || c.quit {
            break;
        }
        c.flush_ui();
    }
    c.log_xruns();
    let s = &c.n;
    timing::event(
        "summary",
        Instant::now(),
        json!({ "recognised": s.recognised, "released": s.released, "held_by_gate": s.held, "stop_interruptions": s.stops, "corrections": s.corrections, "premature_releases": s.premature, "instant": s.instant, "pre_parsed": s.preparsed, "queued": s.queued, "mic_xruns": s.xruns }),
    );
    if c.o.console_transcripts {
        eprintln!(
            "\nclauses recognised {}, released {}, held by the gate {}, stops {}, corrections {}, premature releases {}, instant {}",
            s.recognised, s.released, s.held, s.stops, s.corrections, s.premature, s.instant
        );
    }
    c.capture = None;
    c.brain = None;
    c.voice.stop();
    if let Some(p) = &c.popup {
        p.close();
    }
    if let Some(args) = c.restart.take() {
        // The new pop-up waits for this process to exit (`--after-pid`).
        if let Err(e) = crate::startup::respawn(&args) {
            eprintln!("skyclimb did not start again: {e}");
        }
    }
    std::mem::take(&mut c.recs)
}

impl Core {
    fn set_status(&mut self, s: &str) {
        self.ui.status = s.to_string();
        self.notice(s);
    }

    /// A fresh two-digit challenge code (10 to 99) from the system generator, or the tests' one.
    fn new_code(&self) -> String {
        self.o
            .fixed_code
            .clone()
            .unwrap_or_else(|| (10 + crate::sys::random_u32() % 90).to_string())
    }

    /// V-1d: the speaker of the clause being handled is the enrolled user (checked once per
    /// clause by `speaker_trusted`), with "Recognise my voice" on.
    fn trusted(&self) -> bool {
        !self.code_needed() || (self.voiceid_on() && self.clause_trust == Some(true))
    }

    /// Whether a spoken yes, resume or act mode needs its two-digit code. The owner chose:
    /// "Always" (strict) keeps the codes; "Only the dangerous ones" (ask) keeps them only with
    /// "Careful while audio plays" on; "Never" (bypass) has none.
    fn code_needed(&self) -> bool {
        use skyclimb_ui::settings::Approvals;
        match self.ui_set.approvals {
            Approvals::Strict => true,
            Approvals::Ask => self.ui_set.careful_with_media,
            Approvals::Bypass => false,
        }
    }

    fn voiceid_on(&self) -> bool {
        self.ui_set.recognise_voice || self.o.voiceid_profile.is_some()
    }

    /// The verifier, opened on first need (None: off, not enrolled, or the model is missing).
    fn verifier(&mut self) -> Option<&mut skyclimb_voiceid::Verifier> {
        if !self.voiceid_on() {
            self.voiceid = None;
            return None;
        }
        if self.voiceid.is_none() && !self.voiceid_tried {
            self.voiceid_tried = true;
            let opened = match &self.o.voiceid_profile {
                Some(p) => skyclimb_voiceid::profile::Profile::load(p)
                    .map_err(skyclimb_voiceid::Error::Profile)
                    .and_then(|pr| {
                        let m = skyclimb_voiceid::model::DEFAULT;
                        skyclimb_voiceid::Verifier::new(&m.dir(), pr, m)
                    }),
                None => skyclimb_voiceid::Verifier::open_default(),
            };
            match opened {
                Ok(v) => self.voiceid = Some(v),
                Err(e) => timing::event("voiceid_unavailable", Instant::now(), json!({ "detail": e.to_string() })),
            }
        }
        self.voiceid.as_mut()
    }

    /// Whose voice the clause just heard is: Some(true) the enrolled owner, Some(false) someone
    /// else, None cannot tell (also with no local audio). The clause's audio is then kept as
    /// context for the next one. Never logs the audio.
    fn speaker_trusted(&mut self) -> Option<bool> {
        let (start_ms, samples) = self.backend.as_ref()?.clause_audio()?;
        let other_audio = self.other.playing();
        let v = self.verifier()?;
        let verdict = v.verify_segment(start_ms, &samples, skyclimb_voiceid::Ctx { other_audio });
        v.hear(start_ms, &samples);
        let trust = match verdict.decision {
            skyclimb_voiceid::Decision::Accept => Some(true),
            skyclimb_voiceid::Decision::Reject => Some(false),
            skyclimb_voiceid::Decision::Unsure => None,
        };
        timing::event(
            "voiceid",
            Instant::now(),
            json!({ "trusted": trust, "score": verdict.score, "other_audio": other_audio }),
        );
        trust
    }

    /// V-1c: why a clause without "Sky" in front may not change anything now, if it may not:
    /// "address" (Only act when addressed) or "audio" (Careful while audio plays, and another
    /// program is playing sound).
    fn need_address(&self) -> Option<&'static str> {
        if self.ui_set.approvals == skyclimb_ui::settings::Approvals::Bypass {
            // Bypass: the owner asked for no checks of any kind, the address word included.
            None
        } else if self.ui_set.address_word_only {
            Some("address")
        } else if self.ui_set.careful_with_media && self.other.playing() {
            Some("audio")
        } else {
            None
        }
    }

    /// A code may be said aloud: replies are on and no other program is playing sound.
    fn may_say_code(&self) -> bool {
        self.voice.replies_on() && !self.other.playing()
    }

    /// The code a spoken resume needs while stopped (made when first needed, kept until resumed).
    fn resume_code(&mut self) -> String {
        if self.resume_code.is_none() {
            self.resume_code = Some(self.new_code());
        }
        self.resume_code.clone().unwrap_or_default()
    }

    /// "Sleep after quiet": nothing heard for that many minutes, nothing running or waiting.
    fn quiet_too_long(&self, now: Instant) -> bool {
        let min = self.ui_set.auto_sleep_min;
        min > 0
            && now.saturating_duration_since(self.heard_at) >= Duration::from_secs(u64::from(min) * 60)
            && !self.busy()
            && self.approval.is_none()
            && self.stopped.is_none()
            && self.challenge.is_none()
            && !self.ui.typing
            && !self.voice.echo(now)
    }

    /// "Show the bar at start" was off: the first words, task or question shows it.
    fn reveal_bar(&mut self) {
        self.bar_waits = false;
    }

    /// "Read back what I said" (or eyes-free): the request, said back as it goes to Claude.
    fn read_back(&mut self, said: &str) {
        if self.ui_set.read_back || self.ui_set.eyes_free {
            let said = said.trim();
            if !said.is_empty() {
                self.voice.note(said);
            }
        }
    }

    fn busy(&self) -> bool {
        self.perceiving || self.clauses.iter().any(|c| c.sent.is_some() && !c.done)
    }

    /// A model task (not the perception read) is running.
    fn task_running(&self) -> bool {
        self.clauses.iter().any(|c| c.sent.is_some() && !c.done)
    }

    fn log_mem(&mut self, state: &str) {
        self.last_mem = Instant::now();
        if let Some(m) = crate::sys::mem_info() {
            timing::event(
                "mem",
                Instant::now(),
                json!({ "state": state, "private_mb": (m.private as f64 / 1_048_576.0 * 10.0).round() / 10.0, "working_set_mb": (m.working_set as f64 / 1_048_576.0 * 10.0).round() / 10.0, "peak_private_mb": (m.peak_private as f64 / 1_048_576.0 * 10.0).round() / 10.0 }),
            );
        }
    }

    fn flush_ui(&mut self) {
        let now = Instant::now();
        self.ui.busy = self.busy();
        self.ui.listen = self.listen;
        if let Some(p) = &self.popup {
            // What the settings window reads (it never waits on the core).
            let mut h = p.host.lock().unwrap_or_else(|e| e.into_inner());
            h.busy = self.ui.busy;
            h.mic_off = self.listen == Listen::MicOff;
            if h.mics.len() != self.mics.len() || h.mics.iter().zip(&self.mics).any(|(a, b)| a.id != b.id) {
                h.mics = self
                    .mics
                    .iter()
                    .map(|m| skyclimb_ui::MicInfo {
                        id: m.id.clone(),
                        name: m.name.clone(),
                        is_default: self.mics_default.as_deref() == Some(m.id.as_str()),
                        present: true,
                    })
                    .collect();
            }
        }
        self.ui.capturing = self.listening;
        self.ui.approval = self.approval.as_ref().map(|a| a.question.clone());
        self.ui.approval_key = self.approval.as_ref().map(|a| (a.id.clone(), a.nonce.clone()));
        self.ui.card = self.approval.as_ref().map(|a| Card {
            question: a.question.clone(),
            verb: a.verb.clone(),
            expires: a.expires,
            total: a.total,
            hint: if a.utt.is_some() {
                VoiceHint::Wait
            } else if a.said.is_some() && self.backend.as_ref().is_some_and(|b| b.segment().is_some()) {
                VoiceHint::Now
            } else if self.listen != Listen::Listening {
                VoiceHint::MicOff
            } else {
                VoiceHint::Repeat
            },
            more: 0,
            code: if a.voice_first { String::new() } else { spaced(&a.code) },
            voice_first: a.voice_first,
        });
        self.ui.resume_code = if self.stopped.is_some() {
            let c = self.resume_code();
            spaced(&c)
        } else {
            self.resume_code = None;
            String::new()
        };
        self.ui.queued = self.queue.len();
        self.ui.guide = self.guide;
        self.ui.strict = self.ui_set.approvals == skyclimb_ui::settings::Approvals::Strict;
        self.ui.bypass = self.ui_set.approvals == skyclimb_ui::settings::Approvals::Bypass;
        // The model this session runs (the menu offers the other one).
        if self.ui.claude_model.is_empty()
            && let BrainChoice::Claude(c) = &self.o.brain
        {
            self.ui.claude_model = c.model.clone();
        }
        self.ui.stopped = self.stopped;
        self.ui.mode_pending = self.mode_pending();
        self.ui.thinking_since = if self.ui.busy && self.step.is_empty() {
            self.thinking_since
        } else {
            None
        };
        self.ui.step = if self.ui.busy { self.step.clone() } else { String::new() };
        self.ui.error = self.error.clone();
        self.ui.voice_on = self.voice.replies_on();
        self.ui.cues_on = cues::is_on();
        self.ui.confirm_quit = self.confirm_quit.is_some();
        self.ui.hidden = self.bar_waits || self.hidden_until.is_some_and(|t| now < t);
        if self.notice_until.is_some_and(|t| now >= t) {
            self.notice_until = None;
            self.ui.notice.clear();
        }
        if !self.listening {
            self.ui.level = 0;
            self.ui.hearing = false;
        }
        self.ui.mic_name = self.capture.as_ref().map(|c| c.device.clone()).unwrap_or_default();
        self.ui.mics_gen = self.mics_gen;
        self.ui.mics = self.mic_rows();
        // The pill is always there for the mouse; "hide the bar" hides it for a while.
        self.ui.visible = true;
        if let Some(p) = &self.popup
            && self.ui_sent.as_ref() != Some(&self.ui)
        {
            // Only a change is sent: nothing is posted or painted while nothing changes.
            let s = self.ui.clone();
            self.ui_sent = Some(s.clone());
            p.update(move |u| {
                // The text box and the help panel's open state belong to the UI thread too.
                let typing = u.typing;
                let typed = std::mem::take(&mut u.typed);
                *u = s;
                u.typing = typing;
                u.typed = typed;
            });
        }
        if self.popup.is_none() || self.o.console_transcripts {
            if self.ui.status != self.ui_printed.status && !self.ui.status.is_empty() {
                eprintln!("[status]  {}", self.ui.status);
            }
            if !self.o.console_transcripts
                && timing::debug_transcripts()
                && self.ui.partial != self.ui_printed.partial
                && !self.ui.partial.is_empty()
            {
                eprintln!("[heard]   {}", self.ui.partial);
            }
        }
        self.ui_printed = self.ui.clone();
    }

    /// A short line on the pill for a few seconds.
    fn notice(&mut self, text: &str) {
        self.ui.notice = text.to_string();
        self.notice_until = Some(Instant::now() + Duration::from_secs(4));
        self.last_activity = Instant::now();
    }

    /// The microphone list rows: Default first, then each device, then a chosen one that is
    /// not connected.
    fn mic_rows(&self) -> Vec<MicRow> {
        let default_name = self
            .mics_default
            .as_ref()
            .and_then(|d| self.mics.iter().find(|m| &m.id == d))
            .map(|m| m.name.clone());
        let mut rows = vec![MicRow {
            label: match default_name {
                Some(n) => format!("Default ({n})"),
                None => "Default".into(),
            },
            present: true,
            chosen: self.mic == MicChoice::Default,
        }];
        for m in &self.mics {
            rows.push(MicRow {
                label: m.name.clone(),
                present: true,
                chosen: matches!(&self.mic, MicChoice::Device { id, .. } if *id == m.id),
            });
        }
        if let MicChoice::Device { id, name } = &self.mic
            && !self.mics.iter().any(|m| &m.id == id)
        {
            rows.push(MicRow {
                label: name.clone(),
                present: false,
                chosen: true,
            });
        }
        rows
    }

    fn should_exit(&self) -> bool {
        let Some(done) = self.input_done else { return false };
        if matches!(self.o.input, Input::Mic | Input::Feed) {
            return false;
        }
        let idle = !self.busy() && !self.gate.has_held() && self.queue.is_empty() && self.pointing.is_none() && self.finalizing.is_none();
        (idle && done.elapsed() > Duration::from_millis(1500)) || done.elapsed() > Duration::from_secs(90)
    }

    /// WAV and text input start once Claude Code has answered the priming turn, so measured
    /// turns are warm ones.
    fn maybe_start_input(&mut self) {
        if self.input_started || !self.primed {
            return;
        }
        match self.o.input.clone() {
            Input::Mic => {
                self.input_started = true;
                if self.backend.is_some() {
                    self.set_status("Ready");
                }
            }
            Input::Feed => {
                let Some(b) = self.backend.as_mut() else { return };
                self.input_started = true;
                if let Err(e) = b.start() {
                    self.set_status(&e);
                    return;
                }
                self.listening = true;
                timing::event("listen_start", Instant::now(), json!({ "source": "feed" }));
                self.set_status("Ready");
            }
            Input::Wav(_) | Input::Audio(_) => {
                let Some(b) = self.backend.as_mut() else { return };
                self.input_started = true;
                if let Err(e) = b.start() {
                    self.set_status(&e);
                    return;
                }
                self.listening = true;
                timing::event("listen_start", Instant::now(), json!({ "source": "wav" }));
                self.perceive();
                let tx = self.tx.clone();
                let input = self.o.input.clone();
                let _ = std::thread::Builder::new().name("wav".into()).spawn(move || match input {
                    Input::Wav(path) => play_wav(&path, &tx),
                    Input::Audio(a) => play_samples(&a, &tx),
                    _ => {}
                });
            }
            Input::Text => {
                self.input_started = true;
                self.set_status("Ready: type an instruction per line");
                let tx = self.tx.clone();
                let _ = std::thread::Builder::new().name("stdin".into()).spawn(move || {
                    let stdin = std::io::stdin();
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match std::io::BufRead::read_line(&mut stdin.lock(), &mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let t = line.trim();
                                if !t.is_empty() && tx.send(Ev::Line(t.to_string(), Instant::now())).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    let _ = tx.send(Ev::InputDone);
                });
            }
        }
    }

    fn handle(&mut self, ev: Ev) {
        self.handle_one(ev);
        // While an approval waits, the question is the only thing said.
        self.voice.exclusive(self.approval.is_some());
        self.sync_blocked();
    }

    /// R5-6: the command executor's barrier, the same one the model dispatch uses.
    fn sync_blocked(&mut self) {
        self.commands.blocked = self.stopped.is_some() || self.mode_pending();
    }

    fn handle_one(&mut self, ev: Ev) {
        match ev {
            Ev::Audio(samples, at) => self.on_audio(samples, at),
            Ev::Toggle => self.toggle(),
            Ev::Cancel => {
                timing::event("cancel_key", Instant::now(), json!({}));
                self.n.stops += 1;
                self.cancel("Cancelled");
            }
            Ev::Line(text, at) => self.on_line(&text, at),
            Ev::Typed(text, at, bound) => {
                // R3-11: a typed answer counts only for the question shown when typing began.
                self.typed_for = Some(bound);
                self.on_line(&text, at);
                self.typed_for = None;
            }
            Ev::InputDone => {
                let heard = self.backend.as_mut().map(|b| b.stop()).unwrap_or_default();
                for h in heard {
                    self.on_heard(h);
                }
                self.release_all(Instant::now());
                if self.listening && !matches!(self.o.input, Input::Mic) {
                    self.listening = false;
                    timing::event("listen_stop", Instant::now(), json!({}));
                }
                self.input_done = Some(Instant::now());
            }
            Ev::Brain(e, at) => self.on_brain(e, at),
            Ev::Side(n, e, at) => self.on_side(n, e, at),
            Ev::Backend(m) => {
                let heard = self.backend.as_mut().map(|b| b.on_message(m)).unwrap_or_default();
                for h in heard {
                    self.on_heard(h);
                }
            }
            Ev::Control { id, msg, reply, sent, at } => self.on_control(id, &msg, reply, sent, at),
            Ev::Speech(e) => {
                match &e {
                    skyclimb_speak::Event::Failed { error, .. } => {
                        timing::event("speech_failed", Instant::now(), json!({ "detail": error }))
                    }
                    skyclimb_speak::Event::Started { id, backend, cached, .. } => {
                        timing::event("speech_started", Instant::now(), json!({ "backend": backend, "cached": cached }));
                        if self.o.report {
                            crate::speech::STARTED
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push(backend.to_string());
                        }
                        self.log_mem("speaking");
                        // A part of a spoken answer: its numbered mark takes the accent now.
                        if let Some(Spoken::Light(n)) = self.spoken.get(id).copied() {
                            self.control.send(format!("light {n}"));
                        }
                    }
                    _ => {}
                }
                // A spoken answer counts only once this exact question was said to the end. Cut off or
                // failed, the question is left to the pop-up's buttons and the approval keys.
                let mut cut_off = false;
                if let Some(a) = self.approval.as_mut() {
                    match question_spoken(a.utt, &e) {
                        Some(Some(at)) => {
                            a.utt = None;
                            a.said = Some(at);
                            timing::event("approval_said", at, json!({ "id": a.id }));
                        }
                        Some(None) => {
                            a.utt = None;
                            cut_off = true;
                            timing::event("approval_not_said", Instant::now(), json!({ "id": a.id }));
                        }
                        None => {}
                    }
                }
                if cut_off {
                    self.set_status(NOT_SAID);
                }
                if let skyclimb_speak::Event::Finished { id, .. }
                | skyclimb_speak::Event::Stopped { id, .. }
                | skyclimb_speak::Event::Failed { id, .. } = &e
                    && self.spoken.remove(id).is_some()
                    && self.spoken.is_empty()
                {
                    // The engine fades explain marks after this; guide events wait for nothing.
                    timing::event("spoke_end", Instant::now(), json!({}));
                    self.control.send("guide spoke-end");
                }
                self.voice.on_event(&e);
            }
            Ev::Guide(v, at) => self.on_guide(v, at),
            Ev::GuideTick => {}
            Ev::AppIndex(names) => {
                timing::event("app_index", Instant::now(), json!({ "names": names.len() }));
                if self.o.persist && self.popup.is_some() {
                    let removed = self.ui_set.words_removed.clone();
                    let found: Vec<skyclimb_vocab::Found> = names
                        .iter()
                        .filter_map(|n| skyclimb_vocab::seed::shortcut_app_name(n))
                        .map(|name| skyclimb_vocab::Found {
                            name,
                            kind: skyclimb_vocab::Kind::App,
                        })
                        .collect();
                    if seed_words(&mut self.ui_set.words, &removed, &found) > 0 {
                        self.save_words();
                    }
                }
                self.side.apps = crate::pool::app_words(&names);
                self.commands.set_index(names);
            }
            Ev::Approve { yes, id, nonce } => {
                let shown = Some((id.clone(), nonce));
                if self.approval.as_ref().is_some_and(|a| answer_bound(Some(&shown), &a.id, &a.nonce)) {
                    self.answer_approval(yes, "popup");
                } else {
                    timing::event("approval_click_stale", Instant::now(), json!({ "id": id }));
                    self.set_status("That click was for an earlier question: nothing was answered");
                }
            }
            Ev::ApproveAny(yes) => self.answer_approval(yes, "popup"),
            Ev::Listen(cmd) => match cmd {
                ListenCmd::Sleep => self.sleep(Listen::Asleep),
                ListenCmd::MicOff => self.sleep(Listen::MicOff),
                ListenCmd::Wake => self.wake(),
            },
            Ev::Resume(g) => {
                // The pop-up's Resume: only for the stop it showed, and only once the engine named it.
                if g > 0 && self.stopped == Some(g) {
                    timing::event("resume_click", Instant::now(), json!({ "generation": g }));
                    self.resume_engine();
                    self.set_status("Resuming");
                } else {
                    timing::event("resume_click_stale", Instant::now(), json!({ "generation": g }));
                }
            }
            Ev::Mode(guide) => self.mode_request(guide),
            Ev::MicRefresh => self.refresh_mics(),
            Ev::MicPick { generation, index } => {
                if generation != self.mics_gen {
                    timing::event("mic_pick_stale", Instant::now(), json!({}));
                    return;
                }
                self.pick_mic(index);
            }
            Ev::MicLost(generation, why) => self.on_mic_lost(generation, why),
            Ev::Voice(on) => self.set_voice(on),
            Ev::Cues(on) => self.set_cues(on),
            Ev::Hide(on) => {
                self.bar_waits = false;
                self.hidden_until = on.then(|| Instant::now() + Duration::from_secs(3600));
            }
            Ev::Help(on) => self.ui.help = on,
            Ev::Settings(s, fields) => self.on_settings(*s, &fields),
            Ev::HostAction(a) => self.on_host_action(a),
            Ev::Spotter(n, r) => self.on_spotter(n, r),
            Ev::EnrolReady(n, r) => self.on_enrol_ready(n, r),
            Ev::Dismiss => self.error = None,
            Ev::Stricter => self.stricter(),
            Ev::UseModel(m) => self.do_ctl(Ctl::UseModel(m)),
            Ev::Quit => {}
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if self.side.engine_check.is_some_and(|t| now >= t) {
            self.side.engine_check = None;
            self.control.send("status");
        }
        self.pool_tick(now);
        if self.last_mem.elapsed() > Duration::from_secs(10) {
            let state = if !self.voice.echo(now) && self.listening {
                "listening"
            } else if self.voice.echo(now) {
                "speaking"
            } else if self.backend.is_none() {
                "unloaded"
            } else {
                "idle"
            };
            self.log_mem(state);
        }
        self.poll_pending(now);
        self.housekeeping(now);
        if self.primed
            && self.listening
            && let Some(line) = self.first_run_note.take()
        {
            self.set_status(line);
        }
        if !self.listening {
            self.maybe_unload();
            return;
        }
        if let Some(b) = self.backend.as_ref() {
            let (silence, speaking) = (b.silence_ms(), b.speaking());
            let r = self.gate.tick(silence, speaking, now);
            for x in r {
                self.release(x);
            }
            if !speaking {
                let e = self.commands.silence(silence, now);
                self.sync_hold();
                if let Some(e) = e {
                    self.on_early(e);
                }
            }
        }
    }

    /// Retries of unstable clause ends and pointing answers that never came.
    fn poll_pending(&mut self, now: Instant) {
        if self.finalizing.is_some()
            && let Some(d) = self.commands.poll(now)
            && let Some(f) = self.finalizing.take()
        {
            self.apply_decision(d, f.text, f.cut, f.speech_end, f.stable_ms, f.rec);
        }
        if let Some(p) = &self.pointing
            && now >= p.deadline
            && let Some(p) = self.pointing.take()
        {
            timing::event("point_timeout", now, json!({}));
            self.release_now(p.released, None);
        }
    }

    /// The wake phrase setting changed (or was read at start).
    fn set_wake(&mut self, s: &skyclimb_ui::Settings) {
        let dir = skyclimb_wake::model::GIGASPEECH_3M.dir();
        let want = s.listen_mode == skyclimb_ui::settings::ListenMode::Wake;
        let installed = skyclimb_wake::model::GIGASPEECH_3M.is_installed(&dir);
        if want && !installed {
            self.set_status("The wake phrase model is not installed: run skyclimb-wake download-model");
        }
        let on = want && installed;
        let changed = on != self.wake.on || s.wake_phrase != self.wake.phrase || s.wake_sensitivity != self.wake.sensitivity;
        self.wake.on = on;
        self.wake.phrase = s.wake_phrase.clone();
        self.wake.sensitivity = s.wake_sensitivity;
        if !changed {
            return;
        }
        // One phrase at a time; a new phrase or sensitivity needs a new spotter.
        self.wake.spotter = None;
        self.wake.loads += 1;
        self.wake.loading = false;
        if self.listen == Listen::Asleep && !self.listening {
            if on {
                self.listen_for_wake();
            } else {
                // Asleep without a wake phrase: nothing is captured.
                self.capture = None;
            }
        }
    }

    /// Asleep with the wake phrase on: the microphone stays open for the spotter only, and the
    /// recogniser is unloaded.
    /// Recorded input (a WAV file, the e2e check) already delivers audio: no microphone is opened
    /// for it.
    fn listen_for_wake(&mut self) {
        let recorded = !matches!(self.o.input, Input::Mic);
        if self.capture.is_none() && !recorded {
            self.mic_gen += 1;
            match crate::audio::start(self.tx.clone(), &self.mic, self.mic_gen) {
                Ok(cap) => self.capture = Some(cap),
                Err(e) => {
                    self.set_status(&format!("The microphone did not open for the wake phrase: {e}"));
                    return;
                }
            }
        }
        if matches!(self.o.stt, SttChoice::Local { .. }) && self.backend.is_some() && !self.gate.has_held() {
            self.backend = None;
            timing::event("model_unloaded", Instant::now(), json!({ "why": "asleep" }));
        }
        self.wake.ring.clear();
        self.wake.fed = 0;
        match self.wake.spotter.as_mut() {
            Some(sp) => sp.reset(),
            None if !self.wake.loading => {
                // Loading takes 0.6 to 1.4 s of CPU: a worker thread, handed back as an event.
                self.wake.loading = true;
                self.wake.loads += 1;
                let n = self.wake.loads;
                let tx = self.tx.clone();
                let phrase = self.wake.phrase.clone();
                let sens = self.wake.sensitivity;
                let _ = std::thread::Builder::new().name("wake-load".into()).spawn(move || {
                    let cfg = skyclimb_wake::Config::default()
                        .with_phrases([phrase.as_str()])
                        .with_sensitivity(sens);
                    let r = skyclimb_wake::Spotter::new(&skyclimb_wake::model::GIGASPEECH_3M.dir(), cfg)
                        .map(Box::new)
                        .map_err(|e| e.to_string());
                    let _ = tx.send(Ev::Spotter(n, r));
                });
            }
            None => {}
        }
        self.trim_ws();
    }

    fn on_spotter(&mut self, n: u64, r: Result<Box<skyclimb_wake::Spotter>, String>) {
        if n != self.wake.loads {
            return;
        }
        self.wake.loading = false;
        match r {
            Ok(mut sp) if self.wake.on && self.listen == Listen::Asleep && !self.listening => {
                // The spotter's clock starts here, and so does the ring buffer's count.
                sp.reset();
                self.wake.ring.clear();
                self.wake.fed = 0;
                self.wake.spotter = Some(sp);
                self.log_mem("wake_loaded");
            }
            Ok(_) => {}
            Err(e) => self.set_status(&format!("The wake phrase did not load: {e}")),
        }
    }

    /// Audio while Asleep: only the spotter sees it (nothing is transcribed, stored or sent).
    fn on_asleep_audio(&mut self, samples: Vec<f32>) {
        const RING: usize = 3 * 16_000;
        let Some(sp) = self.wake.spotter.as_mut() else { return };
        let hit = sp.accept(&samples);
        self.wake.fed += samples.len() as u64;
        self.wake.ring.extend(samples);
        while self.wake.ring.len() > RING {
            self.wake.ring.pop_front();
        }
        let Some(d) = hit else { return };
        // The audio from the phrase on goes to the recogniser, so "okay sky, open Excel" said in
        // one breath stays whole.
        let ring_start = self.wake.fed - self.wake.ring.len() as u64;
        let from = (d.start_ms * 16).max(ring_start) - ring_start;
        let audio: Vec<f32> = self.wake.ring.iter().skip(from as usize).copied().collect();
        timing::event("wake_phrase", Instant::now(), json!({ "t_ms": d.t_ms, "start_ms": d.start_ms }));
        self.wake.strip = Some(d.phrase.clone());
        self.wake.ring.clear();
        self.wake();
        if self.listening {
            self.on_audio(audio, Instant::now());
        }
        // The recogniser is loaded again: the spotter's memory goes back.
        self.wake.spotter = None;
        self.trim_ws();
    }

    /// Drops a local model that has not been listening for `unload_after`.
    fn maybe_unload(&mut self) {
        let Some(after) = self.o.unload_after else { return };
        if !matches!(self.o.input, Input::Mic) || !matches!(self.o.stt, SttChoice::Local { .. }) {
            return;
        }
        if self.backend.is_some() && self.idle_since.elapsed() >= after && !self.gate.has_held() {
            self.backend = None;
            timing::event(
                "model_unloaded",
                Instant::now(),
                json!({ "idle_ms": self.idle_since.elapsed().as_millis() as u64 }),
            );
            self.log_mem("unloaded");
        }
    }

    /// Loads the model again after an idle unload. Microphone audio queues meanwhile.
    fn reload_backend(&mut self) {
        let t = Instant::now();
        self.set_status("Loading the speech model");
        self.flush_ui();
        match make_backend(&self.o.stt, self.tx.clone()) {
            Ok(b) => {
                timing::event(
                    "model_reloaded",
                    Instant::now(),
                    json!({ "load_ms": ms_between(t, Instant::now()) }),
                );
                self.backend = Some(b);
                self.trim_ws();
            }
            Err(e) => self.set_status(&format!("Speech backend failed: {e}")),
        }
    }

    /// The listening hotkey: listening goes to sleep, asleep or mic off starts listening.
    fn toggle(&mut self) {
        if self.listen == Listen::Listening {
            self.sleep(Listen::Asleep);
        } else {
            self.wake();
        }
    }

    /// Asleep or mic off. Without a wake phrase both close the microphone; a click, the hotkey or
    /// the menu wakes it.
    fn sleep(&mut self, to: Listen) {
        let was = self.listen;
        if let Some(v) = self.voiceid.as_mut() {
            v.unload();
            v.reset();
        }
        self.listen = to;
        self.mic_retry = None;
        self.mic_recheck = None;
        self.close_input();
        if to == Listen::Asleep && self.wake.on {
            self.listen_for_wake();
        } else {
            self.wake.spotter = None;
        }
        if was != to {
            timing::event("listen_state", Instant::now(), json!({ "state": format!("{to:?}") }));
        }
        self.set_status(if to == Listen::MicOff { "Microphone off" } else { "Asleep" });
        if self
            .error
            .as_ref()
            .is_some_and(|e| matches!(e.kind, ErrKind::MicLost | ErrKind::MicUnavailable))
        {
            self.error = None;
        }
    }

    /// Stops taking audio: what was heard so far is settled first.
    fn close_input(&mut self) {
        if !self.listening {
            self.capture = None;
            return;
        }
        self.idle_since = Instant::now();
        self.capture = None;
        self.listening = false;
        let heard = self.backend.as_mut().map(|b| b.stop()).unwrap_or_default();
        for h in heard {
            self.on_heard(h);
        }
        self.release_all(Instant::now());
        self.ui.partial.clear();
        timing::event("listen_stop", Instant::now(), json!({}));
    }

    /// Start listening (from asleep or mic off, or at launch).
    fn wake(&mut self) {
        self.listen = Listen::Listening;
        self.heard_at = Instant::now();
        timing::event("listen_state", Instant::now(), json!({ "state": "Listening" }));
        if self.listening {
            return;
        }
        if !matches!(self.o.input, Input::Mic) {
            // Recorded input: the recogniser goes on with the audio that comes next (loaded again
            // first when the wake phrase unloaded it).
            if self.backend.is_none() && self.wake.on && self.input_started {
                self.reload_backend();
            }
            if let Some(b) = self.backend.as_mut()
                && self.input_started
                && b.start().is_ok()
            {
                self.listening = true;
            }
            return;
        }
        if self.backend.is_none() && (self.o.unload_after.is_some() || self.wake.on) && self.input_started {
            self.reload_backend();
        }
        let Some(b) = self.backend.as_mut() else {
            self.set_status("Speech model is not loaded yet");
            return;
        };
        if let Err(e) = b.start() {
            self.set_status(&e);
            return;
        }
        self.open_mic();
    }

    /// Opens the chosen microphone (or the default) and starts taking audio.
    fn open_mic(&mut self) {
        self.log_xruns();
        self.mic_gen += 1;
        self.capture = None;
        self.xruns_logged = 0;
        match crate::audio::start(self.tx.clone(), &self.mic, self.mic_gen) {
            Ok(cap) => {
                timing::event(
                    "listen_start",
                    Instant::now(),
                    json!({ "source": "mic", "device_rate": cap.native_rate, "channels": cap.channels, "fallback": cap.fallback }),
                );
                if cap.fallback {
                    let wanted = match &self.mic {
                        MicChoice::Device { name, .. } => name.clone(),
                        MicChoice::Default => String::new(),
                    };
                    self.set_status(&format!("{wanted} is not connected. Using {}", cap.device));
                    self.voice.note("Your microphone is not connected. I am using the default one.");
                    self.mic_recheck = Some(Instant::now() + Duration::from_secs(3));
                } else {
                    self.set_status(&format!("Listening on {}", cap.device));
                    self.mic_recheck = None;
                }
                if self
                    .error
                    .as_ref()
                    .is_some_and(|e| matches!(e.kind, ErrKind::MicLost | ErrKind::MicUnavailable))
                {
                    self.error = None;
                }
                self.capture = Some(cap);
                self.listening = true;
                self.last_audio = Some(Instant::now());
                self.mic_retry = None;
                self.utt_start = None;
                self.first_words_logged = false;
                self.perceive();
            }
            Err(e) => {
                timing::event("mic_failed", Instant::now(), json!({ "detail": e }));
                if let Some(b) = self.backend.as_mut() {
                    let _ = b.stop();
                }
                self.listening = false;
                self.error = Some(UiError {
                    kind: ErrKind::MicUnavailable,
                    text: "No microphone found. Plug one in or pick one from the list".into(),
                });
                self.mic_retry = Some(Instant::now() + Duration::from_secs(3));
            }
        }
    }

    /// The microphone stream ended (unplugged, Windows' default changed) or stopped sending.
    fn on_mic_lost(&mut self, generation: u64, why: MicLost) {
        if generation != self.mic_gen || self.capture.is_none() || why == MicLost::Other {
            return;
        }
        let name = self.capture.as_ref().map(|c| c.device.clone()).unwrap_or_default();
        let now = Instant::now();
        let step = self.mic_recovery.on_lost(why, now);
        timing::event("mic_lost", now, json!({ "why": format!("{why:?}"), "step": format!("{step:?}") }));
        self.log_xruns();
        self.close_input();
        self.refresh_mics();
        if self.listen != Listen::Listening {
            return;
        }
        if let Some(b) = self.backend.as_mut()
            && b.start().is_err()
        {
            return;
        }
        match step {
            crate::audio::MicStep::Reopen(pause) => {
                // A short pause lets the driver settle; the session, engine and recogniser stay.
                std::thread::sleep(pause.min(Duration::from_millis(800)));
                self.open_mic();
            }
            crate::audio::MicStep::UseDefault => {
                self.mic_gen += 1;
                match crate::audio::start_default(self.tx.clone(), self.mic_gen) {
                    Ok(cap) => {
                        self.xruns_logged = 0;
                        self.set_status(&format!("{name} kept failing. Using {}", cap.device));
                        self.capture = Some(cap);
                        self.listening = true;
                        self.last_audio = Some(Instant::now());
                        self.mic_recheck = Some(Instant::now() + Duration::from_secs(10));
                    }
                    Err(_) => self.open_mic(),
                }
                return;
            }
            crate::audio::MicStep::GiveUp => {
                timing::event("mic_gave_up", now, json!({}));
                if let Some(b) = self.backend.as_mut() {
                    let _ = b.stop();
                }
                self.listening = false;
                self.error = Some(UiError {
                    kind: ErrKind::MicLost,
                    text: "The microphone keeps failing. Say \"mic on\" or press the mic to try again".into(),
                });
                self.mic_retry = Some(now + Duration::from_secs(30));
                return;
            }
        }
        if why == MicLost::Gone && self.listening {
            let now_on = self.capture.as_ref().map(|c| c.device.clone()).unwrap_or_default();
            self.set_status(&format!("{name} disconnected. Using {now_on}"));
        } else if why == MicLost::Gone {
            self.error = Some(UiError {
                kind: ErrKind::MicLost,
                text: format!("{name} disconnected"),
            });
        }
    }

    /// Writes how many overruns the driver reported since the last note (audio dropped there,
    /// which costs words). Counts only.
    fn log_xruns(&mut self) {
        let Some(c) = self.capture.as_ref() else { return };
        let n = c.xruns.load(std::sync::atomic::Ordering::Relaxed);
        if n > self.xruns_logged {
            timing::event("mic_xruns", Instant::now(), json!({ "total": n, "new": n - self.xruns_logged }));
            self.n.xruns += n - self.xruns_logged;
            self.xruns_logged = n;
        }
    }

    /// Reads the device list again (names only; nothing is opened).
    fn refresh_mics(&mut self) {
        let (list, default) = crate::audio::list();
        if list != self.mics || default != self.mics_default {
            self.mics = list;
            self.mics_default = default;
            self.mics_gen += 1;
        }
    }

    /// A row of the microphone list: 0 is the default, then the devices as listed.
    fn pick_mic(&mut self, index: usize) {
        let choice = if index == 0 {
            MicChoice::Default
        } else if let Some(m) = self.mics.get(index - 1) {
            MicChoice::Device {
                id: m.id.clone(),
                name: m.name.clone(),
            }
        } else {
            return;
        };
        self.use_mic(choice);
    }

    fn use_mic(&mut self, choice: MicChoice) {
        let label = match &choice {
            MicChoice::Default => "the default microphone".to_string(),
            MicChoice::Device { name, .. } => name.clone(),
        };
        timing::event("mic_choice", Instant::now(), json!({ "default": choice == MicChoice::Default }));
        self.mic = choice.clone();
        if self.o.persist && self.o.mic.is_none() {
            self.settings.mic = choice;
            settings::save(&self.settings);
        }
        if self.listen == Listen::Listening && matches!(self.o.input, Input::Mic) {
            self.close_input();
            if self.backend.as_mut().is_some_and(|b| b.start().is_ok()) {
                self.open_mic();
            }
        }
        if self.error.is_none() {
            self.set_status(&format!("Using {label}"));
        }
    }

    /// A change saved in the settings window. What the running pop-up can take now applies
    /// now; the rest waits for a restart (the window says which). Approvals go to the engine
    /// only when they get stricter: loosening needs the confirm code and a new session.
    fn on_settings(&mut self, s: skyclimb_ui::Settings, fields: &[skyclimb_ui::Field]) {
        use skyclimb_ui::Field as F;
        timing::event(
            "settings_changed",
            Instant::now(),
            json!({ "fields": fields.iter().map(|f| f.key()).collect::<Vec<_>>() }),
        );
        self.ui_set = s.clone();
        for f in fields {
            match f {
                F::Replies => match s.replies {
                    skyclimb_ui::settings::Replies::Off => self.set_voice(false),
                    skyclimb_ui::settings::Replies::Brief => {
                        self.voice.set_verbosity(Verbosity::Brief);
                        self.set_voice(true);
                    }
                    skyclimb_ui::settings::Replies::Full => {
                        self.voice.set_verbosity(Verbosity::Full);
                        self.set_voice(true);
                    }
                },
                F::Voice | F::SpeechRate => self.voice.set_choice(crate::speech::VoiceChoice {
                    voice: s.voice.clone(),
                    rate: s.speech_rate,
                }),
                F::Sounds => self.set_cues(s.sounds),
                F::SoundVolume => cues::set_volume(s.sound_volume),
                F::Mic => self.use_mic(match &s.mic {
                    skyclimb_ui::settings::MicChoice::Default => MicChoice::Default,
                    skyclimb_ui::settings::MicChoice::Device { id, name } => MicChoice::Device {
                        id: id.clone(),
                        name: name.clone(),
                    },
                }),
                F::Approvals => {
                    // A real click in our settings window: sent on the paired pipe, applied at once.
                    if !matches!(self.o.control, ControlChoice::None) {
                        self.control.send(format!("approvals {}", s.approvals.as_str()));
                    }
                    self.ui.bypass = s.approvals == skyclimb_ui::settings::Approvals::Bypass;
                }
                F::ListenMode | F::WakePhrase | F::WakeSensitivity => self.set_wake(&s),
                F::Words => self.words = skyclimb_vocab::Lexicon::new(&vocab_words(&s.words)),
                // The pop-up's own: applied at once.
                F::Perceive => self.o.perceive = s.perceive,
                F::UnloadAfter => {
                    self.o.unload_after = (s.unload_after_secs > 0).then(|| Duration::from_secs(s.unload_after_secs as u64));
                }
                // Engine toggles apply to the running engine at once.
                F::Drag | F::Images | F::PasteTyping | F::Notes | F::QueueFile | F::AuditNames => {
                    let (name, on) = match f {
                        F::Drag => ("drag", s.drag),
                        F::Images => ("images", s.images),
                        F::PasteTyping => ("paste_typing", s.paste_typing),
                        F::Notes => ("notes", s.notes),
                        F::QueueFile => ("queue_file", s.queue_file),
                        _ => ("audit_names", s.audit_names),
                    };
                    if !matches!(self.o.control, ControlChoice::None) {
                        self.control.send(format!("option {name} {}", if on { "on" } else { "off" }));
                    }
                }
                F::RecogniseVoice => {
                    // Opened again on next need (a new profile), or dropped when turned off.
                    self.voiceid = None;
                    self.voiceid_tried = false;
                }
                F::StartWithWindows if self.o.persist => match crate::startup::set_start_with_windows(s.start_with_windows) {
                    Ok(()) => self.set_status(if s.start_with_windows {
                        "skyclimb starts when you sign in"
                    } else {
                        "skyclimb no longer starts at sign-in"
                    }),
                    Err(e) => self.set_status(&e),
                },
                F::HotkeysOn | F::HotkeyTalk | F::HotkeyType | F::HotkeyStop => {
                    let on = s.hotkeys_on;
                    let key = |k: &str| if on && k != "none" { k.to_string() } else { String::new() };
                    self.o.keys = [key(&s.hotkey_talk), key(&s.hotkey_type), key(&s.hotkey_stop)];
                    self.ui.hint = self.o.keys[0].clone();
                    self.ui.type_key = self.o.keys[1].clone();
                    self.ui.stop_key = self.o.keys[2].clone();
                }
                _ => {}
            }
        }
    }

    fn on_host_action(&mut self, a: skyclimb_ui::HostAction) {
        use skyclimb_ui::HostAction as A;
        match a {
            A::PreviewVoice { voice, rate } => {
                self.voice.set_choice(crate::speech::VoiceChoice { voice, rate });
                self.voice.note("This is how replies will sound.");
            }
            A::WhatCanISay => self.do_ctl(Ctl::Help),
            A::RestartSession => {
                self.restart_now();
            }
            // Opening Windows' sound settings or Explorer is left to the user: the pop-up starts
            // no other program on its own.
            A::OpenSoundSettings => self.set_status("Open Windows Settings, System, Sound"),
            A::Reveal(p) => self.set_status(&format!("It is in {}", p.display())),
            A::PreviewModel(id) => {
                // A gallery row names a model: preview its default voice.
                let voice = if id.starts_with(crate::host::NEURAL_PREFIX) || !crate::gallery::is_installed(&voice_root(), &id) {
                    id
                } else {
                    match skyclimb_speak::neural::manifest::Manifest::read(&voice_root().join(&id)) {
                        Ok(m) => match m.voice(None) {
                            Ok(v) => format!("{}{id}/{}", crate::host::NEURAL_PREFIX, v.id),
                            Err(_) => return,
                        },
                        Err(_) => return,
                    }
                };
                self.preview_model(&voice)
            }
            A::InstallVoice(id) => self.install_voice(id),
            A::CancelInstall(id) => {
                if let Some(c) = self.host_state(|s| s.cancels.get(&id).cloned()).flatten() {
                    c.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            A::RemoveVoice(id) => self.remove_voice(&id),
            A::EnrolStart => self.enrol_start(),
            A::EnrolCancel => {
                self.enrol_gen += 1;
                self.enrolment = None;
                self.enrol_check = None;
                self.host_update(|s| {
                    s.enrol.phase = skyclimb_ui::host::EnrolPhase::Idle;
                    s.enrol.result = Some("Stopped. Nothing more was recorded.".into());
                });
            }
            A::EnrolDelete => self.enrol_delete(),
        }
    }

    /// Reads the state shared with the settings window (None without a pop-up).
    fn host_state<R>(&self, f: impl FnOnce(&mut crate::host::HostState) -> R) -> Option<R> {
        self.popup
            .as_ref()
            .map(|p| f(&mut p.host.lock().unwrap_or_else(|e| e.into_inner())))
    }

    /// Changes the state shared with the settings window and tells the window to read it again.
    fn host_update(&self, f: impl FnOnce(&mut crate::host::HostState)) {
        if self.host_state(f).is_some()
            && let Some(h) = self.popup.as_ref().and_then(|p| p.settings_window())
        {
            h.host_changed();
        }
    }

    /// Install pressed in the gallery (a real click): download, check and install on a worker
    /// thread. Progress goes straight to the window.
    fn install_voice(&mut self, id: String) {
        let Some(fam) = crate::gallery::family(&id) else { return };
        let Some(p) = self.popup.as_ref() else { return };
        let shared = p.host.clone();
        let handle = p.settings_window();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            if s.cancels.contains_key(&id) {
                return;
            }
            s.cancels.insert(id.clone(), cancel.clone());
            s.installs.insert(
                id.clone(),
                skyclimb_ui::GalleryState::Installing {
                    frac: 0.0,
                    line: "Starting".into(),
                },
            );
        }
        if let Some(h) = &handle {
            h.host_changed();
        }
        timing::event(
            "voice_install",
            Instant::now(),
            json!({ "model": id, "mb": fam.download_bytes() / 1_000_000 }),
        );
        let _ = std::thread::Builder::new().name("voice-install".into()).spawn(move || {
            let t0 = Instant::now();
            let mut last: Option<Instant> = None;
            let set = |st: skyclimb_ui::GalleryState| {
                shared.lock().unwrap_or_else(|e| e.into_inner()).installs.insert(fam.id.clone(), st);
                if let Some(h) = &handle {
                    h.host_changed();
                }
            };
            let r = crate::gallery::install(&fam, &voice_root(), &cancel, &mut |frac, line| {
                if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(200)) || frac >= 1.0 {
                    last = Some(Instant::now());
                    set(skyclimb_ui::GalleryState::Installing { frac, line });
                }
            });
            {
                let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                s.cancels.remove(&fam.id);
                match &r {
                    Err(crate::gallery::Stop::Failed(m)) => {
                        s.installs.insert(fam.id.clone(), skyclimb_ui::GalleryState::Failed(m.clone()));
                    }
                    _ => {
                        s.installs.remove(&fam.id);
                    }
                }
                s.voices = None;
            }
            if let Some(h) = &handle {
                h.host_changed();
            }
            let outcome = match &r {
                Ok(_) => "installed",
                Err(crate::gallery::Stop::Cancelled) => "cancelled",
                Err(crate::gallery::Stop::Failed(_)) => "failed",
            };
            timing::event(
                "voice_install_end",
                Instant::now(),
                json!({ "model": fam.id, "result": outcome, "secs": t0.elapsed().as_secs() }),
            );
        });
    }

    /// Remove pressed in the gallery: the reply voice goes back to Windows' first if it used this
    /// model, then the folder is deleted.
    fn remove_voice(&mut self, id: &str) {
        if self.host_state(|s| s.cancels.contains_key(id)).unwrap_or(false) {
            return;
        }
        let prefix = format!("{}{id}/", crate::host::NEURAL_PREFIX);
        if self.ui_set.voice.as_deref().is_some_and(|v| v.starts_with(&prefix)) {
            self.ui_set.voice = None;
            self.voice.set_choice(crate::speech::VoiceChoice {
                voice: None,
                rate: self.ui_set.speech_rate,
            });
            if self.o.persist {
                let _ = self.ui_set.save(&skyclimb_ui::settings::default_path());
            }
            if let Some(h) = self.popup.as_ref().and_then(|p| p.settings_window()) {
                h.settings_changed(self.ui_set.clone());
            }
        }
        self.voice.stop();
        let r = crate::gallery::remove(&voice_root(), id);
        timing::event("voice_remove", Instant::now(), json!({ "model": id, "ok": r.is_ok() }));
        let id = id.to_string();
        self.host_update(|s| {
            s.voices = None;
            match &r {
                Ok(()) => {
                    s.installs.remove(&id);
                }
                Err(e) => {
                    s.installs.insert(id.clone(), skyclimb_ui::GalleryState::Failed(e.clone()));
                }
            }
        });
        match r {
            Ok(()) => self.set_status("Voice removed"),
            Err(e) => self.set_status(&e),
        }
    }

    /// "Learn my voice" pressed (a real click): gets the voice model ready on a worker thread,
    /// then records the five phrases from the microphone in use.
    fn enrol_start(&mut self) {
        if !self.ui.capturing {
            self.host_update(|s| {
                s.enrol.phase = skyclimb_ui::host::EnrolPhase::Idle;
                s.enrol.result = Some(
                    "Turn the microphone on first (say \u{201c}mic on\u{201d} or press the mic on the bar), then press Learn my voice."
                        .into(),
                );
            });
            return;
        }
        self.enrol_gen += 1;
        self.enrolment = None;
        self.enrol_check = None;
        let n = self.enrol_gen;
        let m = skyclimb_voiceid::model::DEFAULT;
        let msg = if m.is_installed(&m.dir()) {
            "Loading the voice model.".to_string()
        } else {
            "Downloading the voice model (28 MB from the official sherpa-onnx release, checked by SHA-256).".to_string()
        };
        self.host_update(|s| {
            s.enrol = skyclimb_ui::EnrolView {
                phase: skyclimb_ui::host::EnrolPhase::Preparing(msg),
                ..Default::default()
            };
        });
        timing::event("enrol_start", Instant::now(), json!({}));
        let tx = self.tx.clone();
        let _ = std::thread::Builder::new().name("enrol-load".into()).spawn(move || {
            let r = crate::enrol::prepare_model()
                .and_then(|d| crate::enrol::new_enroller(&d))
                .map(Box::new);
            let _ = tx.send(Ev::EnrolReady(n, r));
        });
    }

    fn on_enrol_ready(&mut self, n: u64, r: Result<Box<skyclimb_voiceid::Enroller>, String>) {
        if n != self.enrol_gen {
            return;
        }
        match r {
            Ok(e) => {
                self.voice.stop();
                let s = crate::enrol::Session::new(*e);
                let view = s.view.clone();
                self.enrolment = Some(s);
                self.host_update(|h| h.enrol = view);
            }
            Err(e) => {
                timing::event("enrol_failed", Instant::now(), json!({ "detail": e }));
                self.host_update(|h| {
                    h.enrol.phase = skyclimb_ui::host::EnrolPhase::Idle;
                    h.enrol.result = Some(format!("Could not get the voice model ready: {e}"));
                });
            }
        }
    }

    fn on_enrol_phrase(&mut self, audio: Vec<f32>) {
        let Some(mut s) = self.enrolment.take() else { return };
        let check = &mut self.enrol_check;
        let step = s.take(&audio, &mut |a| match check.as_mut() {
            Some(v) => v.verify_with(a, skyclimb_voiceid::Ctx { other_audio: false }).decision,
            None => skyclimb_voiceid::Decision::Unsure,
        });
        if matches!(step, crate::enrol::Step::Saved) {
            timing::event("enrol_saved", Instant::now(), json!({}));
            // The live verifier opens again with the new profile.
            self.voiceid = None;
            self.voiceid_tried = false;
            self.enrol_check = skyclimb_voiceid::Verifier::open_default().ok();
        }
        let view = s.view.clone();
        if view.phase == skyclimb_ui::host::EnrolPhase::Idle {
            self.enrol_check = None;
        } else {
            self.enrolment = Some(s);
        }
        self.host_update(|h| h.enrol = view);
    }

    /// "Forget my voice": deletes the profile and turns Recognise my voice off.
    fn enrol_delete(&mut self) {
        self.enrol_gen += 1;
        self.enrolment = None;
        self.enrol_check = None;
        let r = skyclimb_voiceid::Profile::delete(&skyclimb_voiceid::profile::default_path());
        self.voiceid = None;
        self.voiceid_tried = false;
        if self.ui_set.recognise_voice {
            self.ui_set.recognise_voice = false;
            if let Some(h) = self.popup.as_ref().and_then(|p| p.settings_window()) {
                h.settings_changed(self.ui_set.clone());
            }
        }
        timing::event("enrol_deleted", Instant::now(), json!({ "ok": r.is_ok() }));
        self.host_update(|h| {
            h.enrol = skyclimb_ui::EnrolView {
                result: Some(match &r {
                    Ok(()) => "Your voice profile was deleted.".into(),
                    Err(e) => format!("Could not delete the profile: {e}"),
                }),
                ..Default::default()
            };
        });
    }

    /// One sentence in a voice on a real click in the settings window, without changing the
    /// reply voice: the speaker switches for the sample and back for the next reply.
    fn preview_model(&mut self, voice: &str) {
        let name = crate::host::describe(voice).shown().to_string();
        self.voice.preview(
            crate::speech::VoiceChoice {
                voice: Some(voice.to_string()),
                rate: self.ui_set.speech_rate,
            },
            &format!("Hello, I'm {name}. This is how your replies will sound."),
        );
    }

    /// Approvals to strict from the bar's menu or the tray: it only tightens, so it needs no
    /// code. The engine is told now; the setting is kept for the next start.
    fn stricter(&mut self) {
        self.set_approvals(skyclimb_ui::settings::Approvals::Strict);
    }

    /// The owner's approvals level from the bar's menu, the tray or a spoken "bypass mode on" /
    /// "ask me again": the engine is told at once over the paired pipe and the level is kept in
    /// the settings file for the next start (owner decision: bypass too, without a code).
    fn set_approvals(&mut self, to: skyclimb_ui::settings::Approvals) {
        use skyclimb_ui::settings::Approvals;
        if self.ui_set.approvals != to {
            self.ui_set.approvals = to;
            if !matches!(self.o.control, ControlChoice::None) {
                self.control.send(format!("approvals {}", to.as_str()));
            }
            if self.o.persist {
                let p = skyclimb_ui::settings::default_path();
                let (mut file, _) = skyclimb_ui::Settings::load(&p);
                file.approvals = to;
                let _ = file.save(&p);
            }
            timing::event("approvals_set", Instant::now(), json!({ "to": to.as_str() }));
        }
        self.ui.bypass = to == Approvals::Bypass;
        self.set_status(match to {
            Approvals::Strict => "Asking before every risky step, and before launching apps and typing",
            Approvals::Ask => "Asking again before steps that cannot be undone",
            Approvals::Bypass => "Bypass on: nothing asks first. Say \"ask me again\" to turn it off",
        });
    }

    /// The reply voice from speech ("next voice", "use the aria voice"): applied now, kept in the
    /// settings file, and said in the new voice.
    fn use_voice(&mut self, voice: Option<String>) {
        self.ui_set.voice = voice.clone();
        self.voice.set_choice(crate::speech::VoiceChoice {
            voice: voice.clone(),
            rate: self.ui_set.speech_rate,
        });
        if self.o.persist {
            let p = skyclimb_ui::settings::default_path();
            let (mut file, _) = skyclimb_ui::Settings::load(&p);
            file.voice = voice.clone();
            let _ = file.save(&p);
        }
        let shown = voice
            .as_deref()
            .map_or("the Windows voice".to_string(), |v| crate::host::describe(v).shown().to_string());
        self.set_status(&format!("Voice: {shown}"));
        self.voice.note(&format!("This is {shown}."));
    }

    /// "Restart now": the pop-up starts again with the saved settings (under `skyclimb up` the
    /// launcher starts it; see `startup`).
    fn restart_now(&mut self) -> bool {
        if self.task_running() || self.approval.is_some() {
            self.set_status("Restart waits for the running task to finish");
            false
        } else if self.popup.is_none() || !self.o.persist {
            self.set_status("Quit skyclimb and start it again to apply this");
            false
        } else {
            let old: Vec<String> = std::env::args().skip(1).collect();
            let args = crate::startup::restart_args(&old, std::process::id());
            timing::event("restart_now", Instant::now(), json!({ "args": args.len() }));
            self.restart = Some(args);
            self.quit = true;
            true
        }
    }

    /// Keeps `ui_set.words` in the settings file and rebuilds the correction list.
    fn save_words(&mut self) {
        self.words = skyclimb_vocab::Lexicon::new(&vocab_words(&self.ui_set.words));
        if self.o.persist {
            let p = skyclimb_ui::settings::default_path();
            let (mut file, _) = skyclimb_ui::Settings::load(&p);
            file.words = self.ui_set.words.clone();
            let _ = file.save(&p);
            if let Some(h) = self.popup.as_ref().and_then(|p| p.settings_window()) {
                h.settings_changed(file);
            }
        }
    }

    /// "That's spelled U D A Y S I N H": the run of the last clause that sounds most like the
    /// spelled word is saved as how that word is heard, and a request that went to the model gets
    /// the correction too.
    fn spell(&mut self, word: String) {
        self.spell_wait = None;
        let Some((last, at, to_model)) = self
            .last_clause
            .clone()
            .filter(|(_, at, _)| at.elapsed() < Duration::from_secs(120))
        else {
            self.set_status("Say the phrase first, then \u{201c}that's spelled ...\u{201d}");
            return;
        };
        // Keep the casing of an entry with the same letters ("Udaysinh" -> "UdaySinh").
        let word = skyclimb_vocab::spell::with_known_case(&word, &vocab_words(&self.ui_set.words));
        // The run of the last phrase that sounds like the word: how it is misheard.
        let heard = skyclimb_vocab::spell::apply(&last, &word, None)
            .map(|a| a.heard.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
            .filter(|r| !r.is_empty() && *r != word.to_lowercase());
        self.ui_set.words_removed.retain(|r| !r.eq_ignore_ascii_case(&word));
        match self.ui_set.words.iter_mut().find(|w| w.word.eq_ignore_ascii_case(&word)) {
            Some(w) => {
                w.word = word.clone();
                w.auto = false;
                if let Some(h) = &heard
                    && !w.sounds_like.contains(h)
                {
                    w.sounds_like.push(h.clone());
                    w.sounds_like.truncate(6);
                }
            }
            None => self.ui_set.words.insert(
                0,
                skyclimb_ui::settings::Word {
                    word: word.clone(),
                    sounds_like: heard.iter().cloned().collect(),
                    auto: false,
                },
            ),
        }
        self.ui_set.words.truncate(skyclimb_ui::settings::MAX_WORDS);
        self.save_words();
        timing::event("word_spelled", Instant::now(), json!({ "with_heard_form": heard.is_some() }));
        let line = match &heard {
            Some(h) => format!("Saved {word}. Next time \u{201c}{h}\u{201d} becomes {word}."),
            None => format!("Saved {word} to my words."),
        };
        self.set_status(&line);
        self.voice.note(&format!("Got it, I'll remember {word}."));
        if to_model
            && let Some(h) = heard
            && at.elapsed() < Duration::from_secs(60)
        {
            let msg = format!("Correction: in what I just said, \u{201c}{h}\u{201d} is {word}.");
            self.send_now(msg, None, Rec::default());
        }
    }

    /// Writes `text` on screen as a reply card of `kind` (answer, question, failed, status): beside
    /// the marks the agent just drew, else above the bar while it shows.
    fn caption(&mut self, kind: &str, text: &str) {
        self.caption_for(kind, 0, text);
    }

    /// `caption` for task `n` of several (0: the first session's, shown as before): each task has
    /// its own status line, stacked above the bar.
    fn caption_for(&mut self, kind: &str, n: u8, text: &str) {
        let t = text.trim();
        if t.is_empty() {
            return;
        }
        let bar = match (self.ui.shown(), self.popup.as_ref().and_then(|p| p.window_rect())) {
            (true, Some(r)) => format!(" bar={},{},{},{}", r[0], r[1], r[2], r[3]),
            _ => String::new(),
        };
        let task = if n > 0 { format!(" task={n}") } else { String::new() };
        self.control
            .send(format!("caption {kind}{task}{bar} :{}", crate::commands::pipe_text(t)));
    }

    /// "Talk to me" / "stop talking", and the Replies setting. Spoken replies start at Brief when they
    /// were off; turning them off leaves only the on-screen replies and the short sounds. A spoken
    /// change is saved, so it holds after a restart.
    fn set_voice(&mut self, on: bool) {
        use skyclimb_ui::settings::Replies;
        if on && self.voice.verbosity == Verbosity::Off {
            self.voice.set_verbosity(Verbosity::Brief);
        }
        self.voice.set_quiet(!on);
        let want = match (on, self.voice.verbosity) {
            (false, _) => Replies::Off,
            (true, Verbosity::Full) => Replies::Full,
            (true, _) => Replies::Brief,
        };
        if self.ui_set.replies != want {
            self.ui_set.replies = want;
            if self.o.persist {
                let p = skyclimb_ui::settings::default_path();
                let (mut file, _) = skyclimb_ui::Settings::load(&p);
                file.replies = want;
                let _ = file.save(&p);
                if let Some(h) = self.popup.as_ref().and_then(|p| p.settings_window()) {
                    h.settings_changed(file);
                }
            }
        }
        self.set_status(if on { "Speaking replies" } else { "Replies on screen only" });
    }

    fn set_cues(&mut self, on: bool) {
        cues::set_on(on);
        if self.o.persist {
            self.settings.cues = on;
            settings::save(&self.settings);
        }
        self.set_status(if on { "Sounds on" } else { "Sounds off" });
    }

    /// The mode button, the menu or "guide mode" / "act mode": the same switch and the same
    /// blocking as a request that carries one (R3-17, R5-6).
    fn mode_request(&mut self, guide: bool) {
        if self.guide == guide || self.mode_pending() {
            return;
        }
        if self.stopped.is_some() && !guide {
            // Act mode while stopped would change nothing until a resume; say so instead.
            self.set_status("Stopped: resume first");
            return;
        }
        if matches!(self.o.control, ControlChoice::None) {
            self.guide = guide;
            return;
        }
        let id = self.control.send(if guide { "mode guide" } else { "mode act" });
        timing::event("mode", Instant::now(), json!({ "guide": guide, "how": "control" }));
        self.mode_wait = Some((id, ModeWait::Bare));
        self.sync_blocked();
    }

    /// Speculate on perception: while the user is still saying the first words, have the
    /// session read the screen. The outline then sits in context when the first clause lands.
    fn perceive(&mut self) {
        if !self.o.perceive || !self.primed || self.busy() {
            return;
        }
        // With screen reading on, the first request already carries a first look.
        if self.screen_pipe().is_some() {
            return;
        }
        if let Some(b) = self.brain.as_mut()
            && b.send(PERCEIVE).is_ok()
        {
            self.perceiving = true;
            timing::event("perceive_sent", Instant::now(), json!({}));
        }
        // The warm quick-model session reads the screen too, so a request routed to it can act
        // at once (its reply to this turn is ignored: it has no task).
        if self.route_on()
            && let Some(slot) = self.side.pool.free(&self.side_model())
            && let Some(l) = self.side.links.get_mut(&slot)
            && l.send(PERCEIVE).is_ok()
        {
            timing::event("perceive_sent", Instant::now(), json!({ "slot": slot }));
        }
    }

    fn on_audio(&mut self, samples: Vec<f32>, at: Instant) {
        // Voice enrolment: the phrases go to the enroller only, never to the recogniser.
        if self.enrolment.is_some() {
            if at.saturating_duration_since(self.level_at) >= Duration::from_millis(66) {
                self.level_at = at;
                self.ui.level = crate::audio::level(&samples);
                if let Some(h) = self.popup.as_ref().and_then(|p| p.settings_window()) {
                    h.set_level(self.ui.level as f32 / 5.0);
                }
            }
            let done = self.enrolment.as_mut().and_then(|s| s.cutter.push(&samples));
            if let Some(phrase) = done {
                self.on_enrol_phrase(phrase);
            }
            return;
        }
        if !self.listening {
            if self.listen == Listen::Asleep {
                self.on_asleep_audio(samples);
            }
            return;
        }
        self.last_audio = Some(at);
        // The level meter, at most about 15 times a second, and only when it changes.
        if self.popup.is_some() && at.saturating_duration_since(self.level_at) >= Duration::from_millis(66) {
            self.level_at = at;
            self.ui.level = crate::audio::level(&samples);
            // The settings window's meter shows the microphone in use while its section is open.
            if let Some(p) = &self.popup
                && p.host.lock().unwrap_or_else(|e| e.into_inner()).metering.is_some()
                && let Some(h) = p.settings_window()
            {
                h.set_level(self.ui.level as f32 / 5.0);
            }
            self.ui.hearing = self.backend.as_ref().is_some_and(|b| b.speaking());
        }
        // Our own voice stays out of the recogniser; speaking over it stops it.
        let mut barged = false;
        let chunks = self.voice.filter(samples, at, &mut barged);
        if barged {
            timing::event("barge_in", Instant::now(), json!({}));
        }
        for (s, t) in chunks {
            let Some(b) = self.backend.as_mut() else { return };
            let heard = b.push(&s, t);
            for h in heard {
                self.on_heard(h);
            }
        }
        if let Some(b) = self.backend.as_ref() {
            let now = Instant::now();
            let (silence, speaking) = (b.silence_ms(), b.speaking());
            let r = self.gate.tick(silence, speaking, now);
            for x in r {
                self.release(x);
            }
            if silence > 0 {
                let e = self.commands.silence(silence, now);
                self.sync_hold();
                if let Some(e) = e {
                    self.on_early(e);
                }
            }
        }
        self.poll_pending(Instant::now());
        let now = Instant::now();
        if now.saturating_duration_since(self.house_at) >= Duration::from_millis(250) {
            self.housekeeping(now);
        }
    }

    /// Timed checks that must run while audio streams in too (the plain tick only runs when no
    /// event came for a while): approval expiry, the quit question, and the microphone.
    fn housekeeping(&mut self, now: Instant) {
        self.house_at = now;
        if let Some(v) = self.voiceid.as_mut() {
            v.unload_if_idle();
        }
        if self.approval.as_ref().is_some_and(|a| now >= a.expires)
            && let Some(a) = self.approval.take()
        {
            // The engine refuses it after this too: a late "yes" must not count.
            timing::event("approval_expired", now, json!({ "id": a.id }));
            self.set_status("The approval request expired");
            if let Some(mut d) = a.direct {
                d.rec.done = Some(now);
                d.rec.line = "approval expired".into();
                self.finish(d.rec);
            }
        }
        if self.confirm_quit.is_some_and(|t| now >= t) {
            self.confirm_quit = None;
        }
        if !matches!(self.o.input, Input::Mic) || self.listen != Listen::Listening {
            return;
        }
        if self.quiet_too_long(now) {
            let min = self.ui_set.auto_sleep_min;
            timing::event("auto_sleep", now, json!({ "after_min": min }));
            self.voice.note(&format!(
                "Going to sleep after {min} minute{} of quiet.",
                if min == 1 { "" } else { "s" }
            ));
            self.sleep(Listen::Asleep);
            return;
        }
        self.log_xruns();
        // A stream that stopped sending is dead, whatever it says: open it again.
        if self.listening
            && self
                .last_audio
                .is_some_and(|t| now.saturating_duration_since(t) > Duration::from_millis(1500))
        {
            timing::event("mic_silent_stream", now, json!({}));
            self.on_mic_lost(self.mic_gen, MicLost::Reopen);
            return;
        }
        if !self.listening && self.mic_retry.is_some_and(|t| now >= t) {
            self.mic_retry = Some(now + Duration::from_secs(3));
            self.refresh_mics();
            if !self.mics.is_empty() && self.backend.as_mut().is_some_and(|b| b.start().is_ok()) {
                self.open_mic();
            }
            return;
        }
        // Using the default because the chosen one was missing: switch back when it returns.
        if self.capture.as_ref().is_some_and(|c| c.fallback) && self.mic_recheck.is_some_and(|t| now >= t) {
            self.mic_recheck = Some(now + Duration::from_secs(3));
            self.refresh_mics();
            if let MicChoice::Device { id, name } = self.mic.clone()
                && self.mics.iter().any(|m| m.id == id)
            {
                self.close_input();
                if self.backend.as_mut().is_some_and(|b| b.start().is_ok()) {
                    self.open_mic();
                    self.set_status(&format!("Back on {name}"));
                }
            }
        }
    }

    fn show_words(&mut self, pending: String) {
        let now = Instant::now();
        if !pending.is_empty() {
            self.heard_at = now;
            self.reveal_bar();
        }
        if !pending.is_empty() && !self.first_words_logged {
            self.first_words_logged = true;
            self.cur.first_partial.get_or_insert(now);
            let since = self.utt_start.map(|s| ms_between(s, now));
            timing::event("first_partial", now, json!({ "since_speech_start_ms": since, "text": pending }));
            if self.o.console_transcripts {
                eprintln!(
                    "[first words +{} ms after speech start] {pending}",
                    since.map_or("?".into(), |v| format!("{v:.0}"))
                );
            }
        } else if self.o.console_transcripts && !pending.is_empty() && pending != self.ui.partial {
            eprintln!("[partial] {pending}");
        }
        // When each word first showed (fallback dating of pointing words).
        let words: Vec<&str> = pending.split_whitespace().collect();
        let keep = self.word_seen.iter().zip(&words).take_while(|((a, _), b)| a == *b).count();
        self.word_seen.truncate(keep);
        for w in &words[keep..] {
            self.word_seen.push((w.to_string(), now));
        }
        if !pending.is_empty() && self.o.instant {
            // The address word is not part of the command; without it, under "Only act when
            // addressed", nothing may run early.
            let (words, addressed) = match phrases::addressed(&pending) {
                Some(rest) => (rest, true),
                None => (pending.clone(), false),
            };
            self.commands.quiet = !addressed && self.ui_set.address_word_only;
            let early = self.commands.partial(&words, now);
            self.commands.quiet = false;
            if let Some(peek) = self.commands.take_prefetch()
                && !matches!(self.o.control, ControlChoice::None)
                && self.stopped.is_none()
            {
                self.control.send(peek);
            }
            self.sync_hold();
            // A clause that already reads as a whole one-step command ends after a shorter pause.
            let complete = crate::pool::simple(&words);
            if complete != self.complete_clause {
                self.complete_clause = complete;
                timing::event("complete_clause", Instant::now(), json!({ "on": complete }));
            }
            // Every partial: the listener forgets it when a clause ends.
            if let Some(b) = self.backend.as_mut() {
                b.complete(complete);
            }
            if let Some(e) = early {
                self.on_early(e);
            }
        }
        self.ui.partial = pending;
    }

    /// Keeps the backend's pause in step with `Commands::wants_hold`.
    fn sync_hold(&mut self) {
        let hold = self.commands.wants_hold();
        if hold != self.holding {
            self.holding = hold;
            timing::event("hold_open", Instant::now(), json!({ "on": hold }));
            if let Some(b) = self.backend.as_mut() {
                b.hold_open(if hold { HOLD_OPEN_MS } else { 0 });
            }
        }
    }

    /// An instant command acted (or a busy stop) while the clause is still open.
    fn on_early(&mut self, e: Early) {
        let now = Instant::now();
        match e {
            Early::BusyStop => {
                self.cur.fire.get_or_insert(now);
                timing::event("intent_fired", now, json!({ "class": "control", "how": "busy_stop" }));
                self.n.stops += 1;
                self.cancel("Stopped");
                self.cur.done.get_or_insert(Instant::now());
            }
            Early::Speculated { class, ok, line, us } => {
                self.cur.fire = Some(now - Duration::from_micros(us));
                self.cur.done = Some(now);
                self.cur.class = class;
                self.cur.line = line.clone();
                timing::event(
                    "intent_fired",
                    now,
                    json!({ "class": class, "how": "speculate", "ok": ok, "action_us": us, "since_speech_start_ms": self.utt_start.map(|s| ms_between(s, now)), "text": line }),
                );
                if ok {
                    self.n.instant += 1;
                    self.set_status(&line);
                }
                // The action is done; a longer pause lets the clause extend it ("... and indigo
                // on the right") at no cost.
                self.sync_hold();
            }
        }
    }

    fn on_heard(&mut self, h: Heard) {
        let now = Instant::now();
        // My words: names the recogniser gets wrong are rewritten before anything reads them,
        // on the bar as well.
        let h = match h {
            Heard::Partial(p) if !self.words.is_empty() => Heard::Partial(self.words.correct(&p).0),
            Heard::Clause {
                text,
                cut,
                speech_end,
                stable_ms,
                early,
            } if !self.words.is_empty() => {
                let (fixed, fixes) = self.words.correct(&text);
                if !fixes.is_empty() {
                    timing::event("words_corrected", now, json!({ "count": fixes.len() }));
                }
                Heard::Clause {
                    text: fixed,
                    cut,
                    speech_end,
                    stable_ms,
                    early,
                }
            }
            h => h,
        };
        match h {
            Heard::SpeechStart(t) => {
                if self.utt_start.is_none() {
                    self.utt_start = Some(t);
                    self.first_words_logged = false;
                    timing::event("speech_start", t, json!({}));
                    self.begin_clause(t);
                    // H3: what a spoken approval answer needs from its onset.
                    self.cur.seg = self.backend.as_ref().and_then(|b| b.segment());
                    self.cur.asked = self
                        .approval
                        .as_ref()
                        .filter(|a| a.said.is_some_and(|s| t >= s))
                        .map(|a| a.id.clone());
                }
            }
            Heard::Partial(p) => self.show_words(p),
            Heard::Error(e) => {
                timing::event("backend_error", now, json!({ "detail": e }));
                self.set_status(&e);
            }
            Heard::Final { released, text } => {
                let same = crate::eleven::same_words(&released, &text);
                timing::event("final_text", now, json!({ "matches_released": same, "text": text }));
                // An answer held back from a partial: the committed words are the answer.
                if self.approval.is_some()
                    && let Some(mut rec) = self.early_answer.take()
                {
                    self.clause_early = false;
                    rec.text = text.clone();
                    let _ = self.approval_clause(&text, &mut rec, false);
                }
                if self.o.console_transcripts && !same {
                    eprintln!("[final]   {text}    (differs from what was released early)");
                }
            }
            Heard::Clause {
                text,
                cut,
                speech_end,
                stable_ms,
                early,
            } => {
                self.n.recognised += 1;
                self.clause_early = early;
                if self.last_mem.elapsed() > Duration::from_secs(1) {
                    self.log_mem("listening");
                }
                let since_end = speech_end.map(|e| ms_between(e, now));
                timing::event(
                    "clause_stable",
                    now,
                    json!({
                        "cut": cut.as_str(),
                        "words": text.split_whitespace().count(),
                        "since_speech_start_ms": self.utt_start.map(|s| ms_between(s, now)),
                        "since_speech_end_ms": since_end,
                        "stable_ms": stable_ms,
                        "text": text,
                    }),
                );
                if self.o.console_transcripts {
                    eprintln!(
                        "[clause]  {text}    (cut by {}, {} ms after the last word)",
                        cut.as_str(),
                        since_end.map_or("-".into(), |v| format!("{v:.0}"))
                    );
                }
                let mut rec = std::mem::take(&mut self.cur);
                rec.clause_end = Some(now);
                rec.speech_end = speech_end.or(rec.speech_end);
                rec.text = text.clone();
                let point = self.pointing_time(&text);
                self.word_seen.clear();
                if let Some(p) = point {
                    self.point_at.push((text.clone(), p));
                }
                self.on_clause(text, cut, speech_end, stable_ms, rec);
                self.after_joiner = cut == Cut::Joiner;
                // The next clause starts only after this one is settled.
                if cut == Cut::Joiner {
                    self.utt_start = Some(now);
                    self.first_words_logged = true;
                    self.begin_clause(now);
                } else {
                    self.utt_start = None;
                    self.first_words_logged = false;
                    self.ui.partial.clear();
                }
            }
        }
    }

    /// A new clause begins: fresh record, and the instant-command context for it.
    fn begin_clause(&mut self, start: Instant) {
        self.cur = Rec {
            speech_start: Some(start),
            ..Rec::default()
        };
        // What is on screen, asked for now so it is ready when the words go to the model.
        if let Some(pipe) = self.screen_pipe() {
            self.screen.request(&pipe);
        }
        if self.o.instant {
            self.settle_waiting_clause();
            let busy = self.task_running();
            let took = self.commands.begin(busy);
            timing::event(
                "context",
                Instant::now(),
                json!({ "build_us": took.as_micros() as u64, "busy": busy }),
            );
        }
    }

    /// R4-15: a clause end that was still waiting for its words to settle when a new clause
    /// begins goes to the model as said. It never runs locally later with the new clause's
    /// foreground window, context or stream.
    fn settle_waiting_clause(&mut self) {
        if self.commands.give_up_retry()
            && let Some(f) = self.finalizing.take()
        {
            timing::event("clause_settle_superseded", Instant::now(), json!({}));
            self.apply_decision(Decision::Model, f.text, f.cut, f.speech_end, f.stable_ms, f.rec);
        }
    }

    /// Wall time of the clause's pointing word, if it has one: from the recogniser's word times
    /// when it gives them, else the partial's arrival minus the recogniser's delay.
    fn pointing_time(&self, text: &str) -> Option<u64> {
        let i = phrases::pointing_word(text)?;
        let clause: Vec<&str> = text.split_whitespace().collect();
        let from_end = clause.len().checked_sub(i + 1)?;
        let word = clause.get(i)?.to_lowercase();
        let timed = self.backend.as_ref().map(|b| b.words()).unwrap_or_default();
        let at = timed
            .len()
            .checked_sub(from_end + 1)
            .and_then(|j| timed.get(j))
            .filter(|(w, _)| w.to_lowercase() == word)
            .and_then(|(_, at)| *at)
            .map(|a| (a, "recogniser"))
            .or_else(|| {
                self.word_seen
                    .len()
                    .checked_sub(from_end + 1)
                    .and_then(|j| self.word_seen.get(j))
                    .map(|(_, seen)| (seen.checked_sub(PARTIAL_DELAY).unwrap_or(*seen), "partial_minus_delay"))
            })?;
        timing::event("pointing_word", Instant::now(), json!({ "source": at.1, "word_index": i }));
        Some(wall_ms(at.0))
    }

    fn on_line(&mut self, line: &str, at: Instant) {
        timing::event("speech_start", at, json!({ "source": "text" }));
        let mut rec = Rec {
            speech_start: Some(at),
            clause_end: Some(at),
            speech_end: Some(at),
            text: line.to_string(),
            ..Rec::default()
        };
        if intent::classify(line) != Intent::Stop && self.control_clause(line, &mut rec) {
            return;
        }
        if self.approval.is_some() && self.approval_clause(line, &mut rec, true) {
            return;
        }
        if self.while_stopped(line, &mut rec) {
            return;
        }
        // Typed lines follow the same whole-utterance rules as spoken clauses.
        if self.guide_clause(line, &mut rec) {
            return;
        }
        if !self.queue.is_empty()
            && let Some(q) = phrases::queue_command(line)
        {
            self.queue_command(q, rec);
            return;
        }
        if let Some(id) = self.mode_switch(line) {
            self.mode_wait = Some((id, ModeWait::Line(line.to_string(), at, rec)));
            return;
        }
        self.line_rest(line, at, rec);
    }

    /// The rest of a typed line, after any mode switch it carried was confirmed.
    fn line_rest(&mut self, line: &str, at: Instant, rec: Rec) {
        if self.o.instant {
            self.settle_waiting_clause();
            self.commands.begin(self.task_running());
            let d = self.commands.line(line, at);
            if !matches!(d, Decision::Model) {
                self.apply_decision(d, line.to_string(), Cut::Flush, Some(at), None, rec);
                return;
            }
        }
        let mut seg = Segmenter::new();
        let norm = crate::stt::normalise(line);
        let mut parts: Vec<(String, Cut)> = seg.on_partial(&norm).into_iter().map(|p| (p, Cut::Joiner)).collect();
        parts.extend(seg.on_segment_end(&norm).map(|p| (p, Cut::Flush)));
        for (text, cut) in parts {
            self.n.recognised += 1;
            timing::event(
                "clause_stable",
                Instant::now(),
                json!({ "cut": "text", "words": text.split_whitespace().count(), "text": text }),
            );
            self.ui.partial = text.clone();
            let mut r = rec.clone();
            r.text = text.clone();
            self.model_clause(text, cut, None, None, r);
        }
        // Typed input has no pauses: an utterance ends with the line.
        self.release_all(Instant::now());
    }

    fn note_premature(&mut self, kind: &str) {
        if let Some(t) = self.last_release
            && t.elapsed() < Duration::from_secs(5)
        {
            self.n.premature += 1;
            timing::event(
                "premature_release",
                Instant::now(),
                json!({ "followed_by": kind, "since_release_ms": ms_between(t, Instant::now()) }),
            );
        }
    }

    /// Logs a finished record (and keeps it for the report).
    fn finish(&mut self, rec: Rec) {
        let v = rec.json();
        timing::event("utterance", Instant::now(), v.clone());
        if self.o.report {
            self.recs.push(v);
        }
        self.trim_ws();
    }

    /// Hands the recogniser's mapped weights back to the file cache between utterances. Measured on 24
    /// clips: working set after a decode 123 MB instead of 186 MB, first words and clause release
    /// within 2 ms of untrimmed (the next decode soft-faults the pages back from memory, not disk).
    /// At most once every 2 s.
    fn trim_ws(&mut self) {
        if self.last_trim.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        self.last_trim = Some(Instant::now());
        crate::sys::trim_working_set();
    }

    /// A pending approval takes the clause when it is a clear answer; anything else leaves it
    /// pending and is not acted on. Returns true when the clause was used up here. "stop" is a
    /// stop. A spoken answer counts only when the speech began after the question was said in
    /// full and the clause is a whole utterance; a typed one once the question has been shown.
    fn approval_clause(&mut self, text: &str, rec: &mut Rec, typed: bool) -> bool {
        if intent::classify(text) == Intent::Stop {
            rec.path = "approval_stop";
            rec.fire = Some(Instant::now());
            rec.done = rec.fire;
            self.cancel("Stopped");
            self.finish(std::mem::take(rec));
            return true;
        }
        let Some(a) = self.approval.as_ref() else { return false };
        let in_time = if typed {
            let started = rec.speech_start.unwrap_or_else(Instant::now);
            let bound = answer_bound(self.typed_for.as_ref(), &a.id, &a.nonce);
            bound && started >= a.asked + TYPED_ANSWER_AFTER
        } else {
            // H3: a spoken answer needs all of: a real speech onset after this question was said
            // in full, that onset's question being this one, and the clause coming from the one
            // segment that onset opened (no joiner, no other segment in between). A backend that
            // cannot tell segments apart (the ElevenLabs one) gets no spoken answers.
            let seg_now = self.backend.as_ref().and_then(|b| b.segment());
            spoken_answer_counts(rec, seg_now, &a.id, a.said, self.after_joiner)
        };
        // V-1b: a spoken yes counts only with the card's code, unless the speaker is trusted (never,
        // for now). A typed answer is real input bound to the question; no never needs a code.
        let waited = !typed
            && self
                .code_wait
                .as_ref()
                .is_some_and(|(f, t)| *f == CodeFor::Approval(a.id.clone()) && t.elapsed() < CODE_WAIT);
        // "yes" ... "please go ahead": the recogniser can split the answer at its comma. The
        // short "yes" alone was too short to recognise; a recognised rest said in time completes it.
        let joined;
        let text = if !typed && waited && self.trusted() && phrases::answer(text) == Answer::Unclear {
            joined = format!("yes {text}");
            joined.as_str()
        } else {
            text
        };
        let coded = if typed || a.code.is_empty() || self.trusted() {
            match phrases::answer(text) {
                Answer::Yes => phrases::Coded::Yes,
                Answer::No => phrases::Coded::No,
                Answer::Unclear => phrases::Coded::Unclear,
            }
        } else {
            match phrases::coded_answer(text, &a.code) {
                phrases::Coded::Unclear if waited => {
                    // "yes" ... "four seven": the digits alone complete the yes just said.
                    let (rest, said) = phrases::take_code(text, &a.code);
                    match said {
                        phrases::CodeSaid::Right if code_only(&rest) => phrases::Coded::Yes,
                        phrases::CodeSaid::Wrong if code_only(&rest) => phrases::Coded::YesWithout(said),
                        _ => phrases::Coded::Unclear,
                    }
                }
                c => c,
            }
        };
        if matches!(coded, phrases::Coded::Yes | phrases::Coded::No) {
            self.code_wait = None;
        }
        let code = spaced(&a.code);
        if coded != phrases::Coded::Unclear && !in_time {
            timing::event("approval_early", Instant::now(), json!({ "id": a.id, "typed": typed }));
            self.set_status("Answer after the question, please: say yes or no again");
            rec.path = "approval_early";
            rec.line = "left pending: the answer began before the question ended".into();
            self.finish(std::mem::take(rec));
            return true;
        }
        let answer = match coded {
            phrases::Coded::Yes => Answer::Yes,
            phrases::Coded::No => Answer::No,
            phrases::Coded::Unclear => Answer::Unclear,
            phrases::Coded::YesWithout(said) => {
                let wrong = said == phrases::CodeSaid::Wrong;
                timing::event("approval_no_code", Instant::now(), json!({ "id": a.id, "wrong": wrong }));
                // The voice was not recognised: from now on the card shows the code.
                let (unrecognised, id) = (a.voice_first, a.id.clone());
                if let Some(ap) = self.approval.as_mut() {
                    ap.voice_first = false;
                }
                if !wrong {
                    self.code_wait = Some((CodeFor::Approval(id), Instant::now()));
                }
                self.set_status(&if wrong {
                    format!("That code does not match. Say \u{201c}yes, {code}\u{201d}, or click Yes")
                } else if unrecognised {
                    format!("Didn\u{2019}t recognise your voice. Say \u{201c}yes, {code}\u{201d}, or click Yes")
                } else {
                    format!("Say \u{201c}yes, {code}\u{201d} to approve, or click Yes")
                });
                rec.path = if wrong { "approval_wrong_code" } else { "approval_no_code" };
                rec.line = "left pending: a spoken yes needs the code on the card".into();
                self.finish(std::mem::take(rec));
                return true;
            }
        };
        match answer {
            Answer::Yes | Answer::No => {
                let yes = answer == Answer::Yes;
                rec.path = if yes { "approval_yes" } else { "approval_no" };
                rec.fire = Some(Instant::now());
                rec.done = rec.fire;
                self.answer_approval(yes, "voice");
                self.finish(std::mem::take(rec));
                true
            }
            Answer::Unclear => {
                timing::event("approval_unclear", Instant::now(), json!({ "text": text }));
                self.set_status("Waiting for a clear yes or no");
                rec.path = "approval_unclear";
                rec.line = "left pending".into();
                self.finish(std::mem::take(rec));
                true
            }
        }
    }

    /// A command for the pop-up itself ("go to sleep", "use microphone 2", "hide the bar"), or
    /// the answer to "Quit skyclimb?". True when the clause was used up here.
    fn control_clause(&mut self, text: &str, rec: &mut Rec) -> bool {
        let now = Instant::now();
        if self.confirm_quit.is_some() && self.approval.is_none() {
            self.confirm_quit = None;
            match phrases::answer(text) {
                Answer::Yes => {
                    rec.path = "quit";
                    rec.fire = Some(now);
                    rec.done = Some(now);
                    self.finish(std::mem::take(rec));
                    timing::event("quit_spoken", now, json!({}));
                    self.quit = true;
                    return true;
                }
                Answer::No => {
                    rec.path = "quit_declined";
                    rec.done = Some(now);
                    self.set_status("Staying on");
                    self.finish(std::mem::take(rec));
                    return true;
                }
                Answer::Unclear => {}
            }
        }
        // "stop watching", "stop that one", "stop r2": the engine's reflex programs end, nothing else
        // stops (a bare "stop" is never one of these).
        if let Some(sel) = skyclimb_reflex::voice::parse(text)
            && let ControlChoice::Pipe(name) = &self.o.control
        {
            let msg = format!("reflex stop {}", sel_word(&sel));
            let reply = crate::control::exchange(name, &msg).into_result();
            timing::event("reflex_stop", now, json!({ "ok": reply.is_ok() }));
            let said = match reply {
                Ok(r) if r.starts_with("no running program") => "Nothing is being watched.".to_string(),
                Ok(r) => format!(
                    "Stopped watching: {} program(s).",
                    r.lines().filter(|l| l.contains("ended")).count().max(1)
                ),
                Err(_) => "I could not reach the engine to stop watching.".to_string(),
            };
            self.voice.note(&said);
            rec.path = "reflex_stop";
            rec.fire = Some(now);
            rec.done = Some(Instant::now());
            self.finish(std::mem::take(rec));
            return true;
        }
        let Some(c) = phrases::control(text) else { return false };
        if let Ctl::MaybeVoice(w) = &c
            && crate::host::by_spoken_name(w, &crate::host::all_voices()).is_none()
        {
            return false;
        }
        timing::event("control_phrase", now, json!({ "cmd": format!("{c:?}") }));
        rec.path = if c == Ctl::Mode(false) && self.guide && !self.trusted() {
            "act_mode_code"
        } else {
            "control"
        };
        rec.fire = Some(now);
        rec.line = format!("{c:?}");
        self.do_ctl(c);
        rec.done = Some(Instant::now());
        self.finish(std::mem::take(rec));
        true
    }

    /// Carries out a pop-up command, from a phrase, the intent parser or a test.
    fn do_ctl(&mut self, c: Ctl) {
        let now = Instant::now();
        match c {
            Ctl::Sleep => {
                self.voice
                    .note("I'll stop listening now. Click the mic or press the hotkey when you need me.");
                self.sleep(Listen::Asleep);
            }
            Ctl::MicOff => {
                self.voice.note("I've turned the microphone off.");
                self.sleep(Listen::MicOff);
            }
            // A spoken "act mode" lets skyclimb act again: it waits for its code (V-9).
            Ctl::Mode(false) if self.guide && !self.trusted() => self.ask_act_code(),
            Ctl::Mode(guide) => self.mode_request(guide),
            Ctl::Wake => {
                if self.listen != Listen::Listening {
                    self.wake();
                }
            }
            Ctl::Resume => {
                if self.stopped.is_none() {
                    self.set_status("Nothing is stopped");
                }
            }
            Ctl::Replies(full) => {
                self.voice.verbosity = if full { Verbosity::Full } else { Verbosity::Brief };
                self.set_voice(true);
            }
            Ctl::NextMic => {
                self.refresh_mics();
                let at = match &self.mic {
                    MicChoice::Default => 0,
                    MicChoice::Device { id, .. } => self.mics.iter().position(|m| &m.id == id).map_or(0, |i| i + 1),
                };
                let next = (at + 1) % (self.mics.len() + 1);
                self.pick_mic(next);
            }
            Ctl::MyWords => match &self.popup {
                Some(p) => {
                    p.open_settings(Some("words".into()));
                    self.set_status("My words: type a name, or say \u{201c}that's spelled ...\u{201d} after a phrase");
                }
                None => self.set_status("The settings window needs the pop-up"),
            },
            Ctl::Spell(Some(word)) => self.spell(word),
            Ctl::UseModel(m) => {
                if !self.o.persist {
                    self.set_status("Model changes need the pop-up");
                    return;
                }
                let p = skyclimb_ui::settings::default_path();
                let (mut file, _) = skyclimb_ui::Settings::load(&p);
                if file.claude_model == m && self.ui_set.claude_model == m {
                    self.set_status(&format!("Already using {m}"));
                    self.voice.note(&format!("I'm already using {m}."));
                    return;
                }
                file.claude_model = m.to_string();
                self.ui_set.claude_model = m.to_string();
                let _ = file.save(&p);
                timing::event("use_model", now, json!({ "model": m }));
                if let Some(h) = self.popup.as_ref().and_then(|p| p.settings_window()) {
                    h.settings_changed(file);
                }
                // The model is fixed for a Claude Code session: a restart applies it.
                self.voice.note(&format!("I'll switch to {m}."));
                if !self.restart_now() {
                    self.set_status(&format!("{m} is saved; it applies after Restart now"));
                }
            }
            Ctl::Spell(None) => {
                self.spell_wait = Some(now + Duration::from_secs(15));
                self.set_status("Spell it, letter by letter");
                self.voice.note("Go ahead and spell it.");
            }
            Ctl::Time => {
                let line = crate::sys::time_of_day();
                self.set_status(&line);
                self.voice.note(&line);
            }
            Ctl::NotYet(what) | Ctl::Say(what) => {
                self.set_status(what);
                self.voice.note(what);
            }
            Ctl::LearnVoice => {
                // Recording starts only on a real click in the window, never by voice.
                let line = if skyclimb_ui::settings::voice_enrolled() {
                    "Your voice is learned. Settings, Listening has Enrol again and Recognise my voice."
                } else {
                    "Press Learn my voice in the settings window, then read the five phrases it shows."
                };
                self.set_status(line);
                self.voice.note(line);
                if let Some(p) = &self.popup {
                    p.open_settings(Some("listening".into()));
                }
            }
            Ctl::NextVoice | Ctl::PrevVoice => {
                let all = crate::host::all_voices();
                let at = self
                    .ui_set
                    .voice
                    .as_ref()
                    .and_then(|v| all.iter().position(|x| &x.name == v))
                    .map_or(0, |i| i + 1);
                // 0 is the Windows default voice, then the list in order.
                let n = all.len() + 1;
                let next = if c == Ctl::NextVoice { (at + 1) % n } else { (at + n - 1) % n };
                self.use_voice(if next == 0 { None } else { Some(all[next - 1].name.clone()) });
            }
            Ctl::VoiceName(words) | Ctl::MaybeVoice(words) => {
                if words == "default" || words == "windows" {
                    self.use_voice(None);
                } else {
                    let all = crate::host::all_voices();
                    match crate::host::by_spoken_name(&words, &all) {
                        Some(v) => {
                            let name = v.name.clone();
                            self.use_voice(Some(name));
                        }
                        None => {
                            self.set_status(&format!("No voice called {words}"));
                            self.voice.note(&format!("There is no voice called {words}."));
                        }
                    }
                }
            }
            Ctl::Bypass(on) => self.set_approvals(if on {
                skyclimb_ui::settings::Approvals::Bypass
            } else {
                skyclimb_ui::settings::Approvals::Ask
            }),
            Ctl::PreviewVoices => {
                // Each suggested voice says its own name, one after another; "stop" ends it.
                let list: Vec<(String, String)> = crate::host::all_voices()
                    .into_iter()
                    .filter(|v| v.recommended)
                    .take(8)
                    .map(|v| (v.name.clone(), v.shown().to_string()))
                    .collect();
                self.set_status("Playing the suggested voices. Say \u{201c}use\u{201d} and a name, or stop");
                self.voice.preview_many(list, self.ui_set.speech_rate);
            }
            Ctl::Dictation(on) => {
                let line = if on {
                    "I'm writing down what you say. Say stop dictation when you're finished."
                } else {
                    "I've stopped writing down what you say."
                };
                self.set_status(if on { "Dictating" } else { "Dictation off" });
                self.voice.note(line);
            }
            Ctl::Settings(section) => match &self.popup {
                // The user's own phrase: the window may come to the front.
                Some(p) => p.open_settings(section),
                None => self.set_status("The settings window needs the pop-up"),
            },
            Ctl::CloseSettings => {
                if let Some(p) = &self.popup {
                    p.close_settings();
                }
            }
            Ctl::RepeatQuestion => match self.approval.as_ref().map(|a| (a.question.clone(), a.code.clone())) {
                Some((q, code)) => {
                    let q = if self.may_say_code() && !code.is_empty() {
                        format!("{q} Say yes, {}.", phrases::code_words(&code))
                    } else {
                        q
                    };
                    // A spoken answer counts again only after this saying of it has finished.
                    let utt = self.voice.ask_again(&q);
                    if let Some(a) = self.approval.as_mut() {
                        a.utt = utt;
                        a.said = None;
                    }
                    if utt.is_none() {
                        self.set_status(NOT_SAID);
                    }
                }
                None => self.set_status("No question is waiting"),
            },
            Ctl::Hide(on) => {
                self.bar_waits = false;
                self.hidden_until = on.then(|| now + Duration::from_secs(3600));
            }
            Ctl::Quit if self.approval.is_some() => {
                // A "yes" now would answer the question, not this: no quit question while one waits.
                self.set_status("Answer the question first, or say stop");
                self.voice.note("Answer the question first, or say stop.");
            }
            Ctl::Quit => {
                self.confirm_quit = Some(now + Duration::from_secs(10));
                self.voice.note("Quit skyclimb? Say yes to quit.");
            }
            Ctl::Help => {
                self.ui.help = true;
                self.voice.note(
                    "You can say stop, resume, go to sleep, guide mode, act mode, or quit skyclimb. I can also look at your screens: say circle that logo, point at the play button, or what is that on my second screen. Say add a word to teach me a name.",
                );
            }
            Ctl::Voice(on) => self.set_voice(on),
            Ctl::ClearScreen => {
                self.control.send("screen clear");
                self.set_status("Cleared");
            }
            Ctl::StopTask(n) => self.stop_one(n),
            Ctl::ShowAgain => {
                self.control.send("screen again");
                self.set_status("Showing it again");
            }
            Ctl::Sounds(on) => self.set_cues(on),
            Ctl::MicNumber(n) => {
                self.refresh_mics();
                if n <= self.mics.len() {
                    self.pick_mic(n);
                } else {
                    self.set_status(&format!("There is no microphone {n}"));
                    self.voice.note(&format!("There is no microphone {n}."));
                }
            }
            Ctl::MicDefault => self.use_mic(MicChoice::Default),
            Ctl::MicName(name) => {
                self.refresh_mics();
                match crate::audio::by_name(&name, &self.mics) {
                    Some(m) => {
                        let choice = MicChoice::Device {
                            id: m.id.clone(),
                            name: m.name.clone(),
                        };
                        self.use_mic(choice);
                    }
                    None => {
                        self.set_status(&format!("No single microphone matches \"{name}\""));
                        self.voice
                            .note("I did not find one microphone by that name. Say which microphone to hear the list.");
                    }
                }
            }
            Ctl::WhichMic => {
                self.refresh_mics();
                let using = self.capture.as_ref().map_or("no microphone".to_string(), |c| c.device.clone());
                let list: Vec<String> = self.mics.iter().enumerate().map(|(i, m)| format!("{} {}", i + 1, m.name)).collect();
                let line = format!("Using {using}. Microphones: {}.", list.join(", "));
                self.set_status(&line);
                self.voice.note(&line);
            }
        }
    }

    fn answer_approval(&mut self, yes: bool, how: &str) {
        if how == "popup" && self.approval.as_ref().is_some_and(|a| a.asked.elapsed() < TYPED_ANSWER_AFTER) {
            // A click that landed as the question appeared was meant for something else.
            return;
        }
        let Some(a) = self.approval.take() else { return };
        timing::event(
            "approval_answer",
            Instant::now(),
            json!({ "approved": yes, "how": how, "id": a.id }),
        );
        let id = self
            .control
            .send(format!("{} {} {}", if yes { "approve" } else { "deny" }, a.id, a.nonce));
        self.voice.stop();
        self.set_status(if yes { "Approved" } else { "Denied" });
        if let Some(mut d) = a.direct {
            // Our own key or scroll: retry it here with the approval, no model turn.
            if yes && (self.stopped.is_some() || self.mode_pending()) {
                // R5-6: stopped, or the mode is changing: the approved key is not sent.
                d.rec.path = "direct_held";
                d.rec.done = Some(Instant::now());
                d.rec.line = MODE_PENDING.into();
                self.finish(d.rec);
            } else if yes {
                let retry = control::with_approval(&d.cmd, &a.id);
                d.rec.path = "direct_approved";
                let cid = self.control.send(retry);
                self.directs.push((cid, d));
            } else {
                d.rec.path = "direct_denied";
                d.rec.done = Some(Instant::now());
                d.rec.line = "denied".into();
                self.finish(d.rec);
            }
            return;
        }
        self.answering = Some((id, yes, a.id));
    }

    /// "show me how ..." switches the engine to guide mode, "do it for me" back to act mode. Returns
    /// the control message id when a switch went out: the request that came with it waits for the
    /// engine's answer (R3-17).
    fn mode_switch(&mut self, text: &str) -> Option<u64> {
        let m = phrases::mode(text)?;
        if self.mode_pending() {
            // One switch at a time: the request then meets the pending switch in `dispatch`.
            return None;
        }
        let guide = m == phrases::Mode::Guide;
        if matches!(self.o.control, ControlChoice::None) {
            self.guide = guide;
            return None;
        }
        // While a guide runs, "do it for me" is a guide command (handled before this).
        let id = self.control.send(if guide { "mode guide" } else { "mode act" });
        timing::event("mode", Instant::now(), json!({ "guide": guide }));
        Some(id)
    }

    /// The engine answered a mode switch: the request that came with it runs now, or is dropped.
    fn on_mode_reply(&mut self, msg: &str, reply: &Result<String, String>, wait: ModeWait) {
        // R5-6: the answer must name the mode asked for.
        let ok = control::reply_ok(msg, reply) && reply.as_deref().is_ok_and(|r| r.trim() == msg);
        self.sync_blocked();
        if ok {
            self.guide = msg == "mode guide";
            match wait {
                ModeWait::Bare => self.set_status(if self.guide { "Guide mode: I show, you click" } else { "Act mode" }),
                ModeWait::Line(line, at, rec) => self.line_rest(&line, at, rec),
                ModeWait::Clause {
                    decision,
                    text,
                    cut,
                    speech_end,
                    stable_ms,
                    rec,
                } => self.clause_rest(decision, text, cut, speech_end, stable_ms, rec),
            }
            return;
        }
        let mut rec = match wait {
            ModeWait::Bare => {
                self.set_status("Mode switch not confirmed: the mode did not change");
                return;
            }
            ModeWait::Line(_, _, rec) | ModeWait::Clause { rec, .. } => rec,
        };
        rec.path = "mode_failed";
        rec.line = "not run: the mode switch was not confirmed".into();
        rec.done = Some(Instant::now());
        self.voice.error("I could not switch modes, so I did not do that.");
        self.set_status("Mode switch not confirmed: nothing was done");
        self.finish(rec);
    }

    fn guide_active(&self) -> bool {
        self.guide_run.as_ref().is_some_and(|g| !g.finished)
    }

    /// While a guide runs, a whole-utterance guide command goes to the engine's pipe (or is answered
    /// here: why, repeat). Returns true when the clause was used up.
    fn guide_clause(&mut self, text: &str, rec: &mut Rec) -> bool {
        if !self.guide_active() || matches!(self.o.control, ControlChoice::None) {
            return false;
        }
        let Some(cmd) = phrases::guide_command(text) else { return false };
        let now = Instant::now();
        if self.mode_pending() && matches!(cmd, phrases::GuideCmd::DoStep | phrases::GuideCmd::DoRest) {
            // R5-6: a guide step that acts waits for the mode change like everything else.
            rec.path = "mode_pending";
            rec.line = MODE_PENDING.into();
            rec.done = Some(now);
            self.voice.error("I'm still switching modes. Say that again in a moment.");
            self.finish(std::mem::take(rec));
            return true;
        }
        rec.path = "guide_command";
        rec.class = "guide";
        rec.fire = Some(now);
        timing::event("guide_command", now, json!({ "cmd": format!("{cmd:?}"), "text": text }));
        let (say, why) = self.guide_run.as_ref().map(|g| (g.say.clone(), g.why.clone())).unwrap_or_default();
        match cmd {
            phrases::GuideCmd::Why => {
                let line = why.unwrap_or_else(|| "It is the next step of what you asked for.".into());
                self.speak_guide(&line);
                rec.line = line;
            }
            phrases::GuideCmd::Repeat => {
                // The step's marks play again (engine) and its line is said again (here).
                self.control.send("guide repeat");
                self.speak_guide(&say);
                rec.line = say;
            }
            phrases::GuideCmd::Stop => {
                self.control.send("guide stop");
                // H2: a pending approval question is never cut off by guide speech handling.
                self.voice.stop_unless_asking();
                // R6-9: ending the guide cancels the model task (no emergency stop, so no resume
                // is needed afterwards). Bare "stop" still trips the engine STOP.
                if self.task_running() {
                    self.cancel_task("Guide ended");
                }
                rec.line = "guide stopped".into();
            }
            c => {
                let word = c.pipe_word().unwrap_or("status");
                self.voice.stop_unless_asking();
                self.control.send(format!("guide {word}"));
                rec.line = format!("guide {word}");
            }
        }
        rec.done = Some(Instant::now());
        self.set_status(&rec.line.clone());
        self.finish(std::mem::take(rec));
        true
    }

    /// Speaks a guide line and remembers it, so the engine hears `guide spoke-end` after it.
    fn speak_guide(&mut self, text: &str) {
        if let Some(id) = self.voice.guide(text) {
            self.spoken.insert(id, Spoken::Guide);
        }
    }

    /// An event of the engine's running guide: speak the step's line in time with its marks.
    fn on_guide(&mut self, v: Value, at: Instant) {
        match v.get("event").and_then(Value::as_str) {
            Some("approval") => return self.on_approval(&v, at),
            Some("approval_done") => return self.on_approval_done(&v, at),
            Some("engine_stopped") => return self.on_engine_stopped(v.get("generation").and_then(Value::as_u64).unwrap_or(0), at),
            Some("engine_resumed") => {
                // R4-5: only the resume of the stop we know of ends it here; an event from an
                // older stop (a newer one came since) changes nothing.
                let g = v.get("generation").and_then(Value::as_u64);
                timing::event("engine_resumed", at, json!({ "generation": g }));
                if g.is_some() && self.stopped.is_some() && self.stopped == g {
                    self.stopped = None;
                    self.set_status("Resumed");
                }
                return;
            }
            _ => {}
        }
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
        let (kind, id, text) = (s("event"), s("guide"), s("text"));
        timing::event(
            "guide_event",
            at,
            json!({ "event": kind, "guide": id, "step": n("step"), "of": n("of"), "wall": n("wall"), "say": v.get("say"), "text": text }),
        );
        if kind == "preview" {
            return;
        }
        let g = self.guide_run.get_or_insert_with(GuideRun::default);
        if g.id != id {
            *g = GuideRun {
                id: id.clone(),
                ..GuideRun::default()
            };
        }
        g.of = n("of");
        let line = match kind.as_str() {
            "step" => {
                g.step = n("step");
                g.say = v
                    .get("say")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_else(|| text.clone());
                g.why = v.get("why").and_then(Value::as_str).map(String::from);
                // A new step supersedes whatever of ours is still being said, never an approval
                // question (R3-12).
                self.voice.stop_unless_asking();
                Some(g.say.clone())
            }
            "idle" => Some("Need a hand? Say do this step for me, or repeat.".to_string()),
            "wrong" | "missing" | "disabled" => Some(crate::speech::short(&text, 14)),
            "finished" => {
                g.finished = true;
                Some("That's it, all done.".to_string())
            }
            "stopped" => {
                g.finished = true;
                None
            }
            _ => None,
        };
        let ui = match kind.as_str() {
            "step" => format!(
                "Step {} of {}: {}",
                n("step"),
                n("of"),
                self.guide_run.as_ref().map_or("", |g| g.say.as_str())
            ),
            _ => text.clone(),
        };
        self.set_status(&ui);
        if let Some(l) = line {
            self.speak_guide(&l);
        }
        // The mode stays what the user set: a guide that ends, stops or is replaced does not switch
        // the engine to act mode. Only the user's "do it for me" does.
    }

    /// A stop the engine reports (its hotkey, Esc twice, another engine, or ours). One we did not
    /// send ends our own work here too: the model turn, speech, queued messages.
    fn on_engine_stopped(&mut self, generation: u64, at: Instant) {
        timing::event(
            "engine_stopped",
            at,
            json!({ "generation": generation, "ours": self.stopped.is_some() }),
        );
        if self.stopped.is_none() {
            self.control.purge();
            self.cancel_local("Stopped");
            cues::play(Cue::Stopped);
        }
        // R4-5: a newer stop while stopped moves the generation on, so a resume for the older
        // one is refused; an older event never moves it back.
        if generation > 0 && self.stopped.is_none_or(|g| generation > g) {
            self.stopped = Some(generation);
        } else if self.stopped.is_none() {
            self.stopped = Some(0);
        }
    }

    /// The engine asks for approval. Only the engine's fields make up the question.
    fn on_approval(&mut self, v: &Value, at: Instant) {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let (id, nonce) = (s("id"), s("nonce"));
        if id.is_empty() || nonce.is_empty() {
            return;
        }
        let left = v.get("expires").and_then(Value::as_u64).map_or(Duration::from_secs(60), |e| {
            Duration::from_millis(e.saturating_sub(wall_ms(Instant::now())))
        });
        let question = crate::brain::approval_question(v);
        timing::event(
            "approval_asked",
            at,
            json!({ "id": id, "op": s("op"), "expires_in_ms": left.as_millis() as u64 }),
        );
        self.early_answer = None;
        cues::play(Cue::NeedsYou);
        // V-1b: a spoken yes carries this code. It is said with the question only when replies are
        // on and no other program plays sound; it is always on the card. At the owner's levels
        // that drop it (Only the dangerous ones without "Careful while audio plays", and bypass)
        // a plain yes answers.
        let code = if self.code_needed() { self.new_code() } else { String::new() };
        // An enrolled voice: the answer is asked for in words long enough to recognise; the code
        // is shown only if that answer is not recognised. The model loads while the question plays.
        let voice_first = self.verifier().is_some_and(|v| v.preload().is_ok());
        let said_q = if voice_first {
            format!("{question} Say yes, please go ahead.")
        } else if self.may_say_code() && !code.is_empty() {
            format!("{question} Say yes, {}.", phrases::code_words(&code))
        } else {
            question.clone()
        };
        let utt = self.voice.ask(&said_q);
        self.set_status(&question);
        if utt.is_none() {
            self.set_status(&format!("{question} ({NOT_SAID})"));
        }
        let now = Instant::now();
        let direct = self
            .held_directs
            .iter()
            .position(|(q, _)| *q == id)
            .map(|i| self.held_directs.remove(i).1)
            .or_else(|| self.approval.as_mut().filter(|a| a.id == id).and_then(|a| a.direct.take()));
        self.approval = Some(Approval {
            id,
            nonce,
            question,
            verb: crate::brain::approval_verb(v),
            asked: now,
            expires: now + left,
            total: left,
            // Speech off or cut off: the question was never said in full, so no spoken answer counts;
            // the pop-up's buttons, the approval keys and typed answers still do.
            said: None,
            utt,
            direct,
            code,
            voice_first,
        });
    }

    /// A request is no longer waiting: answered on screen, by us, or revoked by a stop.
    fn on_approval_done(&mut self, v: &Value, at: Instant) {
        let id = v.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let state = v.get("state").and_then(Value::as_str).unwrap_or("").to_string();
        if !self.approval.as_ref().is_some_and(|a| a.id == id) {
            return;
        }
        let a = self.approval.take().expect("approval");
        timing::event("approval_answer", at, json!({ "how": "screen", "id": a.id, "state": state }));
        self.voice.stop();
        let yes = state == "approved";
        if let Some(mut d) = a.direct {
            if yes && (self.stopped.is_some() || self.mode_pending()) {
                // R5-6: stopped, or the mode is changing: the approved key is not sent.
                d.rec.path = "direct_held";
                d.rec.done = Some(Instant::now());
                d.rec.line = MODE_PENDING.into();
                self.finish(d.rec);
            } else if yes {
                let retry = control::with_approval(&d.cmd, &a.id);
                d.rec.path = "direct_approved";
                let cid = self.control.send(retry);
                self.directs.push((cid, d));
            } else {
                d.rec.done = Some(at);
                d.rec.line = format!("not approved ({state})");
                self.finish(d.rec);
            }
            return;
        }
        if state == "revoked" {
            self.set_status("Stopped");
            return;
        }
        let rec = Rec {
            path: "approval_screen",
            fire: Some(at),
            ..Rec::default()
        };
        let text = if yes {
            format!("The user approved {} on screen. Retry that step with approval \"{}\".", a.id, a.id)
        } else {
            format!(
                "The user did not approve {} (answered on screen). Leave it and say so in a few words.",
                a.id
            )
        };
        self.send_now(text, None, rec);
    }

    /// Speaks the model's answer. An answer that walks through numbered places ("1. ... 2. ...")
    /// is said part by part, and each part lights its numbered mark (`light N`) as it starts.
    fn speak_answer(&mut self, text: &str) {
        let parts = numbered_parts(text);
        if parts.len() >= 2 {
            for (n, p) in parts {
                if let Some(id) = self.voice.guide(&crate::speech::short(&p, 20)) {
                    self.spoken.insert(id, Spoken::Light(n));
                }
            }
            return;
        }
        if let Some(id) = self.voice.reply(text, true) {
            self.spoken.insert(id, Spoken::Guide);
        }
    }

    /// The user asked to resume: the resume names the stop it ends, so one for an older stop does
    /// nothing. R4-4: it goes out only with a stop generation the engine already told us; with
    /// none yet, nothing is sent and the user is asked to say it again (no deferred resume).
    fn resume_engine(&mut self) -> bool {
        let Some(g) = self.stopped else { return false };
        if g == 0 {
            return false;
        }
        self.control.send(format!("resume g{g}"));
        true
    }

    /// While the engine is stopped, a clause either resumes it (a clear resume phrase) or gets a
    /// short answer that skyclimb is stopped. True when the clause was used up here.
    fn while_stopped(&mut self, text: &str, rec: &mut Rec) -> bool {
        if self.stopped.is_none() || intent::classify(text) == Intent::Stop {
            return false;
        }
        rec.fire = Some(Instant::now());
        // V-1b: a spoken resume carries the code shown on the bar, unless the speaker is trusted.
        let code = self.resume_code();
        let (rest, said) = phrases::take_code(text, &code);
        let waited = self
            .code_wait
            .as_ref()
            .is_some_and(|(f, t)| *f == CodeFor::Resume && t.elapsed() < CODE_WAIT);
        let coded = said == phrases::CodeSaid::Right && (phrases::resume(&rest) || (waited && code_only(&rest)));
        if coded {
            self.code_wait = None;
        }
        if (phrases::resume(text) && !self.trusted()) || (phrases::resume(&rest) && !coded) {
            rec.path = "resume_no_code";
            rec.line = "not resumed: a spoken resume needs the code on the bar".into();
            self.code_wait = Some((CodeFor::Resume, Instant::now()));
            let shown = spaced(&code);
            self.set_status(&format!("Say \u{201c}resume, {shown}\u{201d}, or click Resume"));
            if self.may_say_code() {
                self.voice
                    .note(&format!("To carry on, say resume, {}.", phrases::code_words(&code)));
            }
        } else if coded || phrases::resume(text) {
            rec.path = "resume";
            if self.resume_engine() {
                rec.line = "resume sent".into();
                self.set_status("Resuming");
            } else {
                rec.line = "not sent: the stop is not confirmed yet".into();
                self.set_status("The stop is not confirmed yet: say resume again in a moment");
            }
        } else {
            rec.path = "stopped";
            rec.line = "not run: stopped".into();
            self.voice.error(SPOKEN_STOPPED);
            self.set_status(STOPPED_REPLY);
        }
        rec.done = Some(Instant::now());
        self.finish(std::mem::take(rec));
        true
    }

    /// Sends a key press or scroll straight to the engine.
    fn send_direct(&mut self, mut d: Direct) {
        if self.mode_pending() {
            d.rec.done = Some(Instant::now());
            d.rec.line = MODE_PENDING.into();
            self.set_status(MODE_PENDING);
            self.finish(d.rec);
            return;
        }
        let id = self.control.send(d.cmd.clone());
        self.directs.push((id, d));
    }

    /// The engine answered a direct command.
    fn on_direct_reply(&mut self, mut d: Direct, reply: Result<String, String>, at: Instant) {
        // R3-14: the message went out but no whole reply came back: the engine may have done it.
        // R4-9: a reply that is not the engine's typed direct reply is unknown too (refusals of
        // the message itself excepted: those come before anything runs).
        let unanswered = match &reply {
            Err(e) => control::delivery_unknown(e),
            Ok(r) => {
                control::status_code(r).is_none()
                    && !(r.starts_with("refused") || r.starts_with("bad ") || r.starts_with("unknown message"))
            }
        };
        let raw = reply.unwrap_or_else(|e| format!("error: {e}"));
        let code = control::status_code(&raw).map(str::to_string);
        let r = control::status_text(&raw).to_string();
        // R5-10: a status word this pop-up does not know may mean anything, so it is unknown too.
        let known = code.as_deref().is_none_or(control::known_status);
        if unanswered || !known || code.as_deref() == Some("unknown") {
            // It may or may not have happened: said so, never retried, never handed to the model.
            timing::event(
                "direct_done",
                at,
                json!({ "cmd": control::command_word(&d.cmd), "ok": false, "status": "unknown" }),
            );
            d.rec.done = Some(at);
            d.rec.line = r.clone();
            self.voice
                .error("I'm not sure that went through. Please have a look at the screen.");
            self.set_status(&format!("unknown: {r}"));
            self.finish(d.rec);
            return;
        }
        if code.as_deref() == Some("foreground") {
            // Another window came to the front after the user spoke: the command is over. It is
            // never handed to the model, which would act on whatever window is in front now.
            timing::event(
                "direct_done",
                at,
                json!({ "cmd": control::command_word(&d.cmd), "ok": false, "status": "foreground" }),
            );
            d.rec.done = Some(at);
            d.rec.line = r.clone();
            self.voice.error("Another window came to the front, so I did not do that.");
            self.set_status(&r);
            self.finish(d.rec);
            return;
        }
        if let Some(aid) = needs_approval_id(&r) {
            // The question itself comes as the engine's `approval` event (either order).
            timing::event("approval_direct", at, json!({ "id": aid }));
            match self.approval.as_mut() {
                Some(a) if a.id == aid => a.direct = Some(d),
                _ => self.held_directs.push((aid, d)),
            }
            return;
        }
        let launched = d.cmd.starts_with("launch ") && r.contains("launched");
        let ok = match code.as_deref() {
            Some(c) => c == "ok",
            None => {
                launched || r.starts_with("VERIFIED") || r.starts_with("DONE") || r.contains(" verified ") || r.contains(" dispatched ")
            }
        };
        // `reply` reaches only an in-process observer (end-to-end runs); the log keeps cmd and ok.
        timing::event(
            "direct_done",
            at,
            json!({ "cmd": control::command_word(&d.cmd), "ok": ok, "reply": r }),
        );
        if ok {
            d.rec.done = Some(at);
            d.rec.line = if d.instruction.is_empty() {
                control::command_word(&d.cmd)
            } else {
                d.cmd.clone()
            };
            self.n.instant += 1;
            self.commands.voice_done(&d.cmd, true);
            if d.instruction.is_empty() {
                // A voice operation: its own short words ("hints shown: 12 in w1"), never the
                // typed text or the field's contents the engine reads back.
                let line = if d.cmd.starts_with("type ") {
                    "Typed".to_string()
                } else if d.cmd.starts_with("erase ") {
                    "Scratched that".to_string()
                } else {
                    r.split(" / ").next().unwrap_or("").to_string()
                };
                if self.ui_set.eyes_free {
                    // Eyes-free: how many numbers are up, said aloud ("hints shown: 12 in w1").
                    if let Some(n) = line
                        .strip_prefix("hints shown: ")
                        .and_then(|r| r.split_whitespace().next())
                        .and_then(|n| n.parse::<usize>().ok())
                    {
                        self.voice.note(&format!("I've put {n} numbers on the screen."));
                    } else if line.starts_with("grid shown") {
                        self.voice.note("I've put a grid on the screen.");
                    }
                }
                self.set_status(&line);
            } else {
                self.set_status(&d.cmd.clone());
            }
            self.finish(d.rec);
            return;
        }
        // R5-10: a typed reply decides on its word alone; only `failed` and `busy` (nothing ran) go
        // to the model. A refusal because the pop-up itself was in front is final too: the model would
        // act on whatever window it found instead of the one the user meant.
        // Voice operations (numbers, grid, dictation) have no model fallback: empty instruction.
        let terminal = d.instruction.is_empty()
            || match code.as_deref() {
                Some(c) => !control::falls_back(c),
                None => r.starts_with("refused") || r.contains("guide mode:") || r.contains("not approved") || r.contains("STOPPED"),
            };
        self.commands.voice_done(&d.cmd, false);
        if terminal {
            // The engine refused on purpose: say so, do not hand it to the model.
            d.rec.done = Some(at);
            d.rec.line = r.clone();
            // The engine's own words are for the screen; the ear gets a plain sentence.
            self.voice.error(SPOKEN_REFUSED);
            self.set_status(&r);
            self.finish(d.rec);
            return;
        }
        // The engine could not do it (pipe gone, nothing scrolls, busy): the model can look.
        d.rec.path = "direct_fallback";
        let msg = format!("Pre-parsed: {}. (The user said: \"{}\")", d.instruction, d.text);
        self.send_now(msg, d.rec.speech_end, d.rec);
    }

    fn on_clause(&mut self, text: String, cut: Cut, speech_end: Option<Instant>, stable_ms: Option<f64>, mut rec: Rec) {
        let now = Instant::now();
        self.clause_trust = if self.voiceid_on() { self.speaker_trusted() } else { None };
        // The wake phrase that woke us is not part of the request.
        let text = match self.wake.strip.take() {
            Some(p) => strip_phrase(&text, &p),
            None => text,
        };
        // V-1c: "Sky, ..." is addressed. The address word goes before anything reads the words.
        let (text, addressed) = match phrases::addressed(&text) {
            Some(rest) => (rest, true),
            None => (text, false),
        };
        let gate = if addressed { None } else { self.need_address() };
        let stop_words = intent::classify(&text) == Intent::Stop;
        // "type ..." while our settings window is in front fills its focused text field: the one
        // case of skyclimb typing into its own window, plain text only, never through the engine.
        if !stop_words
            && let Some(h) = self.popup.as_ref().and_then(|p| p.settings_window()).filter(|h| h.is_foreground())
            && let Some(rest) = settings_dictation(&text)
        {
            h.type_text(rest);
            timing::event("settings_dictation", now, json!({}));
            rec.path = "settings_type";
            rec.done = Some(now);
            self.finish(rec);
            return;
        }
        // "Spell that", then the letters.
        if !stop_words
            && self.spell_wait.take().is_some_and(|t| now < t)
            && let Some(word) = skyclimb_vocab::spelled(&text)
        {
            rec.path = "spelled";
            rec.done = Some(now);
            self.spell(word);
            self.finish(rec);
            return;
        }
        if !stop_words && phrases::control(&text).is_none() {
            self.last_clause = Some((text.clone(), now, false));
        }
        if let Some(why) = gate
            && self.o.instant
            && self.commands.dictating()
            && !stop_words
            && !matches!(
                text.trim().to_lowercase().trim_end_matches(['.', '!']),
                "stop dictating" | "stop dictation"
            )
            && self.approval.is_none()
        {
            // Dictated words without "Sky" are not even read: nothing is typed, and nothing is
            // remembered for "scratch that".
            self.holding = false;
            if let Some(b) = self.backend.as_mut() {
                b.hold_open(0);
            }
            self.commands.drop_pending();
            self.ignore_unaddressed(why, rec);
            return;
        }
        // Instant commands always settle, even when the clause is used up below.
        self.commands.quiet = gate == Some("address");
        let decision = if self.o.instant {
            let silence = self.backend.as_ref().map_or(0, |b| b.silence_ms());
            self.commands.clause_end(&text, silence, now)
        } else {
            Some(Decision::Model)
        };
        self.commands.quiet = false;
        self.holding = false;
        if let Some(b) = self.backend.as_mut() {
            b.hold_open(0);
        }
        // Why this clause went where it did (text only with --debug-transcripts; the log is local).
        timing::event(
            "route",
            now,
            json!({
                "route": route_name(decision.as_ref()),
                "addressed": addressed,
                "gate": gate.unwrap_or(""),
                "instant": self.o.instant,
                "text": text,
                "ramble": self.commands.grammar_text(),
            }),
        );
        if let Some(why) = gate
            && !self.gate_allows(why, decision.as_ref(), &text, stop_words)
        {
            self.commands.drop_pending();
            self.ignore_unaddressed(why, rec);
            return;
        }
        // V-12: the settings window's confirm code, said aloud ("confirm 4 7 2"). The code is on
        // screen only (the window is kept out of captures), so saying it is bound to that row.
        if cut != Cut::Joiner
            && !self.after_joiner
            && skyclimb_ui::confirm::spoken_digits(&text).is_some()
            && text.trim_start().to_lowercase().starts_with("confirm")
            && let Some(h) = self.popup.as_ref().and_then(|p| p.settings_window()).filter(|h| h.is_open())
        {
            h.spoken(text.clone());
            rec.path = "settings_confirm";
            rec.fire = Some(now);
            rec.done = Some(now);
            self.finish(rec);
            return;
        }
        // V-1, V-9: a spoken switch to act mode carries its code ("act mode, 4 7").
        if self.challenge.as_ref().is_some_and(|c| c.until <= now) {
            self.challenge = None;
        }
        if let Some(ch) = &self.challenge {
            let (rest, said) = phrases::take_code(&text, &ch.code);
            let act = phrases::mode(&rest) == Some(phrases::Mode::Act)
                || phrases::control(&rest) == Some(Ctl::Mode(false))
                || phrases::answer(&rest) == Answer::Yes
                || code_only(&rest);
            if ch.what == ChallengeFor::ActMode && said == phrases::CodeSaid::Right && act {
                self.challenge = None;
                rec.path = "act_mode";
                rec.fire = Some(now);
                self.mode_request(false);
                rec.done = Some(Instant::now());
                self.finish(rec);
                return;
            }
        }
        if self.guide
            && !self.guide_active()
            && self.approval.is_none()
            && phrases::mode(&text) == Some(phrases::Mode::Act)
            && !self.trusted()
        {
            self.ask_act_code();
            rec.path = "act_mode_code";
            rec.line = "act mode waits for its code".into();
            rec.done = Some(Instant::now());
            self.finish(rec);
            return;
        }
        // Dictated words are typed, never read as a pop-up command.
        let dictated = matches!(decision, Some(Decision::Direct { class: "dictation", .. }));
        if cut != Cut::Joiner
            && !self.after_joiner
            && !dictated
            && !matches!(decision, Some(Decision::Stop))
            && self.control_clause(&text, &mut rec)
        {
            return;
        }
        if self.approval.is_some() {
            // Local window commands still work; everything else waits for the answer.
            match decision {
                Some(d @ Decision::Local { .. }) => self.apply_decision(d, text, cut, speech_end, stable_ms, rec),
                _ if cut == Cut::Joiner => {
                    // Part of a longer utterance: never an answer on its own.
                    timing::event("approval_unclear", now, json!({ "text": text, "joiner": true }));
                    rec.path = "approval_unclear";
                    rec.line = "left pending".into();
                    self.finish(rec);
                }
                _ if self.clause_early && intent::classify(&text) != Intent::Stop => {
                    // Words from a cloud partial: the committed transcript decides, not these.
                    timing::event("approval_early_partial", now, json!({}));
                    rec.text = text;
                    self.early_answer = Some(rec);
                }
                _ => {
                    let _ = self.approval_clause(&text, &mut rec, false);
                }
            }
            return;
        }
        if !matches!(decision, Some(Decision::Stop)) && self.while_stopped(&text, &mut rec) {
            return;
        }
        if self.guide_clause(&text, &mut rec) {
            return;
        }
        if !self.queue.is_empty()
            && let Some(q) = phrases::queue_command(&text)
        {
            self.queue_command(q, rec);
            return;
        }
        let _ = now;
        if let Some(id) = self.mode_switch(&text) {
            self.mode_wait = Some((
                id,
                ModeWait::Clause {
                    decision,
                    text,
                    cut,
                    speech_end,
                    stable_ms,
                    rec,
                },
            ));
            return;
        }
        self.clause_rest(decision, text, cut, speech_end, stable_ms, rec);
    }

    /// V-1c: whether a clause without "Sky" in front may go on while it must be addressed. Stop
    /// always may; so may answers, a resume and a code reply (each needs its own code). While
    /// another program plays sound, reversible things may too: window layouts already done here,
    /// scrolling, the pop-up's own commands and guide navigation.
    fn gate_allows(&self, why: &str, decision: Option<&Decision>, text: &str, stop: bool) -> bool {
        if stop || matches!(decision, Some(Decision::Stop)) {
            return true;
        }
        if self.approval.is_some() || self.stopped.is_some() || self.challenge.is_some() {
            return true;
        }
        if why != "audio" {
            return false;
        }
        if skyclimb_ui::confirm::spoken_digits(text).is_some() {
            return true;
        }
        // While other audio plays only typing is held back (words from a video would be typed).
        // Everything else goes on: reversible commands, questions and requests to the model, whose
        // consequential steps still stop at the engine's approval question.
        !matches!(decision, Some(Decision::Direct { class: "dictation", .. }))
    }

    /// A clause that needed "Sky" in front and did not have it: dropped, with a quiet note on the
    /// bar (nothing is said).
    fn ignore_unaddressed(&mut self, why: &'static str, mut rec: Rec) {
        let now = Instant::now();
        let source = if why == "audio" { self.other.source() } else { String::new() };
        timing::event(
            "ignored_unaddressed",
            now,
            json!({ "why": why, "source": source, "text": rec.text }),
        );
        rec.path = "ignored_unaddressed";
        rec.line = format!("ignored: needs \u{201c}Sky\u{201d} in front ({why})");
        rec.done = Some(now);
        // Never dropped silently: the bar shows what was heard and why it was not used.
        let heard = crate::speech::short(&rec.text, 8);
        let playing = match source.trim_end_matches(".exe") {
            "" => "something else is playing".to_string(),
            s => format!("{s} is playing"),
        };
        self.set_status(&if why == "audio" {
            format!("Heard \u{201c}{heard}\u{201d}: say \u{201c}Sky\u{201d} first, {playing}")
        } else {
            format!("Heard \u{201c}{heard}\u{201d}: say \u{201c}Sky\u{201d} first to use it")
        });
        self.finish(rec);
    }

    /// V-1, V-9: asks for the code that a spoken switch to act mode needs.
    fn ask_act_code(&mut self) {
        // Asked again while the last code still stands: the same code, so digits said after a
        // pause still fit.
        let code = match &self.challenge {
            Some(c) if c.what == ChallengeFor::ActMode && c.until > Instant::now() => c.code.clone(),
            _ => self.new_code(),
        };
        let shown = spaced(&code);
        self.challenge = Some(Challenge {
            what: ChallengeFor::ActMode,
            code: code.clone(),
            until: Instant::now() + CHALLENGE_FOR,
        });
        timing::event("act_mode_code", Instant::now(), json!({}));
        self.set_status(&format!(
            "Say \u{201c}act mode, {shown}\u{201d} to let skyclimb act, or use the mode button"
        ));
        if self.may_say_code() {
            self.voice.note(&format!("Say act mode, {}.", phrases::code_words(&code)));
        }
    }

    fn clause_rest(
        &mut self,
        decision: Option<Decision>,
        text: String,
        cut: Cut,
        speech_end: Option<Instant>,
        stable_ms: Option<f64>,
        rec: Rec,
    ) {
        match decision {
            Some(d) => self.apply_decision(d, text, cut, speech_end, stable_ms, rec),
            None => {
                self.finalizing = Some(Finalizing {
                    text,
                    cut,
                    speech_end,
                    stable_ms,
                    rec,
                })
            }
        }
    }

    fn apply_decision(&mut self, d: Decision, text: String, cut: Cut, speech_end: Option<Instant>, stable_ms: Option<f64>, mut rec: Rec) {
        let now = Instant::now();
        match d {
            Decision::Popup(p) => {
                rec.class = "control";
                rec.path = "control";
                rec.fire.get_or_insert(now);
                let c = match p {
                    PopupCmd::Control(a) => popup_ctl(a, &text),
                    PopupCmd::Microphone(name) => Ctl::MicName(name),
                    PopupCmd::NotYet(what) => Ctl::NotYet(what),
                    PopupCmd::Settings(section) => Ctl::Settings(section),
                };
                timing::event("control_intent", now, json!({ "cmd": format!("{c:?}") }));
                rec.line = format!("{c:?}");
                self.do_ctl(c);
                rec.done = Some(Instant::now());
                self.finish(rec);
            }
            Decision::Local { line, class, ok } => {
                if class != "speculated" {
                    rec.class = class;
                    rec.fire.get_or_insert(now);
                    rec.done = Some(Instant::now());
                    rec.path = "instant";
                    timing::event(
                        "intent_fired",
                        now,
                        json!({ "class": class, "how": "final", "ok": ok, "text": line }),
                    );
                } else {
                    rec.path = "instant_early";
                }
                if ok {
                    self.n.instant += 1;
                } else {
                    // The line is for the screen; the ear gets a plain sentence.
                    self.voice.error(SPOKEN_FAILED);
                }
                rec.line = line.clone();
                self.set_status(&line);
                self.finish(rec);
            }
            Decision::Engine { instruction, class } => {
                self.n.preparsed += 1;
                rec.class = class;
                rec.path = "pre_parsed";
                rec.preparsed = true;
                rec.fire = Some(now);
                timing::event(
                    "intent_fired",
                    now,
                    json!({ "class": class, "how": "pre_parsed", "text": instruction }),
                );
                self.read_back(&text);
                let msg = format!("Pre-parsed: {instruction}. (The user said: \"{text}\")");
                self.send_now(msg, speech_end, rec);
            }
            Decision::Direct { cmd, instruction, class } => {
                rec.class = class;
                rec.fire = Some(now);
                timing::event("intent_fired", now, json!({ "class": class, "how": "direct", "text": cmd }));
                if matches!(self.o.control, ControlChoice::None) {
                    // No engine link: the model does it.
                    self.n.preparsed += 1;
                    rec.path = "pre_parsed";
                    rec.preparsed = true;
                    let msg = format!("Pre-parsed: {instruction}. (The user said: \"{text}\")");
                    self.send_now(msg, speech_end, rec);
                } else {
                    rec.path = "direct";
                    rec.speech_end = rec.speech_end.or(speech_end);
                    self.send_direct(Direct {
                        cmd,
                        instruction,
                        text,
                        rec,
                    });
                }
            }
            Decision::Handoff { message, class } => {
                rec.class = class;
                rec.path = "handoff";
                timing::event("handoff", now, json!({ "class": class, "text": message }));
                self.read_back(&text);
                self.send_now(message, speech_end, rec);
            }
            Decision::Stop => {
                self.n.stops += 1;
                self.note_premature("stop");
                rec.path = "stop";
                rec.class = "control";
                rec.fire = Some(now);
                timing::event(
                    "stop_local",
                    now,
                    json!({ "since_speech_end_ms": speech_end.map(|e| ms_between(e, now)) }),
                );
                self.cancel("Stopped");
                rec.done = Some(Instant::now());
                self.finish(rec);
            }
            Decision::Model => self.model_clause(text, cut, speech_end, stable_ms, rec),
        }
    }

    /// The clause goes to the model as spoken: local stop and correction rules, then the gate.
    fn model_clause(&mut self, text: String, cut: Cut, speech_end: Option<Instant>, stable_ms: Option<f64>, mut rec: Rec) {
        let now = Instant::now();
        match intent::classify(&text) {
            Intent::Stop => {
                self.n.stops += 1;
                self.note_premature("stop");
                rec.path = "stop";
                rec.class = "control";
                rec.fire = Some(now);
                timing::event(
                    "stop_local",
                    now,
                    json!({ "since_speech_end_ms": speech_end.map(|e| ms_between(e, now)) }),
                );
                if self.o.console_transcripts {
                    eprintln!("[stop]    handled locally");
                }
                self.cancel("Stopped");
                rec.done = Some(Instant::now());
                self.finish(rec);
            }
            Intent::Correction(rest) => {
                self.n.corrections += 1;
                self.note_premature("correction");
                // R3-2: a correction ends only the model turn we started and what the engine runs
                // for it. It is no emergency stop: a stop already set stays set and still needs
                // the user's resume, and the corrected request then waits like any other.
                self.cancel_task("Correcting");
                rec.path = "model";
                self.offer(format!("Correction: {rest}"), cut, speech_end, stable_ms, rec);
            }
            Intent::Command(t) => {
                rec.path = "model";
                // A rambling request goes as ramble's condensed reading (the words as heard ride
                // along when a repair changed them).
                let t = self.commands.model_text(t);
                self.read_back(&t);
                self.offer(t, cut, speech_end, stable_ms, rec);
            }
        }
    }

    fn offer(&mut self, text: String, cut: Cut, speech_end: Option<Instant>, stable_ms: Option<f64>, rec: Rec) {
        let now = Instant::now();
        self.gated.push_back(rec);
        let (released, hold) = self.gate.offer(text, cut, speech_end, stable_ms, now);
        if let Some(h) = hold {
            self.n.held += 1;
            timing::event("clause_held", now, json!({ "reason": h.as_str() }));
            if self.o.console_transcripts {
                eprintln!("[held]    {} (waits for more speech or a longer pause)", h.as_str());
            }
        }
        for r in released {
            self.release(r);
        }
    }

    fn release_all(&mut self, now: Instant) {
        for r in self.gate.flush(now) {
            self.release(r);
        }
    }

    /// The gate released a clause: ask the engine what is under the pointer first when the
    /// clause points at something.
    fn release(&mut self, r: Released) {
        let at = self
            .point_at
            .iter()
            .position(|(t, _)| r.text.contains(t.as_str()) || t.contains(r.text.as_str()))
            .map(|i| self.point_at.remove(i).1);
        if let Some(ms) = at
            && !matches!(self.o.control, ControlChoice::None)
            && self.pointing.is_none()
        {
            let id = self.control.send(format!("point {ms}"));
            self.pointing = Some(Pointing {
                control_id: id,
                released: r,
                deadline: Instant::now() + POINT_WAIT,
            });
            return;
        }
        self.release_now(r, None);
    }

    fn release_now(&mut self, r: Released, pointed: Option<String>) {
        let now = Instant::now();
        self.n.released += 1;
        self.last_release = Some(now);
        let since_end = r.speech_end.map(|e| ms_between(e, now));
        let mut rec = self.gated.pop_front().unwrap_or_default();
        // Merged clauses: the earlier records go with this one.
        while self.gated.len() > self.gate_held_count() {
            self.gated.pop_front();
        }
        timing::event(
            "clause_released",
            now,
            json!({ "signal": r.signal, "held": r.held.map(|h| h.as_str()), "held_ms": r.held_ms, "since_speech_end_ms": since_end, "pointed": pointed.is_some(), "text": r.text }),
        );
        if self.o.console_transcripts {
            eprintln!(
                "[release] {}    ({}, {} ms after the last word)",
                r.text,
                r.signal,
                since_end.map_or("-".into(), |v| format!("{v:.0}"))
            );
        }
        let text = match pointed {
            Some(p) => format!("{} (Pointing at: {p})", r.text),
            None => r.text,
        };
        rec.speech_end = rec.speech_end.or(r.speech_end);
        self.dispatch(text, r.speech_end, rec, false);
    }

    fn gate_held_count(&self) -> usize {
        usize::from(self.gate.has_held())
    }

    /// Bypasses the gate (pre-parsed commands and handoffs are complete by construction).
    fn send_now(&mut self, text: String, speech_end: Option<Instant>, rec: Rec) {
        self.reveal_bar();
        self.n.released += 1;
        self.last_release = Some(Instant::now());
        if let Some(lc) = self.last_clause.as_mut()
            && lc.1.elapsed() < Duration::from_secs(10)
        {
            lc.2 = true;
        }
        self.dispatch(text, speech_end, rec, true);
    }

    /// A mode switch is waiting for the engine's answer (R4-13): no task goes out meanwhile.
    fn mode_pending(&self) -> bool {
        self.mode_wait.is_some() || self.mode_orphan.is_some()
    }

    /// Sends a clause to the model, or queues it when it is a new task said while another runs.
    fn dispatch(&mut self, text: String, speech_end: Option<Instant>, mut rec: Rec, direct: bool) {
        if self.mode_pending() {
            timing::event("mode_pending", Instant::now(), json!({}));
            rec.line = MODE_PENDING.into();
            rec.done = Some(Instant::now());
            self.voice.error("I'm still switching modes. Say that again in a moment.");
            self.set_status(MODE_PENDING);
            self.finish(rec);
            return;
        }
        // Tasks side by side (when on): independent work goes to a session of its own, a follow-up
        // to its task's session; everything else takes the first session's path below.
        if !direct && self.route_apart(&text, &mut rec) {
            return;
        }
        // Model routing: a plain one-step request goes to the warm quick-model session.
        if !direct && self.route_quick(&text, &mut rec) {
            return;
        }
        let running_since = self.clauses.iter().filter(|c| !c.done).filter_map(|c| c.sent).max();
        let new_task = !direct
            && self.task_running()
            && running_since.is_some_and(|s| s.elapsed() >= NEW_TASK_GAP)
            && !phrases::continues(&text)
            && !text.starts_with("Correction:");
        if new_task {
            self.n.queued += 1;
            let id = self.control.send(format!("queue add {text}"));
            self.queue_adds.push((id, text.clone()));
            self.queue.push_back((None, text.clone()));
            // Shown, never said: status words are not spoken.
            self.set_status(&format!("Queued ({} waiting)", self.queue.len()));
            rec.path = "queued";
            rec.fire = Some(Instant::now());
            rec.done = rec.fire;
            timing::event("queued", Instant::now(), json!({ "waiting": self.queue.len(), "text": text }));
            self.finish(rec);
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.send(Clause {
            id,
            text,
            stable: Instant::now(),
            speech_end,
            sent: None,
            took: None,
            first_tool: false,
            done: false,
            rec,
            qid: None,
        });
    }

    /// The engine's control pipe when screen reading is on.
    fn screen_pipe(&self) -> Option<String> {
        match &self.o.control {
            ControlChoice::Pipe(name) if self.ui_set.screen_reading => Some(name.clone()),
            _ => None,
        }
    }

    /// The text for the main session: the words, then the screen block asked for at clause start
    /// (waited for briefly). Only its size and timing are logged.
    fn with_screen(&mut self, words: &str) -> String {
        if self.screen_pipe().is_none() {
            return words.to_string();
        }
        let b = self.screen.take(SCREEN_WAIT);
        let (tokens, took, empty, got) = match &b {
            Some(b) => (b.text.len() / 4, b.took.as_micros() as u64, b.empty, true),
            None => (0, 0, false, false),
        };
        let out = self.screen.for_main(words, b);
        timing::event(
            "screen_block",
            Instant::now(),
            json!({ "got": got, "tokens_est": tokens, "fetch_us": took, "empty": empty, "added": out.len() > words.len() }),
        );
        out
    }

    fn send(&mut self, mut c: Clause) {
        let to_model = self.with_screen(&c.text);
        let Some(b) = self.brain.as_mut() else {
            if !self.o.console_transcripts {
                self.set_status(&format!("Heard: {}", c.text));
            }
            c.rec.line = "no session (--no-brain)".into();
            let rec = std::mem::take(&mut c.rec);
            self.finish(rec);
            return;
        };
        match b.send(&to_model) {
            Ok(()) => {
                let now = Instant::now();
                timing::event(
                    "sent",
                    now,
                    json!({ "clause": c.id, "since_stable_ms": ms_between(c.stable, now), "pre_parsed": c.rec.preparsed, "text": c.text }),
                );
                c.sent = Some(now);
                c.rec.sent = Some(now);
                // For the model path "fired" means handed to the session.
                c.rec.fire.get_or_insert(now);
                c.rec.model = true;
                c.rec.clause = Some(c.id);
                if !self.task_running() {
                    // The engine learns only whether the user's words mention the clipboard (a
                    // paste they asked for runs without a question). Long requests are cut to fit
                    // the pipe's line.
                    let words: String = c.text.chars().take(300).collect();
                    self.control.send(format!("request {}", crate::commands::pipe_text(&words)));
                    self.side.main = Some((c.text.clone(), crate::sys::foreground(), now));
                    // The next command clears the last reply on screen.
                    self.control.send("caption clear");
                    self.caption_at = None;
                    self.task_start = Some(now);
                    self.task_visible = false;
                    self.task_question = phrases::is_question(&c.text);
                    self.thinking_since = Some(now);
                    self.step.clear();
                }
                self.set_status(if c.rec.preparsed { "Doing it" } else { "Thinking" });
                self.clauses.push(c);
            }
            Err(e) => self.set_status(&format!("Could not reach Claude Code: {e}")),
        }
    }

    /// Local interruption: drop held clauses, interrupt the running turn, stop the engine's
    /// running step and our speech, forget queued ones.
    fn cancel(&mut self, label: &str) {
        // The engine first, on its own connection: nothing queued may run ahead of the stop, and
        // nothing queued before it is sent at all.
        if !matches!(self.o.control, ControlChoice::None) {
            self.control.urgent("stop");
            self.stopped.get_or_insert(0);
        }
        self.control.purge();
        self.cancel_local(label);
        // Bare stop stops everything: the tasks beside the first end too.
        self.stop_sides();
        cues::play(Cue::Stopped);
    }

    /// A correction: the engine drops what it runs for this pop-up's model turn (`cancel-task`, no
    /// emergency stop, no resume needed), and our side ends the turn like a stop does.
    fn cancel_task(&mut self, label: &str) {
        if !matches!(self.o.control, ControlChoice::None) {
            self.control.urgent("cancel-task");
        }
        self.control.purge();
        self.cancel_local(label);
    }

    /// Our side of a stop: held clauses, the model turn, speech, queued work.
    fn cancel_local(&mut self, label: &str) {
        let dropped = self.gate.clear();
        self.gated.clear();
        self.point_at.clear();
        self.pointing = None;
        // Work that would still run later: clause ends waiting to settle, an approval being passed
        // on, direct commands and queue additions in flight.
        self.finalizing = None;
        // R5-6: a switch already sent may still take effect: its answer is still read (to know the
        // mode), only the request that came with it is dropped.
        if let Some((id, _)) = self.mode_wait.take() {
            self.mode_orphan = Some(id);
        }
        self.commands.drop_pending();
        self.answering = None;
        self.held_directs.clear();
        for (_, mut d) in std::mem::take(&mut self.directs) {
            d.rec.line = "cancelled".into();
            self.finish(d.rec);
        }
        self.queue_adds.clear();
        let active = self.busy();
        if active && let Some(b) = self.brain.as_mut() {
            match b.interrupt() {
                Ok(()) => timing::event("interrupt_sent", Instant::now(), json!({ "dropped_held": dropped })),
                Err(e) => eprintln!("interrupt failed: {e}"),
            }
        }
        self.voice.stop();
        for (q, _) in self.queue.drain(..) {
            if let Some(q) = q {
                self.control.send(format!("queue stop q{q}"));
            }
        }
        // The engine's stop revokes every waiting request; ours is dropped here.
        if let Some(a) = self.approval.take()
            && let Some(mut d) = a.direct
        {
            d.rec.line = "cancelled".into();
            self.finish(d.rec);
        }
        let now = Instant::now();
        let ended: Vec<Clause> = self.clauses.drain(..).filter(|c| !c.done).collect();
        for mut c in ended {
            timing::event(
                "turn_end",
                now,
                json!({ "clause": c.id, "cancelled": true, "since_sent_ms": c.sent.map(|s| ms_between(s, now)) }),
            );
            c.rec.turn_end = Some(now);
            c.rec.line = "cancelled".into();
            self.finish(c.rec);
        }
        self.perceiving = false;
        self.thinking_since = None;
        self.step.clear();
        self.confirm_quit = None;
        self.set_status(label);
    }

    fn queue_command(&mut self, q: QueueCmd, mut rec: Rec) {
        rec.path = "queue_command";
        rec.fire = Some(Instant::now());
        match q {
            QueueCmd::Skip => {
                if let Some((id, _)) = self.queue.pop_back() {
                    if let Some(id) = id {
                        self.control.send(format!("queue stop q{id}"));
                    }
                    rec.line = "skipped the newest queued task".into();
                }
            }
            QueueCmd::First => {
                if self.queue.len() >= 2 {
                    let last = self.queue.pop_back();
                    if let Some(l) = last {
                        self.queue.push_front(l);
                    }
                    rec.line = "moved the newest queued task first".into();
                } else {
                    rec.line = "it is already next".into();
                }
            }
        }
        rec.done = Some(Instant::now());
        self.set_status(&rec.line.clone());
        self.finish(rec);
    }

    /// The running task finished: start the next queued one.
    fn run_queue(&mut self) {
        if self.approval.is_some() || self.mode_pending() {
            return;
        }
        if self.task_running() {
            // The first session is busy: queued independent work can start beside it.
            self.run_queue_apart();
            return;
        }
        let Some((qid, text)) = self.queue.pop_front() else { return };
        timing::event("queue_start", Instant::now(), json!({ "qid": qid, "text": text }));
        let id = self.next_id;
        self.next_id += 1;
        let rec = Rec {
            path: "queued_run",
            text: text.clone(),
            fire: Some(Instant::now()),
            ..Rec::default()
        };
        self.send(Clause {
            id,
            text,
            stable: Instant::now(),
            speech_end: None,
            sent: None,
            took: None,
            first_tool: false,
            done: false,
            rec,
            qid,
        });
    }

    fn on_control(&mut self, id: u64, msg: &str, reply: Result<String, String>, sent: Instant, at: Instant) {
        let cmd = control::command_word(msg);
        let ok = control::reply_ok(msg, &reply);
        self.engine_health(&reply, at);
        if cmd != "status" {
            timing::event(
                "control_reply",
                at,
                json!({ "id": id, "cmd": cmd, "ok": ok, "ms": ms_between(sent, at), "detail": reply.as_ref().err() }),
            );
        }
        if cmd == "stop"
            && let Some(g) = reply.as_ref().ok().and_then(|r| control::stop_generation(r))
            && self.stopped.is_some_and(|s| g > s)
        {
            self.stopped = Some(g);
        }
        if self.mode_wait.as_ref().is_some_and(|(q, _)| *q == id)
            && let Some((_, w)) = self.mode_wait.take()
        {
            self.on_mode_reply(msg, &reply, w);
            return;
        }
        if self.mode_orphan == Some(id) {
            self.mode_orphan = None;
            if control::reply_ok(msg, &reply) && reply.as_deref().is_ok_and(|r| r.trim() == msg) {
                self.guide = msg == "mode guide";
            }
            timing::event("mode_reconciled", at, json!({ "guide": self.guide }));
            self.sync_blocked();
            return;
        }
        if cmd == "resume" {
            // R4-5: the reply ends the stop only when it names the stop we still know of.
            let asked = msg.strip_prefix("resume g").and_then(|g| g.parse::<u64>().ok());
            match reply.as_deref() {
                Ok(r) if control::resume_generation(r).is_some() && control::resume_generation(r) == asked => {
                    if self.stopped == asked {
                        self.stopped = None;
                        self.set_status("Resumed");
                    }
                }
                Ok("not stopped") if self.stopped == asked => {
                    self.stopped = None;
                    self.set_status("Resumed");
                }
                Ok(r) if r.starts_with("refused: stale resume") => self.set_status("A newer stop came first: say resume again"),
                _ if self.stopped.is_none() || self.stopped != asked => {}
                _ => self.set_status("The resume did not reach the engine: press control alt R"),
            }
            return;
        }
        if let Some(i) = self.directs.iter().position(|(q, _)| *q == id) {
            let (_, d) = self.directs.remove(i);
            self.on_direct_reply(d, reply, at);
            return;
        }
        if let Some(i) = self.queue_adds.iter().position(|(q, _)| *q == id) {
            let (_, text) = self.queue_adds.remove(i);
            let qid = reply.as_ref().ok().and_then(|r| control::queue_id(r));
            if let Some(slot) = self.queue.iter_mut().find(|(q, t)| q.is_none() && *t == text) {
                slot.0 = qid;
            }
            return;
        }
        if let Some(p) = &self.pointing
            && p.control_id == id
            && let Some(p) = self.pointing.take()
        {
            let line = reply
                .ok()
                .filter(|r| ok && !r.starts_with("no point") && !r.starts_with("busy") && !r.starts_with("engine"));
            timing::event(
                "pointed",
                at,
                json!({ "resolved": line.is_some(), "ms": ms_between(sent, at), "text": line }),
            );
            self.release_now(p.released, line);
            return;
        }
        if let Some((aid, yes, approval)) = &self.answering
            && *aid == id
        {
            let (yes, approval) = (*yes, approval.clone());
            self.answering = None;
            if yes && !ok {
                // The engine did not record the approval: the step would be refused again.
                let why = match reply {
                    Ok(r) => r,
                    Err(e) => e,
                };
                timing::event("approval_failed", at, json!({ "detail": why }));
                self.voice.error("Sorry, I couldn't pass your answer on.");
                self.set_status("Approval not delivered; answer on screen with the overlay keys");
                return;
            }
            let text = if yes {
                format!("The user approved {approval}. Retry that step with approval \"{approval}\".")
            } else {
                format!("The user did not approve {approval}. Leave it and say so in a few words.")
            };
            let rec = Rec {
                path: if yes { "approved_retry" } else { "denied" },
                fire: Some(at),
                ..Rec::default()
            };
            // A request a task beside the first asked for goes back to that task's session.
            if let Some(slot) = self.side.approvals.remove(&approval)
                && self.side.tasks.iter().any(|t| t.slot == slot)
                && self.follow_side(slot, text.clone(), rec.clone())
            {
                return;
            }
            self.send_now(text, None, rec);
            return;
        }
        if cmd == "stop" && !ok {
            // The engine may still be acting: say so plainly.
            timing::event("stop_failed", at, json!({ "detail": reply.err() }));
            self.voice.error("I couldn't stop it from here. Press control alt backspace.");
            self.set_status("Stop not delivered: press the stop hotkey");
        }
    }

    /// A pop-up whose model session has no engine must not look ready: any control message that
    /// finds no engine on the pipe puts a plain error on the bar; the next answer clears it.
    fn engine_health(&mut self, reply: &Result<String, String>, at: Instant) {
        if !matches!(self.o.control, ControlChoice::Pipe(_)) {
            return;
        }
        match reply {
            Err(e) if control::engine_missing(e) => {
                if !self.error.as_ref().is_some_and(|x| x.kind == ErrKind::EngineUnreachable) {
                    timing::event("engine_unreachable", at, json!({ "primed": self.primed }));
                    self.error = Some(UiError {
                        kind: ErrKind::EngineUnreachable,
                        text: ENGINE_MISSING.into(),
                    });
                    self.set_status("The skyclimb engine is not running");
                }
            }
            Ok(_) => {
                if self.error.as_ref().is_some_and(|x| x.kind == ErrKind::EngineUnreachable) {
                    self.error = None;
                    timing::event("engine_reachable", at, json!({}));
                }
            }
            Err(_) => {}
        }
    }

    // ---- Tasks side by side (see `pool`) ----------------------------------------------------

    /// Tasks that may run at once: the setting, or 1 without a way to start more sessions.
    fn cap(&self) -> usize {
        if self.side.cfg.is_none() && !self.side.stub {
            return 1;
        }
        self.ui_set.parallel_tasks.clamp(1, 5) as usize
    }

    /// The model for a session beside the first: the "quick tasks model" setting, or the main one.
    fn side_model(&self) -> String {
        let main = self.side.cfg.as_ref().map_or_else(|| "stub".to_string(), |c| c.model.clone());
        match self.ui_set.quick_model.trim() {
            "" | "same" => main,
            m => m.to_string(),
        }
    }

    /// The tasks in flight, as the router sees them.
    fn running(&self) -> Vec<crate::pool::Running> {
        use crate::pool::{Owner, Running};
        let mut v = Vec::new();
        if self.task_running()
            && let Some((text, fg, since)) = &self.side.main
        {
            v.push(Running {
                owner: Owner::Main,
                text: text.clone(),
                fg: *fg,
                since: *since,
            });
        }
        v.extend(self.side.tasks.iter().map(|t| Running {
            owner: Owner::Side(t.slot),
            text: t.text.clone(),
            fg: t.fg,
            since: t.since,
        }));
        v
    }

    /// Starts one more session (a warm spare). It joins the first session's engine.
    fn spawn_side(&mut self) {
        let now = Instant::now();
        if self.side.retry_at.is_some_and(|t| now < t) {
            return;
        }
        let model = self.side_model();
        let id = self.side.pool.add(&model, now);
        let tag = crate::brain::Tag::Side(id);
        let link: Result<Box<dyn BrainLink>, String> = if self.side.stub {
            Ok(Box::new(StubBrain::spawn_as(self.tx.clone(), tag)))
        } else if let Some(cfg) = &self.side.cfg {
            Brain::spawn_as(&cfg.side(&model), self.tx.clone(), tag).map(|b| Box::new(b) as Box<dyn BrainLink>)
        } else {
            Err("no way to start a session".into())
        };
        match link {
            Ok(l) => {
                self.side.links.insert(id, l);
                self.side.spawned.insert(id, now);
                timing::event("side_spawned", now, json!({ "slot": id, "model": model }));
            }
            Err(e) => {
                self.side.pool.remove(id);
                self.side.retry_at = Some(now + Duration::from_secs(60));
                timing::event("side_spawn_failed", now, json!({ "detail": e }));
            }
        }
    }

    /// Closes a session beside the first, ending its task if it had one.
    fn close_side(&mut self, id: u32, why: &str) {
        if let Some(i) = self.side.tasks.iter().position(|t| t.slot == id) {
            let t = self.side.tasks.remove(i);
            self.end_side_task(t, why, true, Instant::now());
        }
        // Dropping the link ends its Claude Code process (and its shim with it).
        self.side.links.remove(&id);
        self.side.spawned.remove(&id);
        self.side.pool.remove(id);
        self.side.approvals.retain(|_, s| *s != id);
        timing::event("side_closed", Instant::now(), json!({ "slot": id, "why": why }));
    }

    /// Keeps one warm spare while there is room, closes extras idle too long, logs their memory.
    fn pool_tick(&mut self, now: Instant) {
        let cap = self.spare_cap();
        for id in self.side.pool.to_unload(cap, now, crate::pool::IDLE_UNLOAD) {
            self.close_side(id, "idle");
        }
        // The engine runs inside the first session: spares start once it is up and nothing is stopped.
        if self.primed && self.brain.is_some() && self.stopped.is_none() && self.side.pool.wants_spare(cap) {
            self.spawn_side();
        }
        if !self.side.links.is_empty()
            && self
                .side
                .mem_at
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(60))
        {
            self.side.mem_at = Some(now);
            let mb = |b: usize| (b as f64 / 1_048_576.0 * 10.0).round() / 10.0;
            let mut rows = Vec::new();
            let main = self.brain.as_ref().and_then(|b| b.pid());
            for (slot, pid) in std::iter::once((0, main)).chain(self.side.links.iter().map(|(id, l)| (*id, l.pid()))) {
                if let Some(m) = pid.and_then(crate::sys::mem_of) {
                    rows.push(json!({ "slot": slot, "working_set_mb": mb(m.working_set), "private_mb": mb(m.private) }));
                }
            }
            timing::event("pool_mem", now, json!({ "sessions": rows }));
        }
    }

    /// Starts `text` as a task of its own in session `slot`. False when that session is gone.
    fn start_side(&mut self, slot: u32, text: String, mut rec: Rec, qid: Option<u32>, fg: isize, routed: bool) -> bool {
        // A side session starts from a full look at the screen (it has seen no earlier block).
        let to_model = match self.screen_pipe().and_then(|p| crate::screenctx::fetch(&p, 0)) {
            Some(b) => format!("{text}\n{}", b.text),
            None => text.clone(),
        };
        let Some(link) = self.side.links.get_mut(&slot) else { return false };
        if let Err(e) = link.send(&to_model) {
            timing::event("side_send_failed", Instant::now(), json!({ "slot": slot, "detail": e }));
            self.close_side(slot, "send failed");
            return false;
        }
        let now = Instant::now();
        let n = (2..=9u8).find(|n| !self.side.tasks.iter().any(|t| t.n == *n)).unwrap_or(9);
        if let Some(s) = self.side.pool.get(slot) {
            s.busy = true;
        }
        let id = self.next_id;
        self.next_id += 1;
        timing::event(
            "sent",
            now,
            json!({ "clause": id, "slot": slot, "task": n, "since_stable_ms": rec.fire.map(|f| ms_between(f, now)), "pre_parsed": rec.preparsed, "text": text }),
        );
        rec.sent = Some(now);
        rec.fire.get_or_insert(now);
        rec.model = true;
        rec.clause = Some(id);
        let words: String = text.chars().take(300).collect();
        self.control.send(format!("request {}", crate::commands::pipe_text(&words)));
        if routed {
            self.caption_for("status", n, "Starting\u{2026}");
            self.set_status(if rec.preparsed { "Doing it" } else { "Thinking" });
        } else {
            self.caption_for("status", n, &format!("Task {n}: starting\u{2026}"));
            self.set_status(&format!("Task {n} started alongside"));
        }
        self.side.tasks.push(SideTask {
            slot,
            n,
            text: text.clone(),
            fg,
            since: now,
            routed,
            clauses: vec![Clause {
                id,
                text,
                stable: now,
                speech_end: rec.speech_end,
                sent: Some(now),
                took: None,
                first_tool: false,
                done: false,
                rec,
                qid,
            }],
        });
        true
    }

    /// Sends a follow-up to a side task's session (Claude Code folds it into the running turn).
    fn follow_side(&mut self, slot: u32, text: String, mut rec: Rec) -> bool {
        let Some(link) = self.side.links.get_mut(&slot) else { return false };
        if link.send(&text).is_err() {
            return false;
        }
        let now = Instant::now();
        let id = self.next_id;
        self.next_id += 1;
        timing::event("sent", now, json!({ "clause": id, "slot": slot, "follow_up": true, "text": text }));
        rec.sent = Some(now);
        rec.fire.get_or_insert(now);
        rec.model = true;
        rec.clause = Some(id);
        let Some(t) = self.side.tasks.iter_mut().find(|t| t.slot == slot) else {
            return false;
        };
        t.clauses.push(Clause {
            id,
            text,
            stable: now,
            speech_end: rec.speech_end,
            sent: Some(now),
            took: None,
            first_tool: false,
            done: false,
            rec,
            qid: None,
        });
        true
    }

    /// A side task is over: its records, its status line, its session free again.
    fn end_side_task(&mut self, t: SideTask, line: &str, cancelled: bool, at: Instant) {
        for mut c in t.clauses.into_iter().filter(|c| !c.done) {
            timing::event(
                "turn_end",
                at,
                json!({ "clause": c.id, "slot": t.slot, "cancelled": cancelled, "since_sent_ms": c.sent.map(|s| ms_between(s, at)) }),
            );
            c.rec.turn_end = Some(at);
            c.rec.done = Some(at);
            if c.rec.line.is_empty() {
                c.rec.line = line.to_string();
            }
            if let Some(q) = c.qid {
                self.control.send(format!("queue {} q{q}", if cancelled { "stop" } else { "done" }));
            }
            self.finish(c.rec);
        }
        self.control.send(format!("caption clear task={}", t.n));
        if let Some(s) = self.side.pool.get(t.slot) {
            s.busy = false;
            s.idle_since = at;
        }
    }

    /// "Stop that one" (the newest task), "stop task 2": interrupts that task's session only. The
    /// engine is not stopped, so a step already handed to it finishes; nothing after it runs.
    fn stop_one(&mut self, n: Option<u8>) {
        let newest_side = self.side.tasks.iter().max_by_key(|t| t.since).map(|t| (t.n, t.slot, t.since));
        let main_since = self.task_running().then(|| self.side.main.as_ref().map(|m| m.2)).flatten();
        let target = match n {
            Some(1) => main_since.map(|_| None),
            Some(k) => self.side.tasks.iter().find(|t| t.n == k).map(|t| Some(t.slot)),
            None => match (newest_side, main_since) {
                (Some((_, slot, s)), Some(m)) if s >= m => Some(Some(slot)),
                (Some((_, slot, _)), None) => Some(Some(slot)),
                (_, Some(_)) => Some(None),
                (None, None) => None,
            },
        };
        match target {
            Some(Some(slot)) => {
                let k = self.side.tasks.iter().find(|t| t.slot == slot).map_or(0, |t| t.n);
                if let Some(l) = self.side.links.get_mut(&slot) {
                    let _ = l.interrupt();
                }
                timing::event("stop_one", Instant::now(), json!({ "task": k, "slot": slot }));
                self.set_status(&format!("Stopping task {k}"));
            }
            Some(None) => {
                if let Some(b) = self.brain.as_mut() {
                    let _ = b.interrupt();
                }
                timing::event("stop_one", Instant::now(), json!({ "task": 1 }));
                self.set_status("Stopping task 1");
            }
            None => self.set_status("No task like that is running"),
        }
        cues::play(Cue::Stopped);
    }

    /// Bare stop: every side task ends with the first session's.
    fn stop_sides(&mut self) {
        let now = Instant::now();
        for t in std::mem::take(&mut self.side.tasks) {
            if let Some(l) = self.side.links.get_mut(&t.slot) {
                let _ = l.interrupt();
            }
            self.end_side_task(t, "cancelled", true, now);
        }
        self.side.approvals.clear();
    }

    /// Where a request said while work is in flight goes. True when it went somewhere (a side
    /// session, or a side task's session as a follow-up); false leaves it to the first session's
    /// path (sent to it, or queued behind it).
    fn route_apart(&mut self, text: &str, rec: &mut Rec) -> bool {
        use crate::pool::{Owner, Route};
        let running = self.running();
        if running.is_empty() || self.cap() <= 1 {
            return false;
        }
        let fg = crate::sys::foreground();
        let route = crate::pool::route(text, fg, &running, &self.side.apps);
        timing::event(
            "routed",
            Instant::now(),
            json!({ "to": match route { Route::Apart => "apart".to_string(), Route::Follow(Owner::Main) => "main".into(), Route::Follow(Owner::Side(s)) => format!("slot {s}") }, "running": running.len() }),
        );
        match route {
            Route::Follow(Owner::Main) => false,
            Route::Follow(Owner::Side(slot)) => {
                let r = std::mem::take(rec);
                self.follow_side(slot, text.to_string(), r)
            }
            Route::Apart => {
                // The first session idle: it takes the task, as always.
                if !self.task_running() && !self.perceiving {
                    return false;
                }
                let model = self.side_model();
                match self.side.pool.free(&model) {
                    Some(slot) => {
                        let mut r = std::mem::take(rec);
                        r.path = "parallel";
                        self.start_side(slot, text.to_string(), r, None, fg, false)
                    }
                    None => false,
                }
            }
        }
    }

    /// Model routing ("auto", main model Opus): sends a request to the quick model when nothing
    /// else runs and it is a plain one-step request (`pool::simple`) or already pre-parsed.
    fn route_quick(&mut self, text: &str, rec: &mut Rec) -> bool {
        if !self.route_on() || self.task_running() || !self.side.tasks.is_empty() || self.stopped.is_some() || self.guide {
            return false;
        }
        let pre = text.starts_with("Pre-parsed:");
        if !pre && !crate::pool::simple(text) {
            return false;
        }
        let model = self.side_model();
        let Some(slot) = self
            .side
            .pool
            .free(&model)
            .filter(|s| self.side.pool.slots.iter().any(|x| x.id == *s && x.model == model))
        else {
            timing::event(
                "model_route",
                Instant::now(),
                json!({ "to": "main", "why": "no warm quick session" }),
            );
            return false;
        };
        timing::event("model_route", Instant::now(), json!({ "to": model, "pre_parsed": pre }));
        let mut r = std::mem::take(rec);
        r.path = "quick_model";
        self.start_side(slot, text.to_string(), r, None, crate::sys::foreground(), true)
    }

    /// Model routing is on: the setting is "auto", the main model is Opus and the quick model is
    /// another one.
    fn route_on(&self) -> bool {
        let main = self.side.cfg.as_ref().map(|c| c.model.to_ascii_lowercase());
        self.ui_set.model_route == "auto"
            && main.as_deref().is_some_and(|m| m.contains("opus"))
            && main.as_deref() != Some(self.side_model().to_ascii_lowercase().as_str())
    }

    /// Sessions kept beside the first: the parallel tasks setting, or one warm quick-model
    /// session for model routing.
    fn spare_cap(&self) -> usize {
        let c = self.cap();
        if c < 2 && self.route_on() { 2 } else { c }
    }

    /// Queued tasks the router now sends apart start in free sessions beside the first, in order;
    /// the first one that belongs behind a running task stops the walk (the order is kept).
    fn run_queue_apart(&mut self) {
        if self.cap() <= 1 || self.stopped.is_some() {
            return;
        }
        while let Some((_, text)) = self.queue.front() {
            let route = crate::pool::route(text, crate::sys::foreground(), &self.running(), &self.side.apps);
            let Some(slot) = self.side.pool.free(&self.side_model()) else {
                return;
            };
            if route != crate::pool::Route::Apart {
                return;
            }
            let Some((qid, text)) = self.queue.pop_front() else { return };
            timing::event("queue_start", Instant::now(), json!({ "qid": qid, "slot": slot, "text": text }));
            let rec = Rec {
                path: "queued_run",
                text: text.clone(),
                fire: Some(Instant::now()),
                ..Rec::default()
            };
            let fg = crate::sys::foreground();
            if !self.start_side(slot, text, rec, qid, fg, false) {
                return;
            }
        }
    }

    /// Events of sessions beside the first.
    fn on_side(&mut self, slot: u32, e: BrainEvent, at: Instant) {
        let n = self.side.tasks.iter().find(|t| t.slot == slot).map(|t| t.n);
        match e {
            BrainEvent::Ready { model, tools, .. } => {
                let sky = tools.iter().filter(|t| t.starts_with("mcp__skyclimb__")).count();
                timing::event(
                    "side_init",
                    at,
                    json!({ "slot": slot, "model": model, "tools": sky, "since_spawn_ms": self.side.spawned.get(&slot).map(|s| ms_between(*s, at)) }),
                );
                if sky == 0 {
                    // It could not join the engine: no use as a task session.
                    self.side.retry_at = Some(at + Duration::from_secs(60));
                    self.close_side(slot, "engine not joined");
                }
            }
            BrainEvent::TurnEnd {
                text, is_error, cancelled, ..
            } => {
                // The priming turn: the session is ready for work.
                if self.side.pool.get(slot).is_some_and(|s| !s.ready) {
                    if let Some(s) = self.side.pool.get(slot) {
                        s.ready = true;
                        s.idle_since = at;
                    }
                    timing::event(
                        "side_primed",
                        at,
                        json!({ "slot": slot, "is_error": is_error, "since_spawn_ms": self.side.spawned.get(&slot).map(|s| ms_between(*s, at)) }),
                    );
                    if is_error {
                        self.side.retry_at = Some(at + Duration::from_secs(60));
                        self.close_side(slot, "priming failed");
                    } else {
                        self.run_queue();
                    }
                    return;
                }
                let Some(i) = self.side.tasks.iter().position(|t| t.slot == slot) else {
                    return;
                };
                // Clauses Claude Code has taken end with this turn; one sent since stays for the next.
                let waiting = self.side.tasks[i].clauses.iter().any(|c| c.took.is_none() && !c.done);
                for c in self.side.tasks[i].clauses.iter_mut().filter(|c| c.took.is_some() && !c.done) {
                    c.rec.line = one_line(&text);
                }
                if waiting && !cancelled {
                    let t = &mut self.side.tasks[i];
                    let ended: Vec<Clause> = t
                        .clauses
                        .iter_mut()
                        .filter(|c| c.took.is_some() && !c.done)
                        .map(|c| {
                            c.done = true;
                            Clause {
                                id: c.id,
                                text: String::new(),
                                stable: c.stable,
                                speech_end: None,
                                sent: c.sent,
                                took: c.took,
                                first_tool: c.first_tool,
                                done: true,
                                rec: std::mem::take(&mut c.rec),
                                qid: c.qid,
                            }
                        })
                        .collect();
                    for mut c in ended {
                        timing::event(
                            "turn_end",
                            at,
                            json!({ "clause": c.id, "slot": slot, "cancelled": false, "since_sent_ms": c.sent.map(|s| ms_between(s, at)) }),
                        );
                        c.rec.turn_end = Some(at);
                        c.rec.done = Some(at);
                        self.finish(c.rec);
                    }
                    self.side.tasks[i].clauses.retain(|c| !c.done);
                    return;
                }
                let t = self.side.tasks.remove(i);
                let k = t.n;
                let pre = task_prefix(k, t.routed);
                self.end_side_task(t, if cancelled { "cancelled" } else { "" }, cancelled, at);
                if !cancelled && !text.trim().is_empty() {
                    self.caption_for(reply_kind(&text, is_error), k, &text);
                }
                if !cancelled {
                    let line = one_line(&text);
                    self.set_status(&if line.is_empty() {
                        if pre.is_empty() {
                            "Done".to_string()
                        } else {
                            format!("Task {k} done")
                        }
                    } else {
                        format!("{pre}{line}")
                    });
                    if is_error {
                        self.voice.error(if line.is_empty() { SPOKEN_FAILED } else { &line });
                    } else {
                        cues::play(Cue::Done);
                        if self.voice.verbosity == Verbosity::Full || phrases::is_question(&text) {
                            self.speak_answer(&text);
                        }
                    }
                }
                self.run_queue();
            }
            BrainEvent::Took(text) => {
                if let Some(t) = self.side.tasks.iter_mut().find(|t| t.slot == slot)
                    && let Some(c) = t.clauses.iter_mut().find(|c| c.took.is_none() && c.text == text)
                {
                    c.took = Some(at);
                }
            }
            BrainEvent::ToolStart(name) => {
                if let Some(t) = self.side.tasks.iter_mut().find(|t| t.slot == slot) {
                    for c in t.clauses.iter_mut().filter(|c| c.took.is_some() && !c.first_tool) {
                        c.first_tool = true;
                        c.rec.first_tool = Some(at);
                        timing::event(
                            "first_tool_call",
                            at,
                            json!({ "clause": c.id, "slot": slot, "tool": name, "since_sent_ms": c.sent.map(|s| ms_between(s, at)) }),
                        );
                    }
                }
            }
            BrainEvent::ToolCall { name, summary } => {
                timing::event("tool_call", at, json!({ "tool": name, "slot": slot, "text": summary }));
                if let Some(k) = n {
                    let routed = self.side.tasks.iter().any(|t| t.slot == slot && t.routed);
                    self.caption_for("status", k, &format!("{}{summary}\u{2026}", task_prefix(k, routed)));
                }
            }
            BrainEvent::NeedsApproval(id) => {
                self.side.approvals.insert(id, slot);
            }
            // The reply is written once the turn ends; the first session's keyterms stand.
            BrainEvent::Text(_) | BrainEvent::Outline(_) => {}
            BrainEvent::Exited(msg) => {
                timing::event("side_exit", at, json!({ "slot": slot, "detail": msg }));
                if msg.starts_with("Claude Code exited") && self.side.links.contains_key(&slot) {
                    self.close_side(slot, "exited");
                    self.run_queue();
                }
            }
        }
    }

    fn on_brain(&mut self, e: BrainEvent, at: Instant) {
        match e {
            BrainEvent::Ready { model, tools, mcp } => {
                if !self.brain_ready {
                    self.brain_ready = true;
                    let sky: Vec<&String> = tools.iter().filter(|t| t.starts_with("mcp__skyclimb__")).collect();
                    timing::event(
                        "brain_init",
                        at,
                        json!({ "since_spawn_ms": self.brain_spawned.map(|s| ms_between(s, at)), "model": model, "tools": sky, "mcp": mcp }),
                    );
                    if sky.is_empty() {
                        self.set_status(&format!("skyclimb MCP server not connected ({mcp})"));
                        if matches!(self.o.control, ControlChoice::Pipe(_)) {
                            self.error = Some(UiError {
                                kind: ErrKind::EngineUnreachable,
                                text: ENGINE_MISSING.into(),
                            });
                        }
                    }
                }
            }
            BrainEvent::Took(text) => {
                if let Some(c) = self.clauses.iter_mut().find(|c| c.took.is_none() && !c.done && c.text == text) {
                    c.took = Some(at);
                    timing::event(
                        "taken",
                        at,
                        json!({ "clause": c.id, "since_sent_ms": c.sent.map(|s| ms_between(s, at)) }),
                    );
                }
            }
            BrainEvent::ToolStart(name) => {
                self.task_visible = true;
                for c in self.clauses.iter_mut().filter(|c| c.took.is_some() && !c.first_tool && !c.done) {
                    c.first_tool = true;
                    c.rec.first_tool = Some(at);
                    timing::event(
                        "first_tool_call",
                        at,
                        json!({
                            "clause": c.id,
                            "tool": name,
                            "since_sent_ms": c.sent.map(|s| ms_between(s, at)),
                            "since_released_ms": ms_between(c.stable, at),
                            "since_speech_end_ms": c.speech_end.map(|s| ms_between(s, at)),
                        }),
                    );
                }
                let short = name.strip_prefix("mcp__skyclimb__").unwrap_or(&name).to_string();
                self.set_status(&format!("Calling {short}"));
                self.step = format!("Calling {short}");
                // No sound per step: with sounds on, a task makes one sound, when it ends.
            }
            BrainEvent::ToolCall { name, summary } => {
                timing::event("tool_call", at, json!({ "tool": name, "text": summary }));
                // A short live status on screen, built from the call (never from model prose).
                if !self.perceiving && self.primed && self.task_running() && summary != name {
                    // With tasks side by side each status line says which task it is.
                    let who = if self.side.tasks.is_empty() { "" } else { "Task 1: " };
                    self.caption("status", &format!("{who}{summary}\u{2026}"));
                }
                self.set_status(&summary);
                self.step = summary;
            }
            BrainEvent::Text(text) => {
                // The reply as the model writes it, on screen, at most about five times a second.
                if !self.perceiving
                    && self.primed
                    && self.task_running()
                    && self.caption_at.is_none_or(|t| at.saturating_duration_since(t) >= CAPTION_EVERY)
                {
                    self.caption_at = Some(at);
                    self.caption(reply_kind(&text, false), &text);
                }
            }
            // The first session's approvals are answered back to it, as always.
            BrainEvent::NeedsApproval(_) => {}
            BrainEvent::Outline(text) => {
                let terms = crate::eleven::keyterms_from_outline(&text, self.o.keyterm_titles);
                if let Some(b) = self.backend.as_mut() {
                    let r = b.set_keyterms(&terms);
                    timing::event(
                        "keyterms",
                        at,
                        json!({ "offered": terms.len(), "used": r.as_ref().ok(), "note": r.err() }),
                    );
                }
            }
            BrainEvent::TurnEnd {
                text,
                is_error,
                cancelled,
                usage,
            } => {
                timing::event(
                    "usage",
                    at,
                    json!({ "input": usage.input, "output": usage.output, "cache_read": usage.cache_read, "cache_write": usage.cache_write, "session_cost_usd": usage.cost_usd, "primed": self.primed }),
                );
                if !self.primed {
                    self.primed = true;
                    if matches!(self.o.control, ControlChoice::Pipe(_)) {
                        self.side.engine_check = Some(at + ENGINE_CHECK);
                    }
                    timing::event(
                        "primed",
                        at,
                        json!({ "since_spawn_ms": self.brain_spawned.map(|s| ms_between(s, at)), "is_error": is_error }),
                    );
                    if is_error {
                        self.set_status(&format!("Claude Code priming failed: {}", one_line(&text)));
                    } else if self.ui.status.starts_with("Starting") || self.ui.status.starts_with("Loading") || self.ui.status == "Ready" {
                        self.set_status(if self.backend.is_some() || matches!(self.o.input, Input::Text) {
                            "Ready"
                        } else {
                            "Loading the speech model"
                        });
                    }
                    self.maybe_start_input();
                    return;
                }
                let was_perceiving = self.perceiving;
                self.perceiving = false;
                let mut ended = Vec::new();
                for c in self.clauses.iter_mut().filter(|c| c.took.is_some() && !c.done) {
                    c.done = true;
                    timing::event(
                        "turn_end",
                        at,
                        json!({
                            "clause": c.id,
                            "cancelled": cancelled,
                            "is_error": is_error,
                            "since_sent_ms": c.sent.map(|s| ms_between(s, at)),
                            "since_released_ms": ms_between(c.stable, at),
                            "reply": text,
                        }),
                    );
                    c.rec.turn_end = Some(at);
                    c.rec.done = Some(at);
                    c.rec.line = one_line(&text);
                    ended.push((std::mem::take(&mut c.rec), c.qid));
                }
                self.clauses.retain(|c| !c.done);
                if was_perceiving && ended.is_empty() {
                    timing::event("perceive_done", at, json!({}));
                    if self.ui.status.starts_with("Calling")
                        || self.ui.status.starts_with("Reading")
                        || self.ui.status.starts_with("Listing")
                    {
                        self.set_status(if self.listening { "Listening" } else { "Ready" });
                    }
                    self.run_queue();
                    return;
                }
                for (rec, qid) in ended {
                    if let Some(q) = qid {
                        self.control.send(format!("queue {} q{q}", if cancelled { "stop" } else { "done" }));
                    }
                    self.finish(rec);
                }
                // Show, do not talk: the whole reply goes on screen, beside the marks it is about.
                self.caption_at = None;
                if cancelled || text.trim().is_empty() {
                    self.control.send("caption clear");
                } else {
                    self.caption(reply_kind(&text, is_error), &text);
                }
                if !cancelled {
                    let t = one_line(&text);
                    self.set_status(if t.is_empty() { "Done" } else { &t });
                    if !self.task_running() && self.approval.is_none() {
                        self.step.clear();
                        self.thinking_since = None;
                        if !is_error {
                            cues::play(Cue::Done);
                        }
                        // Only the model's own sentences are said; a task that simply finished is
                        // the Done sound and the tick, never a spoken "Done".
                        if is_error {
                            self.voice.error(if t.is_empty() { SPOKEN_FAILED } else { &t });
                        } else if self.guide || self.task_question || self.voice.verbosity == Verbosity::Full {
                            self.speak_answer(&text);
                        }
                        self.task_start = None;
                    }
                }
                self.run_queue();
            }
            BrainEvent::Exited(msg) => {
                timing::event("brain_exit", at, json!({ "detail": msg }));
                if msg.starts_with("Claude Code exited") {
                    self.brain = None;
                    self.set_status("Claude Code stopped");
                    self.error = Some(UiError {
                        kind: ErrKind::ClaudeExited,
                        text: "Claude Code stopped. Restart skyclimb to talk to it".into(),
                    });
                }
            }
        }
    }
}

/// Where installed neural voices live.
fn voice_root() -> PathBuf {
    skyclimb_speak::neural::manifest::voice_root()
}

/// A routing decision as one word for the log and the replay tool.
pub fn route_name(d: Option<&Decision>) -> String {
    match d {
        None => "pending".into(),
        Some(Decision::Local { class, ok, .. }) => format!("local:{class}{}", if *ok { "" } else { ":not_run" }),
        Some(Decision::Engine { class, .. }) => format!("engine:{class}"),
        Some(Decision::Direct { class, .. }) => format!("direct:{class}"),
        Some(Decision::Handoff { class, .. }) => format!("handoff:{class}"),
        Some(Decision::Stop) => "stop".into(),
        Some(Decision::Model) => "model".into(),
        Some(Decision::Popup(p)) => match p {
            crate::commands::PopupCmd::Control(_) => "popup:control".into(),
            crate::commands::PopupCmd::Microphone(_) => "popup:microphone".into(),
            crate::commands::PopupCmd::Settings(_) => "popup:settings".into(),
            crate::commands::PopupCmd::NotYet(_) => "popup:not_yet".into(),
        },
    }
}

/// A parsed control intent as a pop-up command. Act mode is the one that loosens things, so a
/// negation anywhere in the words keeps the mode as it is.
fn popup_ctl(a: skyclimb_intent::Control, text: &str) -> Ctl {
    use skyclimb_intent::Control as C;
    let negated = text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').to_lowercase())
        .any(|w| matches!(w.as_str(), "not" | "don't" | "dont" | "never" | "no" | "stop" | "cancel"));
    match a {
        C::Sleep => Ctl::Sleep,
        C::MicOff => Ctl::MicOff,
        C::Wake => Ctl::Wake,
        C::Resume => Ctl::Resume,
        C::Guide => Ctl::Mode(true),
        C::Act if negated => Ctl::NotYet("Say act mode on its own to switch."),
        C::Act => Ctl::Mode(false),
        C::Repeat | C::RepeatQuestion => Ctl::RepeatQuestion,
        C::HideBar => Ctl::Hide(true),
        C::ShowBar => Ctl::Hide(false),
        C::NextMic => Ctl::NextMic,
        C::CurrentMic | C::ListMics => Ctl::WhichMic,
        C::RepliesOff => Ctl::Voice(false),
        C::RepliesOn => Ctl::Voice(true),
        C::RepliesBrief => Ctl::Replies(false),
        C::RepliesFull => Ctl::Replies(true),
        C::Help => Ctl::Help,
        C::Quit => Ctl::Quit,
        C::Dictate => Ctl::Dictation(true),
        C::EndDictation => Ctl::Dictation(false),
        C::NothingToScratch => Ctl::Say("Nothing to scratch."),
        C::OpenSettings => Ctl::Settings(None),
        C::CloseSettings => Ctl::CloseSettings,
        _ => Ctl::NotYet("That is not available yet."),
    }
}

/// The settings window's word list as the correction pass takes it.
fn vocab_words(ws: &[skyclimb_ui::settings::Word]) -> Vec<skyclimb_vocab::Word> {
    ws.iter()
        .map(|w| skyclimb_vocab::Word::from_parts(&w.word, &w.sounds_like, w.auto))
        .collect()
}

/// Adds names found on this computer to the list (skipping listed, removed and everyday ones);
/// returns how many were added.
fn seed_words(list: &mut Vec<skyclimb_ui::settings::Word>, removed: &[String], found: &[skyclimb_vocab::Found]) -> usize {
    let mut vw = vocab_words(list);
    let added = skyclimb_vocab::seed_found(&mut vw, removed, found);
    for w in &vw[vw.len() - added..] {
        list.push(skyclimb_ui::settings::Word {
            word: w.word.clone(),
            sounds_like: Vec::new(),
            auto: true,
        });
    }
    added
}

/// "type UdaySinh" / "write okay sky": the text to put in a settings field.
fn settings_dictation(text: &str) -> Option<String> {
    let t = text.trim();
    let lower = t.to_lowercase();
    ["type ", "write ", "enter "].iter().find_map(|p| {
        lower
            .starts_with(p)
            .then(|| t[p.len()..].trim().trim_end_matches(['.', '!']).trim().to_string())
            .filter(|r| !r.is_empty())
    })
}

/// `text` without `phrase` at its front ("Okay sky, open Excel" gives "open Excel"); unchanged
/// when it does not start with the phrase.
fn strip_phrase(text: &str, phrase: &str) -> String {
    let norm = |w: &str| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    let want: Vec<String> = phrase.split_whitespace().map(norm).filter(|w| !w.is_empty()).collect();
    let words: Vec<&str> = text.split_whitespace().collect();
    if want.is_empty() || words.len() < want.len() || words.iter().zip(&want).any(|(w, p)| norm(w) != *p) {
        return text.to_string();
    }
    words[want.len()..].join(" ")
}
/// "1. Open File. 2. Choose Export." (or one per line) as [(1, "Open File."), (2, "Choose Export.")].
fn numbered_parts(text: &str) -> Vec<(u32, String)> {
    let mut out: Vec<(u32, String)> = Vec::new();
    let mut rest = text.trim();
    let mut want = 1u32;
    while let Some(i) = rest.find(&format!("{want}.")) {
        let start = rest[..i].chars().last();
        if start.is_some_and(|c| !c.is_whitespace() && c != '(') {
            break;
        }
        if let Some(last) = out.last_mut() {
            last.1 = rest[..i].trim().to_string();
        }
        rest = &rest[i + format!("{want}.").len()..];
        out.push((want, String::new()));
        want += 1;
    }
    if let Some(last) = out.last_mut() {
        last.1 = rest.trim().to_string();
    }
    out.retain(|(_, t)| !t.is_empty());
    out
}

/// How a reply is shown: a failure, a question back to the user, or an answer.
fn reply_kind(text: &str, is_error: bool) -> &'static str {
    if is_error {
        "failed"
    } else if text.trim_end().ends_with('?') {
        "question"
    } else {
        "answer"
    }
}

fn one_line(s: &str) -> String {
    let first = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let mut t: String = first.chars().take(140).collect();
    if first.chars().count() > 140 {
        t.push('\u{2026}');
    }
    t
}

/// Plays a WAV file into the pipeline in 20 ms steps at real-time pace, like a microphone, with
/// 1.5 s of silence after it.
pub fn play_wav(path: &std::path::Path, tx: &Sender<Ev>) {
    match crate::eval::load_wav_16k(path) {
        Ok(a) => play_samples(&a, tx),
        Err(e) => {
            eprintln!("{e}");
            let _ = tx.send(Ev::InputDone);
        }
    }
}

/// Plays samples into the pipeline at real-time pace with 0.3 s of silence before and 1.5 s
/// after.
pub fn play_samples(audio: &[f32], tx: &Sender<Ev>) {
    let mut feed = vec![0.0f32; 4800];
    feed.extend_from_slice(audio);
    feed.extend(std::iter::repeat_n(0.0, 24_000));
    let start = Instant::now();
    for (i, chunk) in feed.chunks(320).enumerate() {
        let due = start + Duration::from_millis(20 * (i as u64 + 1));
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        if tx.send(Ev::Audio(chunk.to_vec(), Instant::now())).is_err() {
            return;
        }
    }
    let _ = tx.send(Ev::InputDone);
}

/// A reflex selection as the engine's `reflex stop` takes it.
fn sel_word(s: &skyclimb_reflex::runtime::Select) -> String {
    use skyclimb_reflex::runtime::Select;
    match s {
        Select::All => "all".into(),
        Select::Last => "last".into(),
        Select::Id(n) => format!("r{n}"),
        Select::Name(n) => n.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn my_words_from_the_settings_correct_what_was_heard() {
        let ws = vec![skyclimb_ui::settings::Word {
            word: "UdaySinh".into(),
            sounds_like: vec![],
            auto: false,
        }];
        let lex = skyclimb_vocab::Lexicon::new(&vocab_words(&ws));
        assert_eq!(lex.correct("search up uday singh").0, "search up UdaySinh");
        assert_eq!(lex.correct("what day is it today").0, "what day is it today");
        // "That's spelled U D A Y S I N H" keeps the listed casing.
        let w = skyclimb_vocab::spelled("U D A Y S I N H").unwrap();
        assert_eq!(skyclimb_vocab::spell::with_known_case(&w, &vocab_words(&ws)), "UdaySinh");
    }

    #[test]
    fn dictation_for_a_settings_field_keeps_the_words_as_said() {
        assert_eq!(settings_dictation("Type UdaySinh."), Some("UdaySinh".into()));
        assert_eq!(settings_dictation("write okay sky"), Some("okay sky".into()));
        assert_eq!(settings_dictation("type"), None);
        assert_eq!(settings_dictation("open settings"), None);
    }

    #[test]
    fn only_a_question_said_to_the_end_takes_a_spoken_answer() {
        // CR-4: a stopped or failed question never opens the spoken-answer window.
        use skyclimb_speak::Event as E;
        let q: skyclimb_speak::Utterance = 7;
        let at = Instant::now();
        assert_eq!(question_spoken(Some(q), &E::Finished { id: q, at }), Some(Some(at)));
        assert_eq!(
            question_spoken(
                Some(q),
                &E::Stopped {
                    id: q,
                    at,
                    spoken_chars: 3
                }
            ),
            Some(None)
        );
        assert_eq!(
            question_spoken(
                Some(q),
                &E::Failed {
                    id: q,
                    at,
                    error: "x".into()
                }
            ),
            Some(None)
        );
        assert_eq!(question_spoken(Some(q), &E::Finished { id: 8, at }), None);
        assert_eq!(question_spoken(None, &E::Finished { id: q, at }), None);
    }

    #[test]
    fn a_replaced_question_gets_no_answer_meant_for_the_old_one() {
        // R3-11: mouse-down or typing start recorded question a1; a2 replaced it.
        let old = Some(("a1".to_string(), "n1".to_string()));
        assert!(answer_bound(Some(&old), "a1", "n1"));
        assert!(!answer_bound(Some(&old), "a2", "n2"));
        assert!(!answer_bound(Some(&old), "a1", "n9"));
        // Typing began with no question shown.
        assert!(!answer_bound(Some(&None), "a2", "n2"));
    }

    #[test]
    fn a_spoken_answer_needs_segment_onset_and_question() {
        // H3: all three or nothing.
        let said = Instant::now();
        let later = said + Duration::from_millis(50);
        let rec = |seg: Option<u64>, asked: Option<&str>, start: Instant| Rec {
            seg,
            asked: asked.map(String::from),
            speech_start: Some(start),
            ..Rec::default()
        };
        assert!(spoken_answer_counts(
            &rec(Some(4), Some("a1"), later),
            Some(5),
            "a1",
            Some(said),
            false
        ));
        // No segment id (the ElevenLabs backend): ignored.
        assert!(!spoken_answer_counts(&rec(None, Some("a1"), later), None, "a1", Some(said), false));
        // Another segment came in between (overlapping speech).
        assert!(!spoken_answer_counts(
            &rec(Some(4), Some("a1"), later),
            Some(6),
            "a1",
            Some(said),
            false
        ));
        // The onset was recorded for an earlier question.
        assert!(!spoken_answer_counts(
            &rec(Some(4), Some("a0"), later),
            Some(5),
            "a1",
            Some(said),
            false
        ));
        // The onset came before the question was said in full, or it was never said in full.
        assert!(!spoken_answer_counts(
            &rec(Some(4), Some("a1"), said - Duration::from_millis(5)),
            Some(5),
            "a1",
            Some(said),
            false
        ));
        assert!(!spoken_answer_counts(&rec(Some(4), Some("a1"), later), Some(5), "a1", None, false));
        // After a joiner.
        assert!(!spoken_answer_counts(
            &rec(Some(4), Some("a1"), later),
            Some(5),
            "a1",
            Some(said),
            true
        ));
    }

    fn test_core() -> (Core, Receiver<Ev>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let o = CoreOpts {
            input: Input::Text,
            stt: SttChoice::Local {
                model_dir: PathBuf::new(),
                stt: Default::default(),
                listen: Default::default(),
            },
            release: crate::release::ReleaseOpts::default(),
            brain: BrainChoice::None,
            control: ControlChoice::Stub,
            console_transcripts: false,
            perceive: false,
            keyterm_titles: false,
            autostart: false,
            unload_after: None,
            speak: crate::speech::Verbosity::Off,
            speak_silent: true,
            barge_db: -32.0,
            instant: false,
            allowed: Some(Vec::new()),
            report: true,
            listen_at_start: crate::ui::Listen::Listening,
            mic: None,
            cues: Some(false),
            keys: Default::default(),
            persist: false,
            fixed_code: None,
            voiceid_profile: None,
            other_audio: None,
        };
        (Core::new(o, tx, None, String::new()), rx)
    }

    /// Handles events and ticks until `done` holds; panics after `secs`.
    fn pump(c: &mut Core, rx: &Receiver<Ev>, secs: u64, what: &str, done: fn(&Core) -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while !done(c) {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(ev) => c.handle(ev),
                Err(_) => c.tick(),
            }
        }
    }

    /// The stub scenario for tasks side by side: a long task runs in the first session, an
    /// independent one starts beside it in a warm spare and ends first, a follow-up goes to the
    /// task it is about, and a bare stop ends everything. Stub sessions only: no model, no engine.
    #[test]
    fn independent_work_runs_beside_the_running_task_and_stop_ends_all() {
        let (mut c, rx) = test_core();
        c.brain = Some(Box::new(StubBrain::spawn(c.tx.clone())));
        c.side.stub = true;
        c.ui_set.parallel_tasks = 3;
        pump(&mut c, &rx, 10, "the first session", |c| c.primed);
        pump(&mut c, &rx, 10, "a warm spare", |c| c.side.pool.free("stub").is_some());
        // A long task (the stub works 5 s on an invoice) in the first session.
        c.on_line("find the latest invoice", Instant::now());
        pump(&mut c, &rx, 10, "the first task", |c| c.task_running());
        c.side.main.as_mut().expect("the first task is known").1 = 0x10;
        // Independent work said while it runs: a session of its own, at once, not queued.
        std::thread::sleep(NEW_TASK_GAP);
        c.on_line("open the calculator", Instant::now());
        pump(&mut c, &rx, 10, "the task beside it", |c| !c.side.tasks.is_empty());
        assert!(c.queue.is_empty(), "nothing waits in the queue");
        assert_eq!(c.side.tasks[0].n, 2);
        assert!(c.task_running(), "the first task still runs");
        // A follow-up on the side task goes to its session.
        let slot = c.side.tasks[0].slot;
        c.side.tasks[0].fg = crate::sys::foreground();
        c.on_line("and make it bigger", Instant::now());
        pump(&mut c, &rx, 10, "the follow-up", |c| {
            c.side.tasks.first().is_none_or(|t| t.clauses.len() >= 2)
        });
        if let Some(t) = c.side.tasks.first() {
            assert_eq!(t.slot, slot);
        }
        // The side task ends on its own, long before the first one.
        pump(&mut c, &rx, 10, "the side task's end", |c| c.side.tasks.is_empty());
        assert!(c.task_running(), "the first task is still running after the side task ended");
        assert!(
            c.recs.iter().any(|r| r["path"] == "parallel"),
            "the side task was recorded as run alongside"
        );
        // A second independent task, then a bare stop: both end.
        c.on_line("rename the report to final", Instant::now());
        pump(&mut c, &rx, 10, "a second side task", |c| !c.side.tasks.is_empty());
        c.cancel("Stopped");
        assert!(c.side.tasks.is_empty(), "a bare stop ends the tasks beside the first");
        pump(&mut c, &rx, 10, "the first task's end", |c| !c.task_running());
    }

    /// Sounds off (the default): a task makes no sound at all. Sounds on: one sound per task,
    /// when it ends, never one per step or when it is heard.
    #[test]
    fn sounds_are_off_by_default_and_one_per_task_when_on() {
        assert!(!crate::settings::Settings::default().cues);
        assert!(!skyclimb_ui::Settings::default().sounds);
        let (mut c, rx) = test_core();
        c.brain = Some(Box::new(StubBrain::spawn(c.tx.clone())));
        pump(&mut c, &rx, 10, "the session", |c| c.primed);
        let run = |c: &mut Core, line: &str| {
            c.on_line(line, Instant::now());
            pump(c, &rx, 10, "the task", |c| c.task_running());
            pump(c, &rx, 10, "the task's end", |c| !c.task_running());
            crate::cues::take_played()
        };
        c.set_cues(false);
        assert_eq!(run(&mut c, "what is the weather like"), vec![], "sounds off: nothing plays");
        // Spoken "sounds on" works at once.
        c.on_line("sounds on", Instant::now());
        assert!(crate::cues::is_on());
        assert_eq!(run(&mut c, "what is the weather like today"), vec![Cue::Done]);
        c.on_line("sounds off", Instant::now());
        assert!(!crate::cues::is_on());
        assert_eq!(run(&mut c, "what is the weather like tomorrow"), vec![]);
    }

    #[test]
    fn with_one_task_at_a_time_a_second_task_is_queued_as_before() {
        let (mut c, rx) = test_core();
        c.brain = Some(Box::new(StubBrain::spawn(c.tx.clone())));
        c.side.stub = true;
        c.ui_set.parallel_tasks = 1;
        pump(&mut c, &rx, 10, "the first session", |c| c.primed);
        c.on_line("find the latest invoice", Instant::now());
        pump(&mut c, &rx, 10, "the first task", |c| c.task_running());
        std::thread::sleep(NEW_TASK_GAP);
        c.on_line("open the calculator", Instant::now());
        pump(&mut c, &rx, 10, "the queue", |c| !c.queue.is_empty());
        assert!(c.side.links.is_empty() && c.side.tasks.is_empty(), "no session beside the first");
        c.cancel("Stopped");
    }

    #[test]
    fn a_failed_mode_acknowledgement_runs_nothing() {
        // R4-13: while the switch waits for the engine, no task goes out; when the engine does
        // not confirm it, the request that came with it is dropped and the mode stays.
        let (mut c, _rx) = test_core();
        let now = Instant::now();
        c.on_line("show me how to change the wallpaper", now);
        let id = c.mode_wait.as_ref().map(|(id, _)| *id).expect("switch pending");
        c.on_line("open the downloads folder", now);
        assert!(c.clauses.is_empty(), "nothing dispatched while the switch is pending");
        assert!(c.recs.iter().any(|r| r["line"] == MODE_PENDING));
        c.on_control(id, "mode guide", Err(format!("{}lost", control::UNKNOWN)), now, now);
        assert!(c.mode_wait.is_none());
        assert!(!c.guide, "the mode did not change");
        assert!(c.clauses.is_empty());
        assert!(c.recs.iter().any(|r| r["path"] == "mode_failed"));
    }

    #[test]
    fn r5_6_a_mode_change_holds_every_path_and_is_reconciled_after_a_cancel() {
        let (mut c, _rx) = test_core();
        let now = Instant::now();
        c.on_line("show me how to change the wallpaper", now);
        let id = c.mode_wait.as_ref().map(|(id, _)| *id).expect("switch pending");
        c.sync_blocked();
        assert!(c.commands.blocked, "local commands and speculation wait for the switch");
        // An answer that names another mode does not confirm the switch.
        let mut wrong = c.mode_wait.take().map(|(_, w)| w).unwrap();
        c.on_mode_reply(
            "mode guide",
            &Ok("mode act".into()),
            std::mem::replace(&mut wrong, ModeWait::Line(String::new(), now, Rec::default())),
        );
        assert!(!c.guide);
        // A correction drops the request; the switch already sent is still read when it answers.
        c.on_line("show me how to change the wallpaper", now);
        let id2 = c.mode_wait.as_ref().map(|(id, _)| *id).expect("switch pending");
        assert_ne!(id, id2);
        c.cancel_local("corrected");
        assert!(c.mode_pending(), "the mode is not known until the engine answers");
        c.sync_blocked();
        assert!(c.commands.blocked);
        c.on_control(id2, "mode guide", Ok("mode guide".into()), now, now);
        assert!(c.guide, "the switch took effect, so the pop-up follows it");
        assert!(!c.mode_pending());
        assert!(c.clauses.is_empty(), "the cancelled request never ran");
    }

    #[test]
    fn r6_9_ending_a_guide_cancels_the_task_without_a_stop() {
        let (mut c, _rx) = test_core();
        let now = Instant::now();
        c.guide_run = Some(GuideRun {
            id: "g1".into(),
            step: 1,
            of: 3,
            ..Default::default()
        });
        c.clauses.push(Clause {
            id: 1,
            text: "show me how to export".into(),
            stable: now,
            speech_end: None,
            sent: Some(now),
            took: None,
            first_tool: false,
            done: false,
            rec: Rec::default(),
            qid: None,
        });
        assert!(c.task_running());
        let mut rec = Rec::default();
        assert!(c.guide_clause("stop the guide", &mut rec));
        assert_eq!(c.stopped, None, "ending the guide is no emergency stop: nothing to resume");
        assert!(!c.task_running(), "the model task was cancelled");
        // Bare "stop" still stops the engine.
        c.cancel("Stopped");
        assert!(c.stopped.is_some());
    }

    #[test]
    fn replies_are_shown_by_kind_and_speech_turns_on_by_voice() {
        assert_eq!(reply_kind("Export is in the File menu.", false), "answer");
        assert_eq!(reply_kind("Which folder? ", false), "question");
        assert_eq!(reply_kind("Could not find Export.", true), "failed");
        // A session that began silent (the default) starts speaking on "talk to me" and stops again.
        let (mut c, _rx) = test_core();
        assert_eq!(c.voice.verbosity, Verbosity::Off);
        c.do_ctl(Ctl::Voice(true));
        assert_eq!(c.voice.verbosity, Verbosity::Brief);
        assert!(c.voice.replies_on());
        assert_eq!(c.ui_set.replies, skyclimb_ui::settings::Replies::Brief);
        c.do_ctl(Ctl::Voice(false));
        assert!(!c.voice.replies_on());
        assert_eq!(c.ui_set.replies, skyclimb_ui::settings::Replies::Off);
    }

    #[test]
    fn stop_generations_only_move_forward() {
        // R4-4, R4-5: no deferred resume; a newer stop moves the generation on; resume events
        // and replies for an older stop change nothing.
        let (mut c, _rx) = test_core();
        let now = Instant::now();
        c.stopped = Some(0);
        assert!(!c.resume_engine(), "no resume before the engine names its stop");
        c.on_engine_stopped(5, now);
        assert_eq!(c.stopped, Some(5));
        c.on_engine_stopped(3, now);
        assert_eq!(c.stopped, Some(5), "an older stop event never moves it back");
        c.on_engine_stopped(6, now);
        assert_eq!(c.stopped, Some(6), "a newer stop while stopped moves it on");
        c.on_guide(json!({ "event": "engine_resumed", "generation": 5 }), now);
        assert_eq!(c.stopped, Some(6), "a stale resume event is ignored");
        c.on_control(1, "resume g5", Ok("resumed g5".into()), now, now);
        assert_eq!(c.stopped, Some(6), "a stale resume reply is ignored");
        c.on_guide(json!({ "event": "engine_resumed", "generation": 6 }), now);
        assert_eq!(c.stopped, None);
    }

    #[test]
    fn approval_ids_come_only_from_the_reply_head() {
        assert_eq!(
            needs_approval_id("NEEDS_APPROVAL id=a7: press enter in w1 \"x\"").as_deref(),
            Some("a7")
        );
        assert_eq!(needs_approval_id("refused: NEEDS_APPROVAL id=a7: x"), None);
        assert_eq!(needs_approval_id("NEEDS_APPROVAL id=b7: x"), None);
        assert_eq!(needs_approval_id("NEEDS_APPROVAL id=a: x"), None);
    }
}
