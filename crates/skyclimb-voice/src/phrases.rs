//! Small whole-utterance rules the pop-up applies itself: approval answers, guide/act mode,
//! pointing words and the queue commands. Anything that does not match exactly is left alone.

fn words(s: &str) -> Vec<String> {
    s.split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    /// Not a clear answer: the approval stays pending.
    Unclear,
}

const YES: &[&str] = &[
    "yes",
    "yeah",
    "yep",
    "yup",
    "sure",
    "go ahead",
    "do it",
    "okay go ahead",
    "ok go ahead",
    "approve",
    "approved",
    "allow it",
    "confirm",
];
const NO: &[&str] = &[
    "no",
    "nope",
    "cancel",
    "don't",
    "dont",
    "do not",
    "deny",
    "stop",
    "never mind",
    "nevermind",
    "don't do it",
    "do not do it",
    "no don't",
    "no cancel",
    "no stop",
    "cancel it",
    "cancel that",
];
/// Words allowed after a leading "yes" ("yes send it", "yes go ahead", "yes please"), plus what the
/// recogniser has been heard to make of "send it" and "go ahead" ("yes end up", "yes sent it", "yes
/// and it", "yes go head"). Only filler and verbs of the question can follow the "yes": any other
/// word ("yes but change the subject") leaves the answer unclear.
const YES_TAIL: &[&str] = &[
    "send", "it", "do", "go", "ahead", "please", "that", "this", "delete", "submit", "post", "pay", "buy", "close", "remove", "confirm",
    "allow", "approve", "sure", // heard for "send it" / "go ahead":
    "end", "up", "sent", "and", "in", "an", "said", "cent", "sending", "head", "ahed", "at", "it's", "its", "is", "ended", "senate", "to",
];
/// Leading words that mean yes. "yeah" and its spellings come out of the recogniser for "yes".
const YES_LEAD: &[&str] = &["yes", "yeah", "yep", "yup", "yea", "yah", "ya", "yess", "yes's"];
/// Words allowed after a leading "no"/"don't" ("don't send it", "no don't delete that").
const NO_TAIL: &[&str] = &[
    "send", "it", "do", "that", "this", "delete", "submit", "post", "pay", "buy", "close", "remove", "don't", "dont", "cancel", "stop",
    "please", "thanks", "thank", "you",
];

/// A clear whole-utterance answer to an approval question.
pub fn answer(text: &str) -> Answer {
    let w = words(text);
    if w.is_empty() || w.len() > 5 {
        return Answer::Unclear;
    }
    let joined = w.join(" ");
    if YES.contains(&joined.as_str()) {
        return Answer::Yes;
    }
    if NO.contains(&joined.as_str()) {
        return Answer::No;
    }
    let first = w[0].as_str();
    let rest = &w[1..];
    // A clear "yes" first; after it, only words of the question or their mishearings.
    if YES_LEAD.contains(&first) && rest.iter().all(|x| YES_TAIL.contains(&x.as_str())) {
        return Answer::Yes;
    }
    // "know" and "nah" for "no": a refusal is always safe to accept.
    if w.len() == 1 && matches!(first, "know" | "nah" | "naw" | "nope" | "denny" | "denied") {
        return Answer::No;
    }
    // "no send it" could mean either: after a bare "no" only another refusal may follow.
    let no_then = |r: &[String]| {
        r.first()
            .is_none_or(|x| matches!(x.as_str(), "don't" | "dont" | "cancel" | "stop" | "thanks" | "thank" | "please"))
    };
    if (matches!(first, "don't" | "dont") || (matches!(first, "no" | "nope") && no_then(rest)))
        && rest.iter().all(|x| NO_TAIL.contains(&x.as_str()))
    {
        return Answer::No;
    }
    if first == "do" && rest.first().is_some_and(|x| x == "not") && rest[1..].iter().all(|x| NO_TAIL.contains(&x.as_str())) {
        return Answer::No;
    }
    Answer::Unclear
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Guide,
    Act,
}

/// "show me how ...", "just show me" switch to guide mode; "do it for me" to act mode.
pub fn mode(text: &str) -> Option<Mode> {
    let w = words(text);
    // R3-17: a negation anywhere ("don't do it for me", "never mind, do it for me... no stop")
    // means no switch.
    const NEG: &[&str] = &[
        "don't",
        "dont",
        "do not",
        "not",
        "never",
        "stop",
        "no",
        "cancel",
        "won't",
        "shouldn't",
    ];
    let j = w.join(" ");
    if w.iter().any(|x| NEG.contains(&x.as_str())) || j.contains("do not") {
        return None;
    }
    if j.starts_with("show me how") || j.starts_with("just show me") || j == "show me" {
        Some(Mode::Guide)
    } else if matches!(
        ["okay ", "ok ", "alright ", "actually "]
            .iter()
            .find_map(|p| j.strip_prefix(p))
            .unwrap_or(&j),
        "do it for me" | "please do it for me" | "do it for me please" | "you do it" | "just do it for me" | "can you do it for me"
    ) {
        // Act mode is the one that changes things: only these whole phrases switch to it.
        Some(Mode::Act)
    } else {
        None
    }
}

