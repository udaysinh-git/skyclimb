use super::*;

fn incomplete(s: &str, c: &Context) -> bool {
    if let Some(prefix) = s.strip_suffix(" and")
        && placement(prefix, c).is_some()
    {
        return true;
    }
    if let Some(prefix) = s
        .strip_suffix(" left")
        .or_else(|| s.strip_suffix(" left and"))
        .or_else(|| s.strip_suffix(" side by"))
        && group(prefix, c).is_some()
    {
        return true;
    }
    if matches!(
        s,
        "" | "can"
            | "could"
            | "open"
            | "launch"
            | "start"
            | "close"
            | "snap"
            | "tile"
            | "split"
            | "swap"
            | "move"
            | "shift"
            | "put"
            | "make"
            | "restore"
            | "toggle"
            | "maximize"
            | "minimize"
            | "switch"
            | "switch to"
            | "go"
            | "go to"
            | "go back to"
            | "bring"
            | "bring up"
            | "show me"
            | "scroll"
            | "scroll to"
            | "scroll to the"
            | "zoom"
            | "select"
            | "never"
            | "not that"
            | "next"
            | "previous"
            | "new"
            | "center"
            | "focus"
    ) {
        return true;
    }
    let Some((verb, body)) = s.split_once(' ') else { return false };
    match verb {
        "put" | "move" | "shift" | "send" | "snap" | "make" | "place" => {
            window(body, c).is_some()
                || [
                    " to",
                    " on",
                    " in",
                    " to the",
                    " on the",
                    " in the",
                    " to the other",
                    " on the other",
                    " to monitor",
                    " on monitor",
                    " to the next",
                    " to the previous",
                ]
                .iter()
                .any(|e| body.strip_suffix(e).is_some_and(|n| window(n, c).is_some()))
        }
        "split" | "swap" | "tile" => matches!(body, "these" | "all") || window(body.trim_end_matches(" and"), c).is_some(),
        "scroll" => matches!(body, "down a" | "up a" | "down by" | "up by"),
        "open" | "launch" | "start" | "close" | "switch" | "go" | "bring" | "show" | "maximize" | "minimize" | "restore" => {
            let n = article(
                body.strip_prefix("to ")
                    .or_else(|| body.strip_prefix("up "))
                    .or_else(|| body.strip_prefix("me "))
                    .unwrap_or(body),
            );
            n == "the"
                || APPS
                    .iter()
                    .copied()
                    .chain(c.apps.iter().chain(&c.titles).map(String::as_str))
                    .chain(ALIASES.iter().map(|(spoken, _)| *spoken))
                    .any(|a| a.len() > n.len() && a.starts_with(n))
        }
        _ => false,
    }
}
fn requires_end(i: &Intent) -> bool {
    match i {
        Intent::State {
            window: Window::Ordinal(_),
            ..
        }
        | Intent::Focus {
            window: Window::Ordinal(_),
        }
        | Intent::Snap {
            window: Window::Ordinal(_),
            ..
        }
        | Intent::Swap {
            second: Window::Ordinal(_),
            ..
        }
        | Intent::Tile {
            windows: Windows::Pair(_, Window::Ordinal(_)),
            ..
        } => true,
        _ => !i.can_speculate(),
    }
}

