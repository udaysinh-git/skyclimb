//! Tasks side by side. A request said while a task runs used to wait its turn; now it goes to a
//! session of its own when it is independent work, and to the running task's session when it
//! follows up on it. This holds the two decisions and nothing else, so both can be tested without
//! Claude Code: where a request goes ([`route`]), and which sessions to start, keep or unload
//! ([`Pool`]).
//!
//! Every session acts through the same engine (one `skyclimb serve`, the others join it with
//! `skyclimb attach`), which runs one tool call at a time: two tasks take turns between their steps
//! and never act at the same moment. What runs in parallel is the model's thinking, which is most of
//! a turn.

use std::time::{Duration, Instant};

/// A session: the first one (started with the pop-up) or one more beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Main,
    Side(u32),
}

/// A task in flight, as the router sees it.
#[derive(Clone, Debug)]
pub struct Running {
    pub owner: Owner,
    /// What the user asked (the first clause).
    pub text: String,
    /// The window in front when it was asked.
    pub fg: isize,
    pub since: Instant,
}

/// Where a request goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// To this task's session, as its next message (a follow-up, or work in the same window).
    Follow(Owner),
    /// Independent work: a session of its own.
    Apart,
}

/// Words that point back at what is being done ("make it bold", "no, the other one").
const BACK: &[&str] = &[
    "it", "its", "it's", "that", "them", "those", "they", "other", "same", "again", "also", "too", "instead", "more", "less", "undo",
    "back",
];

/// First words that continue the running task.
const LEADS: &[&str] = &["and", "also", "then", "no", "actually", "instead", "but", "wait", "sorry", "plus"];