/// The index of the word that points at something on screen ("click this", "what is that",
/// "move it here"), if any. "this window" and friends are left to the window commands, and
/// "that" as a conjunction ("make sure that the ...") does not point.
pub fn pointing_word(text: &str) -> Option<usize> {
    let w = words(text);
    const NOT_AFTER_THAT: &[&str] = &[
        "the", "a", "an", "i", "you", "we", "they", "he", "she", "it", "is", "was", "will", "would", "can", "should", "my", "your", "our",
        "their", "there", "this", "these", "those", "all", "every",
    ];
    const WHOLE: &[&str] = &["window", "windows", "app", "apps", "screen", "monitor", "display"];
    const NUMBERS: &[&str] = &["two", "three", "four", "both", "2", "3", "4"];
    for (i, x) in w.iter().enumerate() {
        let next = w.get(i + 1).map(String::as_str);
        let prev = i.checked_sub(1).map(|p| w[p].as_str());
        let hit = match x.as_str() {
            "here" | "there" => !matches!(prev, Some("is" | "are" | "over" | "from")) || i + 1 == w.len(),
            // "this window", "these two windows", "this other app" are window commands.
            "this" | "these" | "those" => {
                !w[i + 1..].iter().take(2).any(|n| WHOLE.contains(&n.as_str()))
                    && !next.is_some_and(|n| NUMBERS.contains(&n))
                    && prev != Some("all")
            }
            "that" => {
                !next.is_some_and(|n| WHOLE.contains(&n) || NOT_AFTER_THAT.contains(&n))
                    && !matches!(prev, Some("so" | "sure" | "think" | "say" | "said"))
            }
            "that's" | "it's" => false,
            _ => false,
        };
        if hit {
            return Some(i);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueCmd {
    /// Run the newest queued task before the others.
    First,
    /// Drop the newest queued task.
    Skip,
}

pub fn queue_command(text: &str) -> Option<QueueCmd> {
    match words(text).join(" ").as_str() {
        "do that first" | "do this first" | "do that one first" => Some(QueueCmd::First),
        "skip that" | "skip this" | "skip that one" | "skip it" => Some(QueueCmd::Skip),
        _ => None,
    }
}

/// A clear request to resume after a stop: the whole utterance is "resume", "continue" or
/// "go on" ("please" allowed). Anything longer is a new task, which does not resume.
pub fn resume(text: &str) -> bool {
    let w: Vec<String> = words(text).into_iter().filter(|w| w != "please").collect();
    // "presume" and "resumed" are what the recogniser has made of "resume".
    matches!(w.join(" ").as_str(), "resume" | "continue" | "go on" | "presume" | "resumed")
}

/// A question whose answer should be spoken ("what is this", "where is the export button").
pub fn is_question(text: &str) -> bool {
    let w = words(text);
    text.trim_end().ends_with('?')
        || w.first().is_some_and(|f| {
            matches!(
                f.as_str(),
                "what"
                    | "what's"
                    | "why"
                    | "how"
                    | "where"
                    | "where's"
                    | "which"
                    | "who"
                    | "when"
                    | "is"
                    | "are"
                    | "can"
                    | "could"
                    | "does"
                    | "should"
                    | "explain"
                    | "tell"
            )
        })
}

/// What the user can say (or type) while a guide runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideCmd {
    Next,
    Back,
    Repeat,
    DoStep,
    DoRest,
    Why,
    Stop,
    Pause,
    Resume,
}

impl GuideCmd {
    /// The control pipe word (`guide <word>`), or None for what the pop-up answers itself.
    pub fn pipe_word(self) -> Option<&'static str> {
        Some(match self {
            Self::Next => "next",
            Self::Back => "back",
            Self::Repeat => "repeat",
            Self::DoStep => "do-step",
            Self::DoRest => "do-rest",
            Self::Stop => "stop",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Why => return None,
        })
    }
}

/// A whole-utterance guide command. Used only while a guide runs.
pub fn guide_command(text: &str) -> Option<GuideCmd> {
    let w = words(text);
    // Leading fillers ("okay next", "please go back") do not change the command.
    let start = w
        .iter()
        .take_while(|x| matches!(x.as_str(), "okay" | "ok" | "please" | "now" | "and" | "so" | "um" | "uh"))
        .count();
    let j = w[start..].join(" ");
    let j = j.trim_end_matches(" please").trim_end_matches(" now");
    Some(match j {
        "next" | "next step" | "skip" | "skip it" | "skip this" | "skip this step" | "skip that step" | "done" | "i did it"
        | "i've done it" => GuideCmd::Next,
        "go back" | "back" | "previous" | "previous step" | "back one step" | "undo that step" => GuideCmd::Back,
        "repeat" | "repeat that" | "say that again" | "again" | "what was that" | "come again" | "pardon" => GuideCmd::Repeat,
        "do this step for me"
        | "do this one for me"
        | "do this for me"
        | "do that step for me"
        | "do it for me"
        | "you do it"
        | "do this step"
        | "do the step for me" => GuideCmd::DoStep,
        "do the rest" | "do the rest for me" | "finish it" | "finish it for me" | "you do the rest" | "do all of it" => GuideCmd::DoRest,
        "why" | "why that" | "why this" | "why do i need this" | "why do i need that" | "what for" | "why is that" => GuideCmd::Why,
        // R4-11: a bare "stop" (or "cancel", "never mind") is the emergency stop, never only the
        // guide's: it is not matched here. Ending only the guide takes words that name it.
        "stop the guide" | "stop guiding" | "end the guide" | "quit the guide" | "exit the guide" | "close the guide" | "that's enough" => {
            GuideCmd::Stop
        }
        "pause" | "wait" | "hold on" | "one moment" | "one sec" => GuideCmd::Pause,
        "continue" | "resume" | "go on" | "carry on" | "keep going" | "i'm back" => GuideCmd::Resume,
        _ => return None,
    })
}

/// A spoken command for the pop-up itself. Each is a whole utterance; anything longer or
/// different goes on as a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ctl {
    /// Stop listening until a click, the hotkey or the menu wakes it.
    Sleep,
    /// Stop capturing audio altogether.
    MicOff,
    /// Guide (true) or act (false) mode, by name.
    Mode(bool),
    RepeatQuestion,
    Hide(bool),
    /// Asks "Quit skyclimb?"; a spoken yes quits.
    Quit,
    Help,
    Voice(bool),
    Sounds(bool),
    /// Use microphone N from the list (1 is the first named device; 0 is the default).
    MicNumber(usize),
    MicDefault,
    /// Use the microphone whose name has these words.
    MicName(String),
    /// Say which microphone is in use and list the others.
    WhichMic,
    /// The next microphone in the list.
    NextMic,
    /// The next reply voice in the list ("next voice", "change voice").
    NextVoice,
    /// "learn my voice": where voice recognition is set up.
    LearnVoice,
    /// The reply voice whose name has these words ("use the aria voice").
    VoiceName(String),
    /// "use Michael": a reply voice if one is called that, otherwise not a pop-up command.
    MaybeVoice(String),
    /// The voice before the current one in the list.
    PrevVoice,
    /// Each suggested voice says its name, until told to stop.
    PreviewVoices,
    /// Start listening (said while listening, it changes nothing).
    Wake,
    /// Resume after a stop (only while stopped; handled where stops are).
    Resume,
    /// Spoken replies: brief (false) or full (true).
    Replies(bool),
    /// A feature that comes later, said plainly.
    NotYet(&'static str),
    /// A short answer that needs no action ("Nothing to scratch.").
    Say(&'static str),
    /// Open the settings window, at a section when one is named.
    Settings(Option<String>),
    CloseSettings,
    /// Dictation started or ended (the intent stream keeps the state).
    Dictation(bool),
    /// "What time is it": said from the clock.
    Time,
    /// "Clear the screen": the captions and every mark the agent drew go.
    ClearScreen,
    /// "Show that again": the last answer's marks and caption come back.
    ShowAgain,
    /// "Stop that one" (the newest task) or "stop task 2": one task of several, the others go on.
    StopTask(Option<u8>),
    /// "Add a word": the settings window at My words.
    MyWords,
    /// "Use sonnet" / "use opus": the Claude model for the next session (applied by a restart).
    UseModel(&'static str),
    /// "That's spelled ..." (the word) or "spell that" (the letters come next).
    Spell(Option<String>),
    /// Bypass mode on ("stop asking me") or off ("ask me again", back to Only the dangerous ones).
    Bypass(bool),
}

fn number(w: &str) -> Option<usize> {
    Some(match w {
        "one" | "1" | "won" => 1,
        "two" | "2" | "to" | "too" => 2,
        "three" | "3" => 3,
        "four" | "4" | "for" => 4,
        "five" | "5" => 5,
        "six" | "6" => 6,
        "seven" | "7" => 7,
        "eight" | "8" => 8,
        "nine" | "9" => 9,
        _ => return None,
    })
}

/// The pop-up command a whole utterance is, if any. A leading "okay", "please", "hey" or
/// "skyclimb" and a trailing "please" are allowed.
pub fn control(text: &str) -> Option<Ctl> {
    let w = words(text);
    let start = w
        .iter()
        .take_while(|x| matches!(x.as_str(), "okay" | "ok" | "please" | "hey" | "skyclimb" | "sky" | "climb" | "now"))
        .count();
    let rest: Vec<&str> = w[start..].iter().map(String::as_str).filter(|x| *x != "please").collect();
    let j = rest.join(" ");
    let j = j.as_str();
    // "That's spelled U D A Y S I N H" / "spell that": correct the last phrase.
    for p in [
        "that's spelled ",
        "that is spelled ",
        "it's spelled ",
        "it is spelled ",
        "spelled ",
        "spell that ",
        "spell it ",
        "spelling ",
    ] {
        if let Some(letters) = j.strip_prefix(p) {
            return skyclimb_vocab::spelled(letters).map(|w| Ctl::Spell(Some(w)));
        }
    }
    // "Stop task two": one task of several. Bare "stop" stops everything (handled before this).
    if let Some(n) = j.strip_prefix("stop task ").or_else(|| j.strip_prefix("cancel task ")) {
        let n = match n {
            "1" | "one" => 1,
            "2" | "two" | "to" | "too" => 2,
            "3" | "three" => 3,
            "4" | "four" | "for" => 4,
            "5" | "five" => 5,
            "6" | "six" => 6,
            "7" | "seven" => 7,
            "8" | "eight" => 8,
            "9" | "nine" => 9,
            _ => return None,
        };
        return Some(Ctl::StopTask(Some(n)));
    }
    let c = match j {
        "stop that one" | "cancel that one" | "stop that task" | "cancel that task" | "stop the last one" => Ctl::StopTask(None),
        "spell that" | "spell it" | "let me spell it" | "let me spell that" => Ctl::Spell(None),
        "use opus" | "switch to opus" | "use the opus model" | "use claude opus" => Ctl::UseModel("opus"),
        "use sonnet" | "switch to sonnet" | "use the sonnet model" | "use claude sonnet" => Ctl::UseModel("sonnet"),
        "use haiku" | "switch to haiku" | "use the haiku model" => Ctl::UseModel("haiku"),
        "add a word" | "add a new word" | "add word" | "my words" | "open my words" | "show my words" | "add a name" => Ctl::MyWords,
        "go to sleep"
        | "stop listening"
        | "sleep"
        | "pause listening"
        | "mute"
        | "mute yourself"
        | "mute the mic"
        | "mute the microphone"
        | "mute mic"
        | "mute microphone"
        | "you can sleep"
        | "take a break" => Ctl::Sleep,
        "turn off the microphone"
        | "turn the microphone off"
        | "turn off the mic"
        | "turn the mic off"
        | "microphone off"
        | "mic off"
        | "switch off the microphone"
        | "switch the microphone off"
        | "disable the microphone"
        | "turn off microphone" => Ctl::MicOff,
        "guide mode" | "switch to guide mode" | "use guide mode" | "go to guide mode" | "guide me mode" => Ctl::Mode(true),
        // "ack mode" and "ac mode" are what the recogniser has made of "act mode".
        "act mode"
        | "switch to act mode"
        | "use act mode"
        | "go to act mode"
        | "action mode"
        | "switch to action mode"
        | "ack mode"
        | "ac mode" => Ctl::Mode(false),
        "repeat the question"
        | "what was the question"
        | "say the question again"
        | "repeat your question"
        | "what's the question"
        | "what are you asking" => Ctl::RepeatQuestion,
        "hide the bar" | "hide yourself" | "hide skyclimb" | "hide the pop up" | "hide the popup" | "go away" => Ctl::Hide(true),
        "show the bar" | "show yourself" | "show skyclimb" | "show the pop up" | "show the popup" | "come back" => Ctl::Hide(false),
        "quit skyclimb" | "exit skyclimb" | "close skyclimb" | "quit sky climb" | "exit sky climb" | "close sky climb" => Ctl::Quit,
        "what can i say" | "help" | "what can you do" | "what are the commands" | "show the commands" | "list the commands" => Ctl::Help,
        "voice replies off"
        | "turn off voice replies"
        | "be quiet"
        | "quiet please"
        | "no voice replies"
        | "voice off"
        | "stop talking"
        | "don't talk"
        | "dont talk" => Ctl::Voice(false),
        "voice replies on" | "turn on voice replies" | "talk to me" | "voice on" | "start talking" | "speak to me" => Ctl::Voice(true),
        "clear the screen" | "hide the marks" | "clear the marks" | "clear the drawings" | "dismiss" | "dismiss that" => Ctl::ClearScreen,
        "show that again" | "show me that again" | "show it again" | "draw that again" => Ctl::ShowAgain,
        "sounds off" | "turn off the sounds" | "turn the sounds off" | "no sounds" => Ctl::Sounds(false),
        "sounds on" | "turn on the sounds" | "turn the sounds on" => Ctl::Sounds(true),
        "which microphone"
        | "which mic"
        | "which microphone am i using"
        | "which mic am i using"
        | "list microphones"
        | "list the microphones"
        | "what microphones are there"
        | "show the microphones" => Ctl::WhichMic,
        "use the default microphone" | "use the default mic" | "default microphone" | "switch to the default microphone" => Ctl::MicDefault,
        "learn my voice" | "learn my voice please" | "enrol my voice" | "enroll my voice" | "recognise my voice" | "recognize my voice" => {
            Ctl::LearnVoice
        }
        "next voice" | "change voice" | "change the voice" | "change your voice" | "another voice" | "switch voice"
        | "try another voice" => Ctl::NextVoice,
        "previous voice" | "last voice" | "go back a voice" | "the voice before" | "back to the last voice" => Ctl::PrevVoice,
        "preview voices"
        | "preview the voices"
        | "play the voices"
        | "let me hear the voices"
        | "let me hear the other voices"
        | "what voices are there"
        | "which voices are there" => Ctl::PreviewVoices,
        // Small talk and the time: answered here at once, with no model turn.
        "can you hear me" | "are you there" | "are you listening" | "hello" | "hi" | "hello there" | "you there" => {
            Ctl::Say("Yes, I'm listening. What should I do?")
        }
        "thank you" | "thanks" | "thank you very much" | "thanks a lot" | "thank you so much" => Ctl::Say("You're welcome."),
        "what time is it" | "what's the time" | "what is the time" | "tell me the time" | "what time is it now" => Ctl::Time,
        "bypass mode on"
        | "bypass mode"
        | "turn on bypass mode"
        | "turn bypass mode on"
        | "bypass on"
        | "stop asking me"
        | "stop asking"
        | "don't ask me"
        | "don't ask me anymore"
        | "no more questions" => Ctl::Bypass(true),
        "bypass mode off"
        | "turn off bypass mode"
        | "turn bypass mode off"
        | "bypass off"
        | "ask me again"
        | "start asking again"
        | "ask me first"
        | "ask before risky steps" => Ctl::Bypass(false),
        _ => {
            // "use microphone 2", "switch to mic two", "use the jabra microphone".
            let lead = ["use", "switch to", "change to", "pick", "select"]
                .iter()
                .find_map(|p| j.strip_prefix(&format!("{p} ")))?;
            let named = !lead.starts_with("the ");
            let lead = lead.strip_prefix("the ").unwrap_or(lead);
            let parts: Vec<&str> = lead.split(' ').collect();
            match parts.as_slice() {
                ["microphone" | "mic" | "microphone number" | "mic number", n] => Ctl::MicNumber(number(n)?),
                ["microphone" | "mic", "number", n] => Ctl::MicNumber(number(n)?),
                [name @ .., "microphone" | "mic"] if !name.is_empty() && name.len() <= 4 => Ctl::MicName(name.join(" ")),
                [name @ .., "voice"] if !name.is_empty() && name.len() <= 4 => Ctl::VoiceName(name.join(" ")),
                // "use Michael": a voice only when one has that name (the core checks; any other
                // "use ..." goes on as a request).
                [name] if named && !name.is_empty() => Ctl::MaybeVoice(name.to_string()),
                _ => return None,
            }
        }
    };
    Some(c)
}

/// The clause with its leading address word taken off ("Sky, close this" gives "close this"),
/// or None when it does not start with one. "hey sky", "okay sky" and "skye" count too.
pub fn addressed(text: &str) -> Option<String> {
    let t = text.trim_start();
    let lower = t.to_lowercase();
    for p in ["hey sky", "okay sky", "ok sky", "skye", "sky"] {
        if let Some(rest) = lower.strip_prefix(p)
            && rest.chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '\'')
        {
            // Lower-casing keeps byte lengths for these ASCII words.
            let rest = t[p.len()..].trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | ':' | '!'));
            return (!rest.is_empty()).then(|| rest.to_string());
        }
    }
    None
}