// Check before stripping trailing politeness or splitting compounds.
fn extended_target(tokens: &str) -> bool {
    let mut words = tokens.split_whitespace().peekable();
    let (mut a, mut b) = ("", "");
    while let Some(w) = words.next() {
        if words.peek().is_some()
            && ((matches!(w, "window" | "one") && ordinal(b).is_some()) || (a == "restore" && matches!(b, "the" | "this") && w == "window"))
        {
            return true;
        }
        (a, b) = (b, w);
    }
    false
}
fn retracted(rest: &str) -> bool {
    let tokens = tokenize(rest);
    let mut prev = "";
    for w in tokens.split_whitespace() {
        if matches!(
            w,
            "no" | "not" | "dont" | "actually" | "wait" | "cancel" | "never" | "leave" | "instead" | "sorry" | "undo" | "stop"
        ) || matches!((prev, w), ("don", "t") | ("i", "mean"))
        {
            return true;
        }
        prev = w;
    }
    false
}
fn result(i: Intent, span: Range<usize>, end: bool, remainder: Option<String>, text: &str) -> Parsed {
    Parsed::Intent {
        confidence: 100,
        span,
        safety: i.safety(),
        intent: i,
        needs_clause_end: end,
        transcript: remainder.as_ref().map(|_| text.to_owned()),
        remainder,
    }
}
pub fn parse(text: &str, c: &Context) -> Parsed {
    let raw = text.trim();
    // Bound work on model-sized transcripts and repeated conjunctions.
    if raw.len() > 1024 {
        return Parsed::Unknown;
    }
    let Some(raw) = c.addressed(raw) else { return Parsed::Unknown };
    let start = text.trim_end().len() - raw.len();
    if let Some(i) = hands::command(raw, c) {
        return result(i, start..start + raw.len(), true, None, text);
    }
    let tokens = tokenize(raw);
    if extended_target(&tokens) {
        return Parsed::Unknown;
    }
    let s = rewrite(&tokens);
    if let Some(i) = command(&s, c) {
        let wait = requires_end(&i);
        return result(i, start..start + raw.len(), wait, None, text);
    }
    // Try full layouts before treating a conjunction as a clause boundary.
    // Split the original string so model text retains casing and punctuation.
    for (pos, _) in raw.match_indices(['a', 'A', 't', 'T']) {
        if pos == 0 || raw[..pos].ends_with(char::is_alphanumeric) {
            continue;
        }
        let tail = &raw[pos..];
        let token = tail.split(|ch: char| !ch.is_alphanumeric()).next().unwrap_or_default();
        if !token.eq_ignore_ascii_case("and") && !token.eq_ignore_ascii_case("then") {
            continue;
        }
        let prefix = raw[..pos].trim_end_matches(|ch: char| !ch.is_alphanumeric());
        if prefix.is_empty() {
            continue;
        }
        let rest = tail[token.len()..].trim_start_matches(|ch: char| ch.is_whitespace() || ch == ',');
        let first = rest.split_whitespace().next().unwrap_or_default();
        if !matches!(
            first.to_ascii_lowercase().as_str(),
            "then"
                | "turn"
                | "go"
                | "read"
                | "find"
                | "search"
                | "tell"
                | "check"
                | "open"
                | "launch"
                | "switch"
                | "put"
                | "move"
                | "show"
                | "write"
                | "send"
                | "type"
                | "set"
                | "change"
                | "enable"
                | "disable"
                | "click"
                | "look"
                | "make"
                | "scroll"
                | "play"
                | "take"
                | "close"
                | "maximize"
                | "minimize"
                | "copy"
                | "paste"
                | "save"
                | "explain"
                | "run"
                | "filter"
                | "summarize"
                | "create"
        ) {
            continue;
        }
        if let Some(i) = command(&normalize(prefix), c) {
            if !matches!(
                i,
                Intent::Snap { .. }
                    | Intent::Move { .. }
                    | Intent::State { .. }
                    | Intent::Tile { .. }
                    | Intent::Swap { .. }
                    | Intent::UndoLayout
                    | Intent::Focus { .. }
                    | Intent::Launch { .. }
            ) || matches!(normalize(prefix).as_str(), "split to" | "split too")
                || retracted(rest)
                || rest.split(|ch: char| !ch.is_alphanumeric()).any(|w| {
                    matches!(
                        w.to_ascii_lowercase().as_str(),
                        "delete"
                            | "remove"
                            | "type"
                            | "password"
                            | "passwords"
                            | "send"
                            | "pay"
                            | "buy"
                            | "close"
                            | "shut"
                            | "shutdown"
                            | "format"
                            | "uninstall"
                            | "kill"
                            | "quit"
                    )
                })
            {
                return Parsed::Unknown;
            }
            return result(i, start..start + prefix.len(), true, Some(rest.into()), text);
        }
    }
    if incomplete(&s, c) { Parsed::Incomplete } else { Parsed::Unknown }
}

