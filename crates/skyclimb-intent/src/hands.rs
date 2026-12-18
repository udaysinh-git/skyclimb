use super::*;

pub(crate) fn strip_sky(text: &str) -> Option<&str> {
    let t = text.trim();
    let (word, tail) = t.split_once([' ', '\t', '\n', ',', ':'])?;
    (word.eq_ignore_ascii_case("sky") || word.eq_ignore_ascii_case("skye")).then(|| tail.trim_start_matches([',', ' ', '\t', '\n', ':']))
}
impl Context {
    /// None means drop the clause including any model fallback.
    pub fn addressed<'a>(&self, text: &'a str) -> Option<&'a str> {
        if self.require_sky {
            strip_sky(text).filter(|s| !s.is_empty())
        } else {
            Some(text.trim())
        }
    }
}
pub(crate) fn words(raw: &str) -> String {
    raw.trim_end_matches(['.', ',', '!', '?'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
pub(crate) fn command(raw: &str, c: &Context) -> Option<Intent> {
    use Control::*;
    use Setting::*;
    let s = words(raw);
    let config = |setting| Some(Intent::Configure { setting });
    let action = match s.as_str() {
        "maximize" | "maximise" | "minimize" | "minimise" => {
            return Some(Intent::State {
                window: Window::Current,
                state: if s.starts_with("max") { State::Maximize } else { State::Minimize },
            });
        }
        "go on" | "please go on" | "go on please" => Resume,
        "stop listening" | "go to sleep" => Sleep,
        "mic off" | "turn off the microphone" => MicOff,
        "wake" | "wake up" if c.require_sky => Wake,
        "guide mode" | "switch to guide mode" | "show me how" => Guide,
        "act mode" | "switch to act mode" | "do it for me" => Act,
        "repeat that" | "say that again" => Repeat,
        "repeat the question" => RepeatQuestion,
        "hide the bar" => HideBar,
        "show the bar" => ShowBar,
        "move the bar to the top" => BarTop,
        "move the bar to the bottom" => BarBottom,
        "show activity" => Activity,
        "show the queue" => Queue,
        "clear the queue" => ClearQueue,
        "open settings" | "please open settings" | "open settings please" => OpenSettings,
        "close settings" | "please close settings" | "close settings please" => CloseSettings,
        "next microphone" => NextMic,
        "which microphone" => CurrentMic,
        "microphone list" => ListMics,
        "voice replies off" => RepliesOff,
        "voice replies on" => RepliesOn,
        "voice replies brief" => RepliesBrief,
        "voice replies full" => RepliesFull,
        "speak faster" => SpeakFaster,
        "speak slower" => SpeakSlower,
        "eyes-free mode on" | "eyes free mode on" => EyesFreeOn,
        "eyes-free mode off" | "eyes free mode off" => EyesFreeOff,
        "read back on" => ReadBackOn,
        "read back off" => ReadBackOff,
        "strict approvals" => Strict,
        "normal approvals" => Normal,
        "bypass approvals" => Bypass,
        "hotkeys off" => HotkeysOff,
        "hotkeys on" => HotkeysOn,
        "start with windows on" => StartupOn,
        "start with windows off" => StartupOff,
        "what can i say" => Help,
        "quit skyclimb" => Quit,
        "type a request" => Request,
        "dictate" | "start typing" | "start dictation" | "dictation mode" => Dictate,
        "stop dictating" | "stop dictation" | "end dictation" | "command mode" => EndDictation,
        "show numbers" => ShowNumbers,
        "show numbers everywhere" => NumbersEverywhere,
        "hide numbers" => HideNumbers,
        "show grid" => ShowGrid,
        "hide grid" => HideGrid,
        "stop scrolling" => StopScrolling,
        _ => {
            if !c.require_sky && strip_sky(raw).is_some_and(|t| matches!(words(t).as_str(), "wake" | "wake up")) {
                return Some(Intent::Control { action: Wake });
            }
            // A noun phrase ("type of ...") is ambiguous outside dictation.
            if s.starts_with("type of ") || s == "type of" {
                return None;
            }
            // One-shot "type X" dictates only into a focused text field; otherwise it is speech
            // for the model ("type two diabetes"). Dictation mode handles its own clauses.
            if let Some(text) = dictation::type_tail(raw) {
                return if c.text_focused { dictation::one_shot(text) } else { None };
            }
            if let Some(section) = s.strip_prefix("go to ").and_then(|x| x.strip_suffix(" settings"))
                && matches!(
                    section,
                    "microphone"
                        | "mic"
                        | "listening"
                        | "voice"
                        | "agent"
                        | "safety"
                        | "hotkeys"
                        | "bar"
                        | "startup"
                        | "about"
                        | "general"
                        | "audio"
                        | "privacy"
                        | "approvals"
                )
            {
                return config(Section(section.into()));
            }
            if let Some(name) = s.strip_prefix("use the ").and_then(|x| x.strip_suffix(" microphone"))
                && !name.is_empty()
                && !name
                    .split_whitespace()
                    .any(|w| matches!(w, "not" | "and" | "or" | "then" | "my" | "your"))
            {
                return config(Microphone(name.into()));
            }
            if let Some(n) = s.strip_prefix("use microphone ") {
                return config(Microphone(number(n, false)?.to_string()));
            }
            if let Some(n) = s.strip_prefix("test microphone ") {
                return config(TestMicrophone(number(n, false)?));
            }
            if let Some(role) = s.strip_prefix("show numbers for ")
                && matches!(
                    role,
                    "buttons"
                        | "links"
                        | "fields"
                        | "text boxes"
                        | "checkboxes"
                        | "radio buttons"
                        | "tabs"
                        | "menu items"
                        | "items"
                        | "files"
                        | "rows"
                        | "dropdowns"
                        | "sliders"
                )
            {
                return config(NumberRole(role.into()));
            }
            if let Some(dir) = s.strip_prefix("keep scrolling ") {
                return config(KeepScrolling(match dir {
                    "up" => Direction::Up,
                    "down" => Direction::Down,
                    "left" => Direction::Left,
                    "right" => Direction::Right,
                    _ => return None,
                }));
            }
            return hint(&s, c);
        }
    };
    Some(Intent::Control { action })
}

const SMALL: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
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
pub(crate) fn digit(w: &str, misheard: bool) -> Option<u16> {
    match w {
        "to" | "too" if misheard => Some(2),
        "for" if misheard => Some(4),
        "oh" => Some(0),
        _ if w.len() == 1 => w.parse().ok(),
        _ => SMALL[..10].iter().position(|x| *x == w).map(|x| x as u16),
    }
}
pub(crate) fn cardinal(first: &str, next: Option<&str>, misheard: bool) -> Option<(u16, usize)> {
    if let Some(n) = SMALL.iter().position(|x| *x == first) {
        return Some((n as u16, 1));
    }
    let tens = ["twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"]
        .iter()
        .position(|x| *x == first)?;
    let ones = next.and_then(|w| digit(w, misheard)).unwrap_or(0);
    Some(((tens as u16 + 2) * 10 + ones, if ones > 0 { 2 } else { 1 }))
}
pub(crate) fn spoken(words: &[&str], misheard: bool) -> Option<(u16, usize)> {
    let (first, len) = cardinal(words.first()?, words.get(1).copied(), misheard)?;
    if !(1..=9).contains(&first) || words.get(1) != Some(&"hundred") {
        return Some((first, len));
    }
    let offset = if words.get(2) == Some(&"and") { 3 } else { 2 };
    if let Some(&start) = words.get(offset)
        && let Some((last, n)) = cardinal(start, words.get(offset + 1).copied(), misheard)
        && last > 0
    {
        Some((first * 100 + last, offset + n))
    } else {
        Some((first * 100, 2))
    }
}
fn number(s: &str, misheard: bool) -> Option<u16> {
    let n = if s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()?
    } else {
        let parts = s.split([' ', '-']).collect::<Vec<_>>();
        if let Some((n, len)) = spoken(&parts, misheard)
            && len == parts.len()
        {
            n
        } else {
            s.split(' ')
                .try_fold(0u16, |v, w| v.checked_mul(10)?.checked_add(digit(w, misheard)?))?
        }
    };
    (1..=9999).contains(&n).then_some(n)
}

fn hint(s: &str, c: &Context) -> Option<Intent> {
    use HintVerb::*;
    let make = |verb, id| Some(Intent::Hint { verb, id });
    if c.grid_showing && s == "click" {
        return make(Click, HintId::Point);
    }
    if s == "what is this" {
        return make(Explain, HintId::Referent);
    }
    let explicit = [
        ("double click ", DoubleClick),
        ("right click ", RightClick),
        ("click ", Click),
        ("focus ", Focus),
        ("hover ", Hover),
        ("open ", Open),
        ("check ", Check),
        ("what is ", Explain),
    ]
    .into_iter()
    .find_map(|(p, v)| s.strip_prefix(p).map(|tail| (v, tail)));
    if explicit.is_none() && c.grid_showing {
        let path = s
            .split(' ')
            .map(|w| digit(w, false).filter(|n| (1..=9).contains(n)).map(|n| n as u8))
            .collect::<Option<Vec<_>>>()?;
        return (path.len() <= 2).then_some(Intent::Hint {
            verb: Refine,
            id: HintId::Grid(path),
        });
    }
    if explicit.is_none() && !c.hints_showing {
        return None;
    }
    let (verb, target) = explicit.unwrap_or((Click, s));
    if let Some(n) = number(target, c.hints_showing) {
        return make(verb, HintId::Number(n));
    }
    if c.hints_showing {
        if let Some(ord) = target.strip_prefix("the ").and_then(|s| s.strip_suffix(" one"))
            && let Some(i) = [
                "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth",
            ]
            .iter()
            .position(|w| *w == ord)
        {
            return make(verb, HintId::Number(i as u16 + 1));
        }
        if c.letter_hints && matches!(target.len(), 2 | 3) {
            let pair = target.replace(' ', "");
            if pair.len() == 2 && pair.bytes().all(|b| b.is_ascii_alphabetic()) && !matches!(pair.as_str(), "no" | "ok") {
                return make(verb, HintId::Letters(pair.to_ascii_uppercase()));
            }
        }
    }
    if explicit.is_some() && c.labels.iter().any(|l| l.eq_ignore_ascii_case(target)) {
        return make(verb, HintId::Named(target.into()));
    }
    None
}