/// How a spoken challenge code was said along with a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeSaid {
    /// The code, in order, and nothing else of digits.
    Right,
    /// Digits that are not the code.
    Wrong,
    /// No digits at all.
    Missing,
}

/// One spoken digit word. `loose` also takes the words a recogniser makes of digits ("for", "to").
fn digit(w: &str, loose: bool) -> Option<String> {
    let d = match w {
        "zero" => "0",
        "one" => "1",
        "two" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",
        "oh" | "o" | "won" | "to" | "too" | "for" | "fore" | "ate" if loose => match w {
            "oh" | "o" => "0",
            "won" => "1",
            "to" | "too" => "2",
            "for" | "fore" => "4",
            _ => "8",
        },
        x if !x.is_empty() && x.len() <= 2 && x.chars().all(|c| c.is_ascii_digit()) => return Some(x.to_string()),
        _ => return None,
    };
    Some(d.to_string())
}

/// "forty seven", "forty-seven", "47": a two-digit number said as one.
fn tens(w: &[String]) -> Option<(String, usize)> {
    const TENS: &[&str] = &["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
    const TEENS: &[&str] = &[
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    let first = w.first()?;
    if let Some(i) = TEENS.iter().position(|t| t == first) {
        return Some((format!("1{i}"), 1));
    }
    let (head, tail) = match first.split_once('-') {
        Some((a, b)) => (a, Some(b)),
        None => (first.as_str(), None),
    };
    let t = TENS.iter().position(|x| !x.is_empty() && *x == head)?;
    let unit = match tail {
        Some(u) => digit(u, false).map(|d| (d, 1)),
        None => w.get(1).and_then(|u| digit(u, false)).filter(|d| d != "0").map(|d| (d, 2)),
    };
    Some(match unit {
        Some((d, n)) => (format!("{t}{d}"), n),
        None => (format!("{t}0"), 1),
    })
}

/// Finds the challenge `code` (two digits) in a spoken reply and returns the reply without it.
/// "yes, four seven", "yes 47", "yes forty seven" and "yes for seven" all carry 47.
pub fn take_code(text: &str, code: &str) -> (String, CodeSaid) {
    let w: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == ',' || c == '.')
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-')
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect();
    // Every run of digit words, read strictly and loosely: a run that spells the code is taken out.
    for start in 0..w.len() {
        for loose in [false, true] {
            let mut got = String::new();
            let mut i = start;
            while i < w.len() && got.len() < code.len() {
                if let Some((d, n)) = tens(&w[i..]) {
                    got.push_str(&d);
                    i += n;
                } else if let Some(d) = digit(&w[i], loose) {
                    got.push_str(&d);
                    i += 1;
                } else {
                    break;
                }
            }
            let next_is_digit = w.get(i).is_some_and(|x| digit(x, false).is_some() || tens(&w[i..]).is_some());
            if got == code && !next_is_digit {
                let rest: Vec<&str> = w[..start].iter().chain(&w[i..]).map(String::as_str).collect();
                return (rest.join(" "), CodeSaid::Right);
            }
        }
    }
    let rest: Vec<&str> = w
        .iter()
        .enumerate()
        .filter(|(i, x)| digit(x, false).is_none() && tens(&w[*i..]).is_none())
        .map(|(_, x)| x.as_str())
        .collect();
    let said = if rest.len() < w.len() { CodeSaid::Wrong } else { CodeSaid::Missing };
    (rest.join(" "), said)
}

/// The two digits of a code as words, for speech: "47" gives "four seven".
pub fn code_words(code: &str) -> String {
    const N: &[&str] = &["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"];
    code.chars()
        .filter_map(|c| c.to_digit(10))
        .map(|d| N[d as usize])
        .collect::<Vec<_>>()
        .join(" ")
}

/// The answer to a challenged question: yes counts only with the code, no never needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coded {
    Yes,
    No,
    /// A yes without the code (or with other digits): the question stays open.
    YesWithout(CodeSaid),
    Unclear,
}