// Longest phrases first. Rewrites apply to whole tokens only.
const ALIASES: &[(&str, &str)] = &[
    ("visual studio code", "vscode"),
    ("vs code", "vscode"),
    ("v s code", "vscode"),
    ("note pad", "notepad"),
    ("crome", "chrome"),
    ("maximise", "maximize"),
    ("minimise", "minimize"),
    ("full screen", "full"),
    ("fullscreen", "full"),
    ("centre", "center"),
    ("maximum", "maximize"),
    ("unmaximize", "restore"),
    ("scrawl", "scroll"),
    ("x l", "excel"),
    ("microsoft word", "word"),
    ("microsoft excel", "excel"),
    ("microsoft outlook", "outlook"),
    ("microsoft powerpoint", "powerpoint"),
    ("microsoft edge", "edge"),
    ("edge browser", "edge app"),
    ("left hand side", "left side"),
    ("right hand side", "right side"),
    ("max my s", "maximize"),
    ("mini mice", "minimize"),
    ("un maximize", "restore"),
    ("un maximise", "restore"),
    ("school down", "scroll down"),
    ("snack", "snap"),
    ("tail", "tile"),
    ("one", "1"),
    ("two", "2"),
    ("three", "3"),
    ("four", "4"),
    ("five", "5"),
    ("six", "6"),
    ("seven", "7"),
    ("eight", "8"),
    ("nine", "9"),
    ("ten", "10"),
    ("wi fi", "wi-fi"),
    ("wifi", "wi-fi"),
    ("upper", "top"),
    ("lower", "bottom"),
    ("middle", "center"),
];
pub(crate) const APPS: &[&str] = &[
    "chrome",
    "google chrome",
    "edge",
    "firefox",
    "brave",
    "opera",
    "notepad",
    "notepad plus plus",
    "notes",
    "sticky notes",
    "vscode",
    "visual studio",
    "terminal",
    "windows terminal",
    "powershell",
    "command prompt",
    "calculator",
    "paint",
    "word",
    "excel",
    "outlook",
    "powerpoint",
    "teams",
    "slack",
    "discord",
    "spotify",
    "zoom",
    "explorer",
    "file explorer",
    "task manager",
    "control panel",
    "settings",
    "bluetooth settings",
    "display settings",
    "sound settings",
    "network settings",
    "wi-fi settings",
    "privacy settings",
    "mouse settings",
    "windows update",
    "whatsapp",
    "obsidian",
    "figma",
    "photos",
    "clock",
    "calendar",
    "mail",
    "camera",
    "onedrive",
    "onenote",
    "copilot",
    "chatgpt",
    "claude",
    "code",
    "cursor",
    "android studio",
    "postman",
    "docker desktop",
];

