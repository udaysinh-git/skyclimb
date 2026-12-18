use super::*;
fn norm(s: &str) -> String {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
fn query(q: &str) -> String {
    let s = norm(q);
    let s = s.strip_prefix("the ").unwrap_or(&s);
    match s {
        "vs code" | "vscode" => "visual studio code",
        "bt settings" => "bluetooth settings",
        _ => s,
    }
    .into()
}
fn score(q: &str, s: &str) -> u8 {
    if q.is_empty() {
        return 0;
    }
    if q == s {
        return 100;
    }
    if s.split_whitespace().any(|w| w == q) {
        return 92;
    }
    if s.contains(q) {
        return 85;
    }
    if q.split_whitespace().all(|w| s.contains(w)) {
        return 81;
    }
    if q.len() < 4 || q.len() > 128 {
        return 0;
    }
    // Bounded edit distance against individual words, two rows of storage.
    let a: Vec<_> = q.chars().collect();
    for word in s.split_whitespace().chain(std::iter::once(s)) {
        if word.chars().count().abs_diff(a.len()) > 2 {
            continue;
        }
        let mut row: Vec<_> = (0..=a.len()).collect();
        for (i, b) in word.chars().enumerate() {
            let mut prev = i;
            row[0] = i + 1;
            for (j, &c) in a.iter().enumerate() {
                let old = row[j + 1];
                row[j + 1] = (old + 1).min(row[j] + 1).min(prev + usize::from(b != c));
                prev = old;
            }
        }
        if row[a.len()] <= if a.len() >= 6 { 2 } else { 1 } {
            return 73;
        }
    }
    0
}
pub fn windows(q: &str, mut v: Vec<WindowInfo>) -> Vec<WindowInfo> {
    let q = query(q);
    let own = |w: &WindowInfo| {
        w.pid == std::process::id()
            || matches!(
                w.process.to_ascii_lowercase().as_str(),
                "skyclimb.exe" | "skyclimb-voice.exe" | "skyclimb-overlay.exe" | "skyclimb-winops.exe"
            )
    };
    let own_foreground = v.iter().any(|w| w.is_foreground && own(w));
    v.retain(|w| !own(w));
    let ordinal = [
        "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth",
    ]
    .iter()
    .position(|&x| x == q.trim_end_matches(" window"));
    let current = v.iter().position(|w| w.is_foreground);
    let selected = match q.as_str() {
        "this" | "current" | "this window" | "current window" => match current {
            Some(i) => Some(i),
            None if own_foreground => Some(0),
            None => return vec![],
        },
        "other" | "previous" | "other window" | "previous window" => Some(current.map_or(1, |i| if i == 0 { 1 } else { 0 })),
        _ => ordinal,
    };
    for (i, w) in v.iter_mut().enumerate() {
        let p = norm(w.process.to_lowercase().trim_end_matches(".exe"));
        let alias = match p.as_str() {
            "code" => "visual studio code",
            "excel" | "scalc" => "spreadsheet",
            "msedge" => "edge",
            "winword" => "word",
            "explorer" => "file explorer",
            _ => "",
        };
        w.score = if let Some(n) = selected {
            if n == i { 100 } else { 0 }
        } else {
            let t = norm(&w.title);
            let sheet = if q == "spreadsheet" && (t.contains("google sheets") || t.contains("xlsx")) {
                96
            } else {
                0
            };
            score(&q, &p).max(score(&q, alias)).max(score(&q, &t)).max(sheet)
        };
    }
    v.retain(|w| w.score > 0);
    v.sort_by_key(|w| std::cmp::Reverse(w.score));
    v
}
pub fn prepare(v: &mut Vec<App>) {
    v.sort_by_cached_key(|a| {
        (
            norm(&a.name),
            match a.source {
                Source::Settings => 0,
                Source::Shortcut => 1,
                Source::Packaged => 2,
                Source::AppPath => 3,
            },
        )
    });
    v.dedup_by(|a, b| norm(&a.name) == norm(&b.name) && std::mem::discriminant(&a.source) != std::mem::discriminant(&b.source));
}
pub fn apps(q: &str, v: &[App]) -> Vec<App> {
    let q = query(q);
    let mut out = vec![];
    for app in v {
        let name = norm(&app.name);
        let mut rank = score(&q, &name);
        if q == "visual studio code" && name == "code" {
            rank = 90
        }
        if rank > 0 {
            out.push(App {
                score: rank,
                ..app.clone()
            })
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.score));
    out.truncate(8);
    out
}
pub fn ambiguous(v: &[App]) -> bool {
    v[0].score < 85 || v.get(1).is_some_and(|b| v[0].score - b.score < 6)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refs() {
        let v: Vec<_> = ["chrome.exe", "Code.exe", "EXCEL.exe"]
            .iter()
            .enumerate()
            .map(|(i, p)| WindowInfo {
                hwnd: i as isize,
                pid: 1,
                process: p.to_string(),
                title: "Budget".into(),
                monitor: 0,
                state: Show::Normal,
                frame: Rect::default(),
                is_foreground: i == 0,
                score: 0,
            })
            .collect();
        for (q, id) in [
            ("this", 0),
            ("chorme", 0),
            ("other", 1),
            ("second window", 1),
            ("vs code", 1),
            ("the spreadsheet", 2),
        ] {
            assert_eq!(windows(q, v.clone())[0].hwnd, id)
        }
        assert_eq!(windows("budget", v).len(), 3);
    }
    #[test]
    fn names() {
        let v: Vec<_> = [
            "Google Chrome",
            "Chrome Beta",
            "Visual Studio Code",
            "Settings",
            "Bluetooth settings",
        ]
        .iter()
        .map(|n| App {
            name: n.to_string(),
            target: String::new(),
            source: Source::Shortcut,
            score: 0,
        })
        .collect();
        assert!(ambiguous(&apps("chrome", &v)));
        assert!(!ambiguous(&apps("settings", &v)));
        assert_eq!(apps("vs code", &v)[0].score, 100);
        assert!(apps("", &v).is_empty());
    }
}