pub fn coded_answer(text: &str, code: &str) -> Coded {
    if answer(text) == Answer::No {
        return Coded::No;
    }
    let (rest, said) = take_code(text, code);
    match (answer(&rest), said) {
        (Answer::Yes, CodeSaid::Right) => Coded::Yes,
        (Answer::Yes, s) => Coded::YesWithout(s),
        (Answer::No, _) => Coded::No,
        (Answer::Unclear, _) => Coded::Unclear,
    }
}

/// Words that mark a clause as continuing the running task rather than a new one.
pub fn continues(text: &str) -> bool {
    let w = words(text);
    matches!(
        w.first().map(String::as_str),
        Some("and" | "also" | "then" | "no" | "actually" | "instead" | "but" | "wait" | "sorry" | "plus")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pop_up_commands_are_whole_utterances() {
        for s in [
            "go to sleep",
            "Stop listening.",
            "okay go to sleep please",
            "mute",
            "Skyclimb, go to sleep",
        ] {
            assert_eq!(control(s), Some(Ctl::Sleep), "{s}");
        }
        for s in ["turn off the microphone", "mic off", "Turn the mic off."] {
            assert_eq!(control(s), Some(Ctl::MicOff), "{s}");
        }
        assert_eq!(control("guide mode"), Some(Ctl::Mode(true)));
        assert_eq!(control("switch to act mode"), Some(Ctl::Mode(false)));
        assert_eq!(control("repeat the question"), Some(Ctl::RepeatQuestion));
        assert_eq!(control("hide the bar"), Some(Ctl::Hide(true)));
        assert_eq!(control("next voice"), Some(Ctl::NextVoice));
        assert_eq!(control("change voice"), Some(Ctl::NextVoice));
        assert_eq!(control("use the supertonic voice"), Some(Ctl::VoiceName("supertonic".into())));
        assert_eq!(control("use the default voice"), Some(Ctl::VoiceName("default".into())));
        assert_eq!(control("show the bar"), Some(Ctl::Hide(false)));
        assert_eq!(control("quit skyclimb"), Some(Ctl::Quit));
        assert_eq!(control("What can I say?"), Some(Ctl::Help));
        assert_eq!(control("voice replies off"), Some(Ctl::Voice(false)));
        assert_eq!(control("Stop talking."), Some(Ctl::Voice(false)));
        assert_eq!(control("talk to me"), Some(Ctl::Voice(true)));
        assert_eq!(control("Clear the screen."), Some(Ctl::ClearScreen));
        assert_eq!(control("hide the marks"), Some(Ctl::ClearScreen));
        assert_eq!(control("show that again"), Some(Ctl::ShowAgain));
        assert_eq!(control("Stop that one."), Some(Ctl::StopTask(None)));
        assert_eq!(control("stop task two"), Some(Ctl::StopTask(Some(2))));
        assert_eq!(control("cancel task 3"), Some(Ctl::StopTask(Some(3))));
        assert_eq!(control("stop task banana"), None);
        assert_eq!(control("sounds on"), Some(Ctl::Sounds(true)));
        assert_eq!(control("use microphone 2"), Some(Ctl::MicNumber(2)));
        assert_eq!(control("switch to mic two"), Some(Ctl::MicNumber(2)));
        assert_eq!(control("use the default microphone"), Some(Ctl::MicDefault));
        assert_eq!(control("use the jabra microphone"), Some(Ctl::MicName("jabra".into())));
        assert_eq!(control("which microphone am I using"), Some(Ctl::WhichMic));
    }

    #[test]
    fn voice_picking_by_voice() {
        assert_eq!(control("previous voice"), Some(Ctl::PrevVoice));
        assert_eq!(control("preview voices"), Some(Ctl::PreviewVoices));
        assert_eq!(control("Use Michael."), Some(Ctl::MaybeVoice("michael".into())));
        assert_eq!(control("use the michael voice"), Some(Ctl::VoiceName("michael".into())));
        assert_eq!(control("Bypass mode on."), Some(Ctl::Bypass(true)));
        assert_eq!(control("stop asking me"), Some(Ctl::Bypass(true)));
        assert_eq!(control("ask me again"), Some(Ctl::Bypass(false)));
        assert_eq!(control("Can you hear me?"), Some(Ctl::Say("Yes, I'm listening. What should I do?")));
        assert_eq!(control("Thank you."), Some(Ctl::Say("You're welcome.")));
        assert_eq!(control("What time is it?"), Some(Ctl::Time));
        assert_eq!(control("Add a word."), Some(Ctl::MyWords));
        assert_eq!(control("Use Sonnet."), Some(Ctl::UseModel("sonnet")));
        assert_eq!(control("switch to opus"), Some(Ctl::UseModel("opus")));
        assert_eq!(control("Spell that."), Some(Ctl::Spell(None)));
        assert_eq!(
            control("That's spelled U D A Y S I N H."),
            Some(Ctl::Spell(Some("Udaysinh".into())))
        );
        assert_eq!(control("that's spelled the usual way"), None);
        // Longer requests that start the same way still go on.
        assert_eq!(control("hello, open my email"), None);
        // Longer "use ..." requests are not voice names.
        assert_eq!(control("use chrome to search for flights"), None);
    }

    #[test]
    fn near_misses_go_on_as_requests() {
        for s in [
            // Requests that only contain the words.
            "mute the video",
            "go to sleep mode in windows",
            "stop listening to music in spotify",
            "turn off the microphone in teams",
            "hide the bar in excel",
            "use the pen tool",
            "use microphone settings",
            "quit",
            "quit excel",
            "close the window",
            "help me write an email",
            "show me how to export",
            "act normal",
            // Bare "stop" stays the engine's emergency stop, never a pop-up command.
            "stop",
            "stop it",
        ] {
            assert_eq!(control(s), None, "{s}");
        }
        // "stop listening" is a sleep, not an emergency stop, and the stop rule does not see it as one.
        assert!(!crate::intent::is_stop("stop listening"));
        assert!(crate::intent::is_stop("stop"));
    }

    #[test]
    fn only_a_clear_phrase_resumes() {
        for t in ["resume", "Continue.", "go on", "please resume"] {
            assert!(resume(t), "{t}");
        }
        for t in ["continue with the email", "open settings", "resume the download", "yes", ""] {
            assert!(!resume(t), "{t}");
        }
    }

    #[test]
    fn approval_answers() {
        for s in [
            "yes",
            "Yes.",
            "yes send it",
            "go ahead",
            "yeah do it",
            "yes please",
            "okay go ahead",
        ] {
            assert_eq!(answer(s), Answer::Yes, "{s}");
        }
        for s in ["no", "cancel", "don't", "don't send it", "no don't", "do not send it", "stop"] {
            assert_eq!(answer(s), Answer::No, "{s}");
        }
        for s in [
            "maybe later",
            "yes but change the subject",
            "send it to bob",
            "what is it",
            "",
            "yes yes yes yes yes yes",
            "no send it",
        ] {
            assert_eq!(answer(s), Answer::Unclear, "{s}");
        }
    }

    #[test]
    fn misheard_approvals() {
        // Heard for "yes send it" and "yes go ahead" in earlier runs and on the generated clips.
        for s in [
            "yes end up",
            "yes sent it",
            "yes and it",
            "yes and it's",
            "yes ended",
            "yes senate",
            "yes to it",
            "yeah send it",
            "yes go head",
            "yea do it",
            "Yes, end it.",
        ] {
            assert_eq!(answer(s), Answer::Yes, "{s}");
        }
        for s in ["know", "nah", "denny"] {
            assert_eq!(answer(s), Answer::No, "{s}");
        }
        // Never yes: a refusal word, other content, or no clear yes first.
        for s in [
            "end up",
            "send it",
            "yes end the meeting",
            "yes but not now",
            "yes in a minute",
            "and it",
            "s end up",
            "yes no",
            "yes to everything else",
            "yes end the call",
        ] {
            assert_ne!(answer(s), Answer::Yes, "{s}");
        }
    }

    #[test]
    fn guide_commands() {
        assert_eq!(guide_command("next"), Some(GuideCmd::Next));
        assert_eq!(guide_command("okay next step"), Some(GuideCmd::Next));
        assert_eq!(guide_command("go back"), Some(GuideCmd::Back));
        assert_eq!(guide_command("repeat that please"), Some(GuideCmd::Repeat));
        assert_eq!(guide_command("do this step for me"), Some(GuideCmd::DoStep));
        assert_eq!(guide_command("do the rest"), Some(GuideCmd::DoRest));
        assert_eq!(guide_command("why"), Some(GuideCmd::Why));
        // R4-11: bare stop words are the emergency stop, never a guide-only cancel.
        for w in ["stop", "cancel", "never mind", "quit"] {
            assert_eq!(guide_command(w), None, "{w}");
            assert_eq!(crate::intent::classify(w) == crate::intent::Intent::Stop, w != "quit", "{w}");
        }
        assert_eq!(guide_command("stop the guide"), Some(GuideCmd::Stop));
        assert_eq!(guide_command("open the file menu"), None);
        assert_eq!(guide_command("next to the save button"), None);
        assert_eq!(GuideCmd::Why.pipe_word(), None);
        assert_eq!(GuideCmd::DoStep.pipe_word(), Some("do-step"));
    }

    #[test]
    fn modes() {
        assert_eq!(mode("show me how to change the wallpaper"), Some(Mode::Guide));
        assert_eq!(mode("just show me"), Some(Mode::Guide));
        assert_eq!(mode("do it for me"), Some(Mode::Act));
        assert_eq!(mode("okay do it for me"), Some(Mode::Act));
        assert_eq!(mode("show me the downloads"), None);
        // R3-17: negated or embedded phrases never switch to act mode.
        assert_eq!(mode("don't do it for me"), None);
        assert_eq!(mode("do not do it for me"), None);
        assert_eq!(mode("never do it for me"), None);
        assert_eq!(mode("stop do it for me"), None);
        assert_eq!(mode("I would rather you not do it for me"), None);
        assert_eq!(mode("tell them to do it for me"), None);
    }

    #[test]
    fn pointing() {
        assert_eq!(pointing_word("click this"), Some(1));
        assert_eq!(pointing_word("what is that"), Some(2));
        assert_eq!(pointing_word("move it here"), Some(2));
        assert_eq!(pointing_word("delete these files"), Some(1));
        assert_eq!(pointing_word("maximize this window"), None);
        assert_eq!(pointing_word("split these two windows left and right"), None);
        assert_eq!(pointing_word("make sure that the file is saved"), None);
        assert_eq!(pointing_word("open settings"), None);
        assert_eq!(pointing_word("is there a newer version"), None);
    }

    #[test]
    fn queue_and_continuation() {
        assert_eq!(queue_command("do that first"), Some(QueueCmd::First));
        assert_eq!(queue_command("skip that"), Some(QueueCmd::Skip));
        assert_eq!(queue_command("skip that song"), None);
        assert!(continues("and make it bold"));
        assert!(!continues("rename the file"));
    }

    #[test]
    fn address_word() {
        assert_eq!(addressed("Sky, close this").as_deref(), Some("close this"));
        assert_eq!(addressed("sky maximize amber").as_deref(), Some("maximize amber"));
        assert_eq!(addressed("Hey Sky: type hello").as_deref(), Some("type hello"));
        assert_eq!(addressed("Skye, stop").as_deref(), Some("stop"));
        assert_eq!(addressed("skyclimb go to sleep"), None);
        assert_eq!(addressed("skyfall is a film"), None);
        assert_eq!(addressed("close this"), None);
        assert_eq!(addressed("sky"), None);
        assert_eq!(addressed("the sky is blue"), None);
    }

    #[test]
    fn challenge_codes() {
        // V-1: a yes counts only with the code; a no never needs it.
        assert_eq!(coded_answer("yes, four seven", "47"), Coded::Yes);
        assert_eq!(coded_answer("Yes 47.", "47"), Coded::Yes);
        assert_eq!(coded_answer("yes forty seven", "47"), Coded::Yes);
        assert_eq!(coded_answer("yes forty-seven", "47"), Coded::Yes);
        assert_eq!(coded_answer("yes for seven", "47"), Coded::Yes);
        assert_eq!(coded_answer("four seven yes", "47"), Coded::Yes);
        assert_eq!(coded_answer("yeah four seven go ahead", "47"), Coded::Yes);
        assert_eq!(coded_answer("yes two oh", "20"), Coded::Yes);
        assert_eq!(coded_answer("yes", "47"), Coded::YesWithout(CodeSaid::Missing));
        assert_eq!(coded_answer("yes go ahead", "47"), Coded::YesWithout(CodeSaid::Missing));
        assert_eq!(coded_answer("yes four eight", "47"), Coded::YesWithout(CodeSaid::Wrong));
        assert_eq!(coded_answer("yes seven four", "47"), Coded::YesWithout(CodeSaid::Wrong));
        assert_eq!(coded_answer("yes four seven four seven", "47"), Coded::Unclear);
        assert_eq!(coded_answer("yes four seven but change the subject", "47"), Coded::Unclear);
        assert_eq!(coded_answer("no", "47"), Coded::No);
        assert_eq!(coded_answer("no don't", "47"), Coded::No);
        assert_eq!(coded_answer("maybe later", "47"), Coded::Unclear);
        let (rest, said) = take_code("resume four seven", "47");
        assert_eq!((rest.as_str(), said), ("resume", CodeSaid::Right));
        let (rest, said) = take_code("act mode, 47", "47");
        assert_eq!((rest.as_str(), said), ("act mode", CodeSaid::Right));
        assert_eq!(take_code("resume", "47").1, CodeSaid::Missing);
        assert_eq!(code_words("47"), "four seven");
    }
}