pub(crate) fn normalize(text: &str) -> String {
    rewrite(&tokenize(text))
}
fn tokenize(text: &str) -> String {
    let mut s = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c == '+' {
            s.push_str(" plus");
            space = true
        } else if c.is_alphanumeric() {
            if space && !s.is_empty() {
                s.push(' ')
            }
            space = false;
            s.extend(c.to_lowercase());
        } else {
            space = true
        }
    }
    s
}
fn rewrite(mut rest: &str) -> String {
    while let Some(next) = [
        "okay so",
        "please do one thing",
        "ek kaam karo",
        "kindly",
        "please",
        "can you",
        "could you",
        "just",
        "okay",
        "ok",
        "uh",
        "um",
        "now",
        "then",
    ]
    .iter()
    .find_map(|f| after(rest, f))
    {
        rest = next;
    }
    while let Some(shorter) = [" please", " na", " yaar", " for me", " only", " once", " quickly"]
        .iter()
        .find_map(|suffix| rest.strip_suffix(suffix))
    {
        if matches!(
            shorter.split_whitespace().next(),
            Some("stop" | "cancel" | "wait" | "pause" | "continue" | "resume")
        ) && rest.ends_with(" for me")
        {
            break;
        }
        rest = shorter;
    }
    if matches!(rest, "un maximize" | "un maximise" | "unmaximize") {
        return "restore down".into();
    }
    let mut out = String::with_capacity(rest.len());
    while !rest.is_empty() {
        let (word, next) = ALIASES
            .iter()
            .find_map(|(a, b)| after(rest, a).map(|tail| (*b, tail)))
            .unwrap_or_else(|| rest.split_once(' ').unwrap_or((rest, "")));
        let word = match word {
            "write" if out.ends_with(" the") || out == "the" || matches!(out.as_str(), "snap" | "dock") => "right",
            "too"
                if matches!(
                    out.split_whitespace().next(),
                    Some("snap" | "dock" | "move" | "put" | "shift" | "send" | "place" | "push" | "throw")
                ) =>
            {
                "to"
            }
            _ => word,
        };
        if !out.is_empty() {
            out.push(' ')
        }
        out.push_str(word);
        rest = next;
    }
    out
}
fn after<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    let tail = s.strip_prefix(p)?;
    if tail.is_empty() { Some("") } else { tail.strip_prefix(' ') }
}
fn article(s: &str) -> &str {
    s.strip_prefix("the ").unwrap_or(s)
}
fn ordinal(s: &str) -> Option<usize> {
    [
        "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth",
    ]
    .iter()
    .position(|x| *x == s)
    .map(|i| i + 1)
}
fn app(s: &str, c: &Context) -> bool {
    APPS.contains(&s) || c.apps.iter().any(|a| a == s)
}
fn target<'a>(s: &'a str, c: &Context, show: bool) -> Option<&'a str> {
    let bare = article(s);
    let name = bare.strip_suffix(" window").or_else(|| bare.strip_suffix(" app")).unwrap_or(bare);
    if (show || s != bare)
        && bare == name
        && matches!(
            name,
            "code"
                | "notes"
                | "word"
                | "photos"
                | "clock"
                | "camera"
                | "mail"
                | "calendar"
                | "paint"
                | "edge"
                | "teams"
                | "zoom"
                | "cursor"
                | "brave"
                | "opera"
                | "slack"
                | "postman"
                | "copilot"
                | "settings"
        )
        && !c.titles.iter().any(|t| t == name)
    {
        return None;
    }
    Some(name)
}
fn window(s: &str, c: &Context) -> Option<Window> {
    let name = target(s, c, false)?;
    if let Some(n) = ordinal(name.strip_suffix(" 1").unwrap_or(name)) {
        return Some(Window::Ordinal(n));
    }
    match name {
        "window" | "this" | "it" | "current" | "that" | "this 1" | "that 1" | "active" => Some(Window::Current),
        "other" | "other 1" | "previous" | "previous 1" | "last" => Some(Window::Previous),

        _ if app(name, c) || name == "spreadsheet" || c.titles.iter().any(|t| t == name) => Some(Window::Named(name.into())),
        _ => None,
    }
}
fn zone(s: &str) -> Option<Zone> {
    use Zone::*;
    Some(match s {
        "left" | "left side" | "left half" => Left,
        "right" | "right half" | "right side" => Right,
        "top" | "top half" | "top of the screen" => Top,
        "bottom" | "bottom half" => Bottom,
        "top left" | "top left quarter" | "top left corner" => TopLeft,
        "top right" | "top right quarter" | "top right corner" => TopRight,
        "bottom left" | "bottom left quarter" | "bottom left corner" => BottomLeft,
        "bottom right" | "bottom right quarter" | "bottom right corner" => BottomRight,
        "left third" | "left 1 third" => LeftThird,
        "center third" => CenterThird,
        "right third" | "right 1 third" => RightThird,
        "left 2 thirds" => LeftTwoThirds,
        "right 2 thirds" => RightTwoThirds,
        "center" | "center of the screen" => Center,
        _ => return None,
    })
}
fn monitor(s: &str) -> Option<Monitor> {
    for unit in ["monitor", "screen", "display"] {
        if let Some(n) = s.strip_suffix(unit).and_then(|v| v.strip_suffix(' ')) {
            return Some(match n {
                "next" | "other" => Monitor::Next,
                "previous" => Monitor::Previous,
                "primary" => Monitor::Number(1),
                _ => Monitor::Number(ordinal(n)?),
            });
        }
        if let Some(n) = after(s, unit) {
            let i = n.strip_prefix("number ").unwrap_or(n).parse().ok()?;
            return (i > 0).then_some(Monitor::Number(i));
        }
    }
    None
}
fn placement(s: &str, c: &Context) -> Option<Intent> {
    place(s, c, false)
}
fn place(s: &str, c: &Context, pair: bool) -> Option<Intent> {
    let (verb, rest) = s.split_once(' ')?;
    let explicit = matches!(
        verb,
        "snap" | "put" | "move" | "shift" | "send" | "place" | "push" | "dock" | "keep" | "throw"
    );
    let body = if explicit { rest } else { s };
    for (i, _) in body.match_indices(' ') {
        let (name, tail) = body.split_at(i);
        // “Move the cursor” addresses the pointer, even with Cursor installed.
        if article(name) == "cursor" {
            continue;
        }
        let tail = &tail[1..];
        let dest = ["on", "to", "in", "into"].iter().find_map(|p| after(tail, p));
        if !pair && !explicit && (dest.is_none() || !name.ends_with(" window")) {
            continue;
        }
        let dest = article(dest.unwrap_or(tail));
        if dest == "top" && !matches!(verb, "snap" | "dock") {
            continue;
        }
        let dest = dest.strip_suffix(" of the screen").unwrap_or(dest);
        if let Some(zone) = zone(dest) {
            if !pair && !matches!(verb, "snap" | "dock") && dest == "bottom" && !name.ends_with(" window") {
                continue;
            }
            return Some(Intent::Snap {
                window: window(name, c)?,
                zone,
            });
        }
        if explicit && let Some(monitor) = monitor(dest.strip_prefix("my ").unwrap_or(dest)) {
            return Some(Intent::Move {
                window: window(name, c)?,
                monitor,
            });
        }
    }
    if matches!(verb, "snap" | "dock") {
        return Some(Intent::Snap {
            window: Window::Current,
            zone: zone(article(rest))?,
        });
    }
    None
}
fn group(s: &str, c: &Context) -> Option<Intent> {
    let (verb, body) = s.split_once(' ')?;
    let verb = match verb {
        "interchange" | "exchange" => "swap",
        "show" | "keep" => "put",
        v => v,
    };
    let body = if verb == "split" {
        body.strip_prefix("the screen between ")
            .or_else(|| body.strip_prefix("screen between "))
            .or_else(|| body.strip_prefix("screen "))
            .unwrap_or(body)
    } else {
        body
    };
    let body = if verb == "stack" {
        body.strip_suffix(" 1 on top of the other").unwrap_or(body)
    } else {
        body
    };
    if !matches!(verb, "swap" | "split" | "tile" | "stack" | "put" | "arrange") {
        return None;
    }
    let mut layout = None;
    let mut base = body;
    for (suffix, l) in [
        (" side by side", Layout::SideBySide),
        (" next to each other", Layout::SideBySide),
        (" left and right", Layout::SideBySide),
        (" top and bottom", Layout::Stacked),
        (" in a grid", Layout::Grid),
        (" in columns", Layout::SideBySide),
    ] {
        if let Some(v) = body.strip_suffix(suffix) {
            base = v;
            layout = Some(l);
            break;
        }
    }
    if matches!(verb, "put" | "arrange") && layout.is_none() {
        return None;
    }
    if matches!(verb, "swap" | "stack") && layout.is_some() {
        return None;
    }
    let windows = match base {
        "them" | "the windows" | "the 2 windows" | "left and right" if verb == "swap" => Windows::Recent(2),
        "everything" | "all my windows" | "all windows" | "all the windows" => Windows::All,
        "these windows" | "both windows" | "these 2" | "2 windows" | "these 2 windows" => Windows::Recent(2),
        _ => {
            if let Some((a, b)) = base.split_once(" and ").or_else(|| base.split_once(" with ")) {
                let (a, b) = (window(a, c)?, window(b, c)?);
                if a == b {
                    return None;
                }
                Windows::Pair(a, b)
            } else {
                let n = base.strip_prefix("these ").unwrap_or(base);
                let n = n.strip_suffix(" windows").unwrap_or(n);
                let n: usize = n.parse().ok()?;
                if !(2..=6).contains(&n) || (!base.starts_with("these ") && !base.ends_with(" windows") && verb != "split") {
                    return None;
                }
                Windows::Recent(n)
            }
        }
    };
    if verb == "swap" {
        let (first, second) = match windows {
            Windows::Recent(2) => (Window::Current, Window::Previous),
            Windows::Pair(a, b) => (a, b),
            _ => return None,
        };
        return Some(Intent::Swap { first, second });
    }
    let layout = layout.unwrap_or(match (verb, &windows) {
        ("stack", _) => Layout::Stacked,
        (_, Windows::All | Windows::Recent(4..)) => Layout::Grid,
        _ => Layout::SideBySide,
    });
    if layout == Layout::SideBySide && matches!(windows, Windows::Recent(4..)) {
        return None;
    }
    Some(Intent::Tile { windows, layout })
}
fn scroll(s: &str) -> Option<Intent> {
    use Amount::*;
    use Direction::*;
    let s = match s {
        "all the way up" | "all the way down" => s,
        "page up" => "a page up",
        "page down" => "a page down",
        "go to the top of the page" => "to top",
        "go to the bottom of the page" => "to bottom",
        "scroll a bit down" => "down a bit",
        "scroll a bit up" => "up a bit",
        _ => s.strip_prefix("scroll ")?,
    };
    let (direction, amount) = match s {
        "all the way to the top" | "all the way up" | "to top" | "to the top" | "up to the top" | "up to top" => (Up, ToEdge),
        "all the way to the bottom" | "all the way down" | "to bottom" | "to the bottom" | "down to the bottom" | "down to bottom" => {
            (Down, ToEdge)
        }
        "a page up" | "1 page up" => (Up, Page),
        "a page down" | "1 page down" => (Down, Page),
        _ => {
            let (d, a) = s.split_once(' ').unwrap_or((s, ""));
            let direction = match d {
                "up" => Up,
                "down" => Down,
                "left" => Left,
                "right" => Right,
                _ => return None,
            };
            let amount = match a.strip_prefix("by ").unwrap_or(a) {
                "" => Normal,
                "little bit" | "a little" | "slightly" | "a bit" | "a little bit" | "a little bit more" => Little,
                "a lot" | "lots" => Lot,
                "a page" | "1 page" => Page,
                _ => return None,
            };
            (direction, amount)
        }
    };
    Some(Intent::Scroll { direction, amount })
}
fn command(s: &str, c: &Context) -> Option<Intent> {
    use Chord::*;
    use Control::*;
    let key = |chord| Some(Intent::Key { chord });
    let control = |action| Some(Intent::Control { action });
    match s {
        s if !s.is_empty() && s.split_whitespace().all(|w| w == "stop") => return control(Stop),
        "no stop" | "stop that" | "stop it" | "stop now" => return control(Stop),
        "cancel" | "cancel cancel" | "cancel that" => return control(Cancel),
        "wait" | "wait wait" | "hold on" => return control(Wait),
        "pause" => return control(Pause),
        "resume" | "continue" => return control(Resume),
        "never mind" | "forget it" | "nevermind" => return control(NeverMind),
        "not that 1" => return control(NotThatOne),
        "faster" | "go faster" | "speed up" => return control(Faster),
        "slower" | "go slower" | "slow down" => return control(Slower),
        "go back" | "back" | "go back a page" | "go back one page" | "back a page" => return key(Back),
        "go forward" | "forward" | "go forward a page" | "go forward one page" => return key(Forward),
        "refresh" | "refresh this" | "refresh the page" | "refresh this page" | "reload" | "reload the page" | "reload this page"
        | "refresh it" | "reload it" => return key(Refresh),
        "press enter" | "hit enter" | "press return" | "hit return" => return key(Enter),
        "press escape" | "hit escape" | "press esc" => return key(Escape),
        "zoom in a bit" | "zoom in" => return key(ZoomIn),
        "zoom out" => return key(ZoomOut),
        "next tab" | "go to the next tab" | "switch to the next tab" => return key(NextTab),
        "previous tab" | "last tab" | "go to the previous tab" | "switch to the previous tab" => return key(PreviousTab),
        "new tab" | "open a new tab" | "open new tab" => return key(NewTab),
        "control c" | "copy this" | "copy" | "copy that" => return key(Copy),
        "paste it" | "paste it here" | "paste" => return key(Paste),
        "select everything" | "select all" => return key(SelectAll),
        "save this" | "save the file" | "save" => return key(Save),
        "undo" | "control z" => return key(Undo),
        "undo that" if !c.last_layout.is_some_and(|t| t.elapsed() < c.undo_window) => return key(Undo),
        "arrange all my windows" => return group("tile all my windows", c),
        "interchange" => return group("swap them", c),
        "split to" | "split too" => return group("split 2", c),
        "restore down" | "put this back to normal size" => {
            return Some(Intent::State {
                window: Window::Current,
                state: State::Restore,
            });
        }
        "left half" | "right half" | "top half" | "top of the screen" => {
            return Some(Intent::Snap {
                window: Window::Current,
                zone: zone(s)?,
            });
        }
        "redo" => return key(Redo),
        "put the windows back"
        | "undo my last layout change"
        | "undo my last layout"
        | "undo the last layout change"
        | "put everything back"
        | "put it back the way it was"
        | "restore the previous layout"
        | "revert the layout"
        | "undo the split"
        | "undo that"
        | "undo layout"
        | "undo the last layout"
        | "put it back"
        | "put this back"
        | "restore placements" => {
            return Some(Intent::UndoLayout);
        }
        "go back to the previous window" | "previous window" | "next window" | "switch windows" | "go to the last window" => {
            return Some(Intent::Focus { window: Window::Previous });
        }
        "toggle maximize" | "toggle full" => {
            return Some(Intent::State {
                window: Window::Current,
                state: State::ToggleMaximize,
            });
        }
        _ => {}
    }
    if let Some(pair) = s.strip_prefix("switch places of ") {
        let (a, b) = pair.split_once(" and ")?;
        let (first, second) = (window(a, c)?, window(b, c)?);
        return (first != second).then_some(Intent::Swap { first, second });
    }
    if let Some(name) = s.strip_prefix("fire up ") {
        return app(name, c).then(|| Intent::Launch { app: name.into() });
    }
    if let Some(i) = scroll(s) {
        return Some(i);
    }
    if let Some(i) = group(s, c) {
        return Some(i);
    }
    if let Some((left, right)) = s.split_once(" and ")
        && let Some(Intent::Snap { window: a, zone: x }) = place(left, c, true)
        && let Some(Intent::Snap { window: b, zone: y }) = place(right, c, true)
    {
        let (layout, reverse) = match (x, y) {
            (Zone::Left, Zone::Right) => (Layout::SideBySide, false),
            (Zone::Right, Zone::Left) => (Layout::SideBySide, true),
            (Zone::Top, Zone::Bottom) => (Layout::Stacked, false),
            (Zone::Bottom, Zone::Top) => (Layout::Stacked, true),
            _ => return None,
        };
        if a == b {
            return None;
        }
        return Some(Intent::Tile {
            windows: if reverse { Windows::Pair(b, a) } else { Windows::Pair(a, b) },
            layout,
        });
    }
    if let Some((a, b)) = s.strip_suffix(" right").and_then(|s| s.split_once(" left "))
        && let (Some(x @ Window::Named(_)), Some(y @ Window::Named(_))) = (window(a, c), window(b, c))
        && x != y
    {
        return Some(Intent::Tile {
            windows: Windows::Pair(x, y),
            layout: Layout::SideBySide,
        });
    }
    let focus = |name: &str, show: bool| {
        let name = name
            .strip_prefix("that ")
            .filter(|n| app(n, c) || c.titles.iter().any(|t| t == n))
            .unwrap_or(name);
        target(name, c, show)?;
        let window = window(name, c)?;
        (window != Window::Current).then_some(Intent::Focus { window })
    };
    if let Some(name) = after(s, "go back to") {
        return app(name, c).then(|| Intent::Focus {
            window: Window::Named(name.into()),
        });
    }
    for p in [
        "take me to",
        "jump to",
        "switch over to",
        "switch to",
        "go to",
        "bring up",
        "show me",
        "focus on",
        "focus",
        "switch back to",
    ] {
        if let Some(name) = after(s, p) {
            return focus(name, p == "show me");
        }
    }
    let (verb, rest) = s.split_once(' ')?;
    match verb {
        "open" | "launch" | "start" | "run" => {
            let name = target(rest.strip_prefix("up ").filter(|_| verb == "open").unwrap_or(rest), c, false)?;
            let name = if name == "calc" { "calculator" } else { name };
            app(name, c).then(|| Intent::Launch { app: name.into() })
        }
        "exit" if rest == "this app" || app(rest, c) => Some(Intent::Close { window: window(rest, c)? }),
        "make" if rest.ends_with(" normal size") => Some(Intent::State {
            window: window(rest.strip_suffix(" normal size")?, c)?,
            state: State::Restore,
        }),
        "bring" if rest.ends_with(" back to normal size") => Some(Intent::State {
            window: window(rest.strip_suffix(" back to normal size")?, c)?,
            state: State::Restore,
        }),
        "bring" => focus(
            rest.strip_suffix(" to front").or_else(|| rest.strip_suffix(" to the front"))?,
            false,
        ),
        "close" | "shut" | "quit" | "kill" if !rest.split_whitespace().any(|w| matches!(w, "tab" | "tabs")) => {
            let window = window(rest, c)?;
            (!matches!(window, Window::Ordinal(_))).then_some(Intent::Close { window })
        }
        "center" => Some(Intent::Snap {
            window: window(rest, c)?,
            zone: Zone::Center,
        }),
        "make" if rest.contains(" take ") => {
            let (name, dest) = rest.split_once(" take ")?;
            Some(Intent::Snap {
                window: window(name, c)?,
                zone: zone(article(dest)).filter(|_| article(dest) != "top")?,
            })
        }
        "make" | "full" => Some(Intent::State {
            window: window(
                if verb == "make" {
                    rest.strip_suffix(" full size")
                        .or_else(|| rest.strip_suffix(" full"))
                        .or_else(|| rest.strip_suffix(" big"))?
                } else {
                    rest
                },
                c,
            )?,
            state: State::Maximize,
        }),
        "hide" if rest.ends_with(" window") => Some(Intent::State {
            window: window(rest, c)?,
            state: State::Minimize,
        }),
        "max" | "maximize" | "minimize" | "restore" | "toggle" => {
            let state = match verb {
                "max" | "maximize" => State::Maximize,
                "minimize" => State::Minimize,
                "restore" => State::Restore,
                _ => State::ToggleMaximize,
            };
            let rest = rest.strip_prefix("maximize ").filter(|_| verb == "toggle").unwrap_or(rest);
            Some(Intent::State {
                window: window(rest, c)?,
                state,
            })
        }
        _ => placement(s, c),
    }
}