fn words(s: &str) -> Vec<String> {
    s.split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// Apps people name by a short word, known before the launcher's index has loaded.
const COMMON_APPS: &[&str] = &[
    "word",
    "excel",
    "outlook",
    "powerpoint",
    "onenote",
    "teams",
    "whatsapp",
    "telegram",
    "chrome",
    "edge",
    "firefox",
    "notepad",
    "calculator",
    "file explorer",
    "explorer",
    "paint",
    "photos",
    "spotify",
    "slack",
    "discord",
    "zoom",
    "vs code",
    "terminal",
    "settings",
    "mail",
    "calendar",
];

/// Generic words in app names that do not name an app by themselves.
const NOT_APPS: &[&str] = &[
    "microsoft",
    "windows",
    "google",
    "app",
    "the",
    "and",
    "for",
    "new",
    "desktop",
    "studio",
];

/// The names the router matches requests against: the common ones, each indexed app's full name and
/// its last word ("Microsoft Excel" gives "microsoft excel" and "excel"), lower case.
pub fn app_words(index: &[String]) -> Vec<String> {
    let mut out: Vec<String> = COMMON_APPS.iter().map(|s| s.to_string()).collect();
    for n in index {
        let n = n.trim().to_lowercase();
        if n.chars().count() >= 3 {
            out.push(n.clone());
        }
        if let Some(last) = n.split_whitespace().last()
            && last.chars().count() >= 4
            && !NOT_APPS.contains(&last)
        {
            out.push(last.to_string());
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The app names (from `apps`, lower case, one or more words) said in `text`.
pub fn apps_named(text: &str, apps: &[String]) -> Vec<String> {
    let w = words(text);
    let joined = format!(" {} ", w.join(" "));
    let mut out: Vec<String> = apps
        .iter()
        .map(|a| a.trim().to_lowercase())
        .filter(|a| a.chars().count() >= 3 && joined.contains(&format!(" {a} ")))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Whether `text` follows up on the work in flight rather than starting something new.
pub fn follows_up(text: &str) -> bool {
    if text.starts_with("Correction:") {
        return true;
    }
    let w = words(text);
    w.first().is_some_and(|f| LEADS.contains(&f.as_str())) || w.iter().any(|x| BACK.contains(&x.as_str()))
}

/// Decides where `text` goes while `running` tasks are in flight. `fg` is the window in front now,
/// `apps` the app names known to the launcher.
///
/// - It names an app a running task named: that task. It names only other apps: apart.
/// - It follows up ("also make it bold", "no, the other one"): the task in the window in front,
///   else the newest one.
/// - Otherwise it is self-contained: apart when the window in front is not one a task is working
///   in, else behind that task (the same window).
pub fn route(text: &str, fg: isize, running: &[Running], apps: &[String]) -> Route {
    let Some(newest) = running.iter().max_by_key(|r| r.since) else {
        return Route::Apart;
    };
    let in_front = running.iter().filter(|r| r.fg == fg && fg != 0).max_by_key(|r| r.since);
    let named = apps_named(text, apps);
    if !named.is_empty() {
        let same = running
            .iter()
            .filter(|r| apps_named(&r.text, apps).iter().any(|a| named.contains(a)))
            .max_by_key(|r| r.since);
        return match same {
            Some(r) => Route::Follow(r.owner),
            None if follows_up(text) && named.len() == 1 && words(text).len() <= 3 => Route::Follow(newest.owner),
            None => Route::Apart,
        };
    }
    if follows_up(text) {
        return Route::Follow(in_front.unwrap_or(newest).owner);
    }
    match in_front {
        Some(r) => Route::Follow(r.owner),
        None => Route::Apart,
    }
}

/// Whether a request is short and self-contained enough for the quick-tasks model.
pub fn quick(text: &str) -> bool {
    let n = words(text).len();
    (1..=10).contains(&n) && !text.contains('?')
}

/// Verbs a one-step request starts with when it names what to act on.
const ONE_STEP: &[&str] = &[
    "click", "press", "tap", "open", "close", "scroll", "type", "select", "check", "uncheck", "tick", "untick", "minimise", "minimize",
    "maximise", "maximize", "switch", "go", "focus", "expand", "collapse", "toggle", "hit",
];

/// Words that make a request visual, open ended or several steps: the main model takes those.
const HARD: &[&str] = &[
    "this",
    "that",
    "these",
    "those",
    "here",
    "there",
    "it",
    "picture",
    "image",
    "photo",
    "icon",
    "logo",
    "colour",
    "color",
    "see",
    "look",
    "looks",
    "what",
    "where",
    "why",
    "how",
    "which",
    "screen",
    "find",
    "search",
    "write",
    "draft",
    "reply",
    "summarise",
    "summarize",
    "explain",
    "show",
    "then",
    "and",
    "also",
    "after",
    "every",
    "all",
    "each",
    "compare",
    "fix",
    "drag",
    "draw",
    "move",
    "copy",
    "paste",
    "delete",
    "remove",
    "send",
    "buy",
    "pay",
    "submit",
    "post",
];

/// Model routing ("auto"): a short request that starts with a one-step verb and names its target,
/// with nothing visual, open ended or multi-step about it. Conservative: anything unclear stays
/// with the main model.
pub fn simple(text: &str) -> bool {
    let w = words(text);
    if !quick(text) || w.len() < 2 || text.contains(['?', ',', ';']) {
        return false;
    }
    ONE_STEP.contains(&w[0].as_str()) && !w.iter().any(|x| HARD.contains(&x.as_str()))
}

/// One session beside the first.
#[derive(Clone, Debug)]
pub struct Slot {
    pub id: u32,
    pub model: String,
    /// Primed and waiting for work.
    pub ready: bool,
    pub busy: bool,
    pub idle_since: Instant,
}

/// The sessions beside the first: how many at most, which is free, what to start or unload.
#[derive(Debug, Default)]
pub struct Pool {
    pub slots: Vec<Slot>,
    next: u32,
}

/// An idle extra session is closed after this long (one warm spare stays).
pub const IDLE_UNLOAD: Duration = Duration::from_secs(10 * 60);

impl Pool {
    /// A new slot number (1, 2, ...; never reused while the pop-up runs).
    pub fn add(&mut self, model: &str, now: Instant) -> u32 {
        self.next += 1;
        self.slots.push(Slot {
            id: self.next,
            model: model.to_string(),
            ready: false,
            busy: false,
            idle_since: now,
        });
        self.next
    }

    pub fn remove(&mut self, id: u32) {
        self.slots.retain(|s| s.id != id);
    }

    pub fn get(&mut self, id: u32) -> Option<&mut Slot> {
        self.slots.iter_mut().find(|s| s.id == id)
    }

    /// A ready, idle session for a task, preferring one on `model`.
    pub fn free(&self, model: &str) -> Option<u32> {
        let idle = || self.slots.iter().filter(|s| s.ready && !s.busy);
        idle().find(|s| s.model == model).or_else(|| idle().next()).map(|s| s.id)
    }

    /// Whether one more session fits under `cap` tasks at once (the first session counts as one).
    pub fn room(&self, cap: usize) -> bool {
        1 + self.slots.len() < cap.max(1)
    }

    /// Whether to start a spare now: one idle session (ready or starting) is kept while there is room,
    /// so the next task beside the first does not wait for Claude Code to start.
    pub fn wants_spare(&self, cap: usize) -> bool {
        self.room(cap) && !self.slots.iter().any(|s| !s.busy)
    }

    /// Idle sessions to close: those idle longer than `after`, except one spare; and any beyond `cap`.
    pub fn to_unload(&self, cap: usize, now: Instant, after: Duration) -> Vec<u32> {
        let mut idle: Vec<&Slot> = self.slots.iter().filter(|s| !s.busy).collect();
        // Newest first: the most recently used stays as the spare.
        idle.sort_by_key(|s| std::cmp::Reverse(s.idle_since));
        let mut out: Vec<u32> = idle
            .iter()
            .skip(1)
            .filter(|s| now.saturating_duration_since(s.idle_since) >= after)
            .map(|s| s.id)
            .collect();
        // Over the cap: the oldest idle ones go too, as many as it takes.
        let over = (1 + self.slots.len()).saturating_sub(cap.max(1));
        for s in idle.iter().rev() {
            if out.len() >= over {
                break;
            }
            if !out.contains(&s.id) {
                out.push(s.id);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_one_step_requests_go_to_the_quick_model() {
        for t in [
            "click the save button",
            "press enter",
            "close the downloads tab",
            "scroll down",
            "open settings",
            "check remember me",
        ] {
            assert!(simple(t), "{t}");
        }
        for t in [
            "click that",
            "what is this button",
            "open notepad and type hello",
            "delete the draft",
            "send the email",
            "click the blue icon on the left",
            "find the latest invoice",
            "click",
            "move the window to the left please now quickly then save it",
            "is the save button there?",
        ] {
            assert!(!simple(t), "{t}");
        }
    }

    fn apps() -> Vec<String> {
        ["word", "excel", "outlook", "calculator", "notepad", "file explorer", "whatsapp"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    fn task(owner: Owner, text: &str, fg: isize, ago_ms: u64, now: Instant) -> Running {
        Running {
            owner,
            text: text.into(),
            fg,
            since: now - Duration::from_millis(ago_ms),
        }
    }

    #[test]
    fn independent_work_goes_apart_and_follow_ups_go_to_their_task() {
        let now = Instant::now();
        let a = apps();
        let word = [task(Owner::Main, "write a thank you note in Word", 0x10, 4000, now)];
        // Another app, named: its own session.
        assert_eq!(route("open the calculator", 0x10, &word, &a), Route::Apart);
        assert_eq!(route("check my mail in Outlook", 0x10, &word, &a), Route::Apart);
        // Back references and leads: the running task.
        for s in [
            "also make it bold",
            "no, the other one",
            "undo that",
            "Correction: Arial",
            "and save",
        ] {
            assert_eq!(route(s, 0x20, &word, &a), Route::Follow(Owner::Main), "{s}");
        }
        // Nothing pointing back, said in another window: its own session.
        assert_eq!(route("make a new folder on the desktop", 0x20, &word, &a), Route::Apart);
        assert_eq!(route("make the title bigger", 0x10, &word, &a), Route::Follow(Owner::Main));
        // The same app named again: the same task.
        assert_eq!(route("in Word, add a heading", 0x20, &word, &a), Route::Follow(Owner::Main));
        // Self-contained, said in the window the task works in: behind it. Elsewhere: apart.
        assert_eq!(
            route("scroll to the bottom and summarise", 0x10, &word, &a),
            Route::Follow(Owner::Main)
        );
        assert_eq!(route("summarise this page", 0x30, &word, &a), Route::Apart);
    }

    #[test]
    fn with_two_tasks_a_follow_up_goes_to_the_one_in_front_or_the_newest() {
        let now = Instant::now();
        let a = apps();
        let two = [
            task(Owner::Main, "write a note in Word", 0x10, 9000, now),
            task(Owner::Side(1), "add up column B in Excel", 0x20, 3000, now),
        ];
        assert_eq!(route("make it bold", 0x10, &two, &a), Route::Follow(Owner::Main));
        assert_eq!(route("make it bold", 0x20, &two, &a), Route::Follow(Owner::Side(1)));
        // Neither window in front: the newest.
        assert_eq!(route("make it bold", 0x99, &two, &a), Route::Follow(Owner::Side(1)));
        // Named: by app, whatever is in front.
        assert_eq!(route("in Word, add a heading", 0x20, &two, &a), Route::Follow(Owner::Main));
        assert_eq!(route("sort it in Excel", 0x10, &two, &a), Route::Follow(Owner::Side(1)));
        // Nothing running: apart (the caller sends it to the first session as always).
        assert_eq!(route("open notepad", 0x10, &[], &a), Route::Apart);
    }

    #[test]
    fn app_names_are_whole_words() {
        let a = apps();
        assert_eq!(apps_named("open File Explorer please", &a), vec!["file explorer".to_string()]);
        assert!(apps_named("a wordy reply", &a).is_empty());
        assert!(apps_named("", &a).is_empty());
        let w = app_words(&[
            "Microsoft Excel".to_string(),
            "Windows Terminal".to_string(),
            "Microsoft Store".to_string(),
        ]);
        assert!(w.contains(&"excel".to_string()) && w.contains(&"microsoft excel".to_string()));
        assert!(w.contains(&"store".to_string()) && !w.contains(&"microsoft".to_string()));
        assert!(quick("open the calculator"));
        assert!(!quick("what is on my screen?"));
        assert!(!quick(
            "go through every unread mail and file each one in the folder it belongs to please"
        ));
    }

    #[test]
    fn the_pool_keeps_one_spare_under_the_cap_and_unloads_idle_extras() {
        let t0 = Instant::now();
        let mut p = Pool::default();
        // Cap 3: the first session plus two beside it.
        assert!(p.wants_spare(3));
        let a = p.add("sonnet", t0);
        assert!(!p.wants_spare(3), "one spare starting is enough");
        assert_eq!(p.free("sonnet"), None, "not primed yet");
        p.get(a).unwrap().ready = true;
        assert_eq!(p.free("opus"), Some(a), "any idle one when none is on the model");
        p.get(a).unwrap().busy = true;
        assert!(p.wants_spare(3), "the spare went to work: start another");
        let b = p.add("sonnet", t0);
        assert!(!p.room(3) && !p.wants_spare(3));
        p.get(b).unwrap().ready = true;
        // Cap 1: nothing beside the first.
        assert!(!Pool::default().room(1) && !Pool::default().wants_spare(1));
        // Both idle for a long time: one spare stays.
        for s in p.slots.iter_mut() {
            s.busy = false;
        }
        p.get(a).unwrap().idle_since = t0;
        p.get(b).unwrap().idle_since = t0 + Duration::from_secs(1);
        let later = t0 + IDLE_UNLOAD + Duration::from_secs(5);
        assert_eq!(p.to_unload(3, later, IDLE_UNLOAD), vec![a]);
        assert!(p.to_unload(3, t0 + Duration::from_secs(5), IDLE_UNLOAD).is_empty());
        // The cap lowered to 2: one beside the first at most, the older idle one goes now.
        assert_eq!(p.to_unload(2, t0 + Duration::from_secs(5), IDLE_UNLOAD), vec![a]);
        // A busy session is never unloaded.
        p.get(a).unwrap().busy = true;
        assert_eq!(p.to_unload(1, later, IDLE_UNLOAD), vec![b]);
        p.remove(b);
        assert_eq!(p.slots.len(), 1);
        // Numbers are not reused.
        assert_eq!(p.add("sonnet", t0), 3);
    }
}
