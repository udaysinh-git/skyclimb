//! Words from this computer, each source optional: the Windows user and display name, installed
//! application names (Start menu shortcut names) and folders directly under project roots. Read
//! from the environment and the disk only. Entries added here are marked `auto`, so the user can
//! remove them; removed names are never added again.

use std::path::{Path, PathBuf};

use super::lexicon::is_everyday;
use super::words::{Kind, MAX_WORDS, Word, letters};

/// Most auto entries of one kind.
pub const MAX_AUTO_APPS: usize = 150;
pub const MAX_AUTO_PROJECTS: usize = 80;

/// A name found on this computer and what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub kind: Kind,
}

/// Whether a name needs an entry: letters in it, 3 to 30 of them, at most 3 words, and not only
/// everyday or command words (the recogniser already writes those right). Dictionary words
/// that are app names ("Python") stay: correction never rewrites a lone dictionary word, but
/// the name helps hot words and the model.
pub fn worth_keeping(name: &str) -> bool {
    let l = letters(name);
    let words: Vec<String> = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_' || c == '.')
        .map(letters)
        .filter(|w| !w.is_empty())
        .collect();
    l.len() >= 3
        && l.len() <= 30
        && !words.is_empty()
        && words.len() <= 3
        && l.chars().any(|c| c.is_ascii_alphabetic())
        && !words
            .iter()
            .all(|w| w.len() <= 2 || is_everyday(w) || w.chars().all(|c| c.is_ascii_digit()))
}

/// Names from the Windows user name (`USERNAME`) and the display name: the user name whole, and
/// each word of the display name. An e-mail style name gives the part before the @.
pub fn user_names(user: Option<&str>, display: Option<&str>) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    let mut add = |s: &str| {
        let s = s.trim();
        if worth_keeping(s) && !out.iter().any(|f| f.name.eq_ignore_ascii_case(s)) {
            out.push(Found {
                name: s.to_string(),
                kind: Kind::Name,
            });
        }
    };
    if let Some(u) = user {
        let u = u.split('@').next().unwrap_or(u);
        add(u);
    }
    if let Some(d) = display {
        let d = d.split('@').next().unwrap_or(d);
        for w in d.split(|c: char| c.is_whitespace() || c == '.' || c == '_' || c == ',') {
            add(w);
        }
    }
    out
}

/// Words in shortcut names that mark something other than the app itself.
const NOT_APPS: &[&str] = &[
    "uninstall",
    "uninstaller",
    "readme",
    "read me",
    "help",
    "manual",
    "documentation",
    "docs",
    "website",
    "web site",
    "license",
    "licence",
    "release notes",
    "changelog",
    "what's new",
    "safe mode",
    "debug",
    "command prompt",
    "configuration",
    "config",
    "settings",
    "setup",
    "installer",
    "update",
    "updater",
    "repair",
    "support",
    "feedback",
    "about",
    "tutorial",
    "sample",
    "examples",
    "x86 native tools",
    "x64 native tools",
    "developer command",
    "developer powershell",
    "recovery",
    "migration",
];

/// The app name in a Start menu shortcut name ("Python 3.12 (64-bit)" -> "Python",
/// "Uninstall Foo" -> none). Version numbers, bracketed notes and architecture words go.
pub fn shortcut_app_name(stem: &str) -> Option<String> {
    let lower = stem.to_lowercase();
    if NOT_APPS.iter().any(|w| lower.contains(w)) {
        return None;
    }
    // Drop bracketed parts.
    let mut s = String::with_capacity(stem.len());
    let mut depth = 0i32;
    for c in stem.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ if depth <= 0 => s.push(c),
            _ => {}
        }
    }
    let words: Vec<&str> = s
        .split_whitespace()
        .filter(|w| {
            let l = w.to_lowercase();
            let version =
                l.trim_start_matches('v').chars().all(|c| c.is_ascii_digit() || c == '.') && l.chars().any(|c| c.is_ascii_digit());
            !(version
                || matches!(
                    l.as_str(),
                    "x64" | "x86" | "64-bit" | "32-bit" | "arm64" | "-" | "\u{2013}" | "\u{2014}" | "|"
                ))
        })
        .collect();
    let name = words.join(" ").trim_matches(|c: char| !c.is_alphanumeric()).to_string();
    worth_keeping(&name).then_some(name)
}

/// The Start menu program folders (the user's and all users').
pub fn start_menu_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(a) = std::env::var_os("APPDATA") {
        v.push(PathBuf::from(a).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(p) = std::env::var_os("ProgramData") {
        v.push(PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    v
}

/// App names from the shortcuts (`.lnk`, `.url`, `.appref-ms`) under `dirs`, two folders deep,
/// in file order, without repeats. Reads directory listings only.
pub fn app_names(dirs: &[PathBuf]) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    fn walk(dir: &Path, depth: usize, out: &mut Vec<Found>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut items: Vec<_> = rd.flatten().collect();
        items.sort_by_key(|e| e.file_name());
        for e in items.into_iter().take(400) {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                if depth < 2 {
                    walk(&p, depth + 1, out);
                }
                continue;
            }
            let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
            if !matches!(ext.as_str(), "lnk" | "url" | "appref-ms") {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Some(n) = shortcut_app_name(stem)
                && !out.iter().any(|f| f.name.eq_ignore_ascii_case(&n))
            {
                out.push(Found { name: n, kind: Kind::App });
            }
        }
    }
    for d in dirs {
        walk(d, 0, &mut out);
    }
    out
}

/// The usual project roots: Projects, source\repos, Documents\GitHub, code and dev under the
/// user folder, and \Projects on drives C to F that exist.
pub fn default_project_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        for sub in ["Projects", r"source\repos", r"Documents\GitHub", "code", "dev"] {
            roots.push(home.join(sub));
        }
    }
    for d in ['C', 'D', 'E', 'F'] {
        roots.push(format!(r"{d}:\Projects").into());
    }
    roots
}

/// Whether a folder name looks like a project worth an entry (not hidden, not a build folder).
pub fn project_folder_name(name: &str) -> Option<String> {
    let n = name.trim();
    if n.starts_with('.') || n.starts_with('_') || n.starts_with('$') {
        return None;
    }
    let l = n.to_lowercase();
    if matches!(
        l.as_str(),
        "node_modules"
            | "target"
            | "build"
            | "dist"
            | "bin"
            | "obj"
            | "out"
            | "tmp"
            | "temp"
            | "backup"
            | "backups"
            | "archive"
            | "old"
            | "new folder"
            | "appdata"
    ) {
        return None;
    }
    worth_keeping(n).then(|| n.to_string())
}

/// Folders directly under each root (at most 200 per root).
pub fn project_names(roots: &[PathBuf]) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    for r in roots {
        let Ok(rd) = std::fs::read_dir(r) else { continue };
        let mut names: Vec<String> = rd
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().to_str().map(String::from))
            .collect();
        names.sort();
        for n in names.into_iter().take(200) {
            if let Some(n) = project_folder_name(&n)
                && !out.iter().any(|f| f.name.eq_ignore_ascii_case(&n))
            {
                out.push(Found {
                    name: n,
                    kind: Kind::Project,
                });
            }
        }
    }
    out
}

/// Adds found names that are not in the list yet and were not removed by the user, as auto
/// entries, within the per-kind caps and `MAX_WORDS`. Returns how many were added.
pub fn seed_found(list: &mut Vec<Word>, removed: &[String], found: &[Found]) -> usize {
    let mut added = 0;
    for f in found {
        let n = f.name.trim();
        let l = letters(n);
        if !worth_keeping(n) || list.iter().any(|w| letters(&w.word) == l) || removed.iter().any(|r| letters(r) == l) {
            continue;
        }
        let cap = match f.kind {
            Kind::App => MAX_AUTO_APPS,
            Kind::Project => MAX_AUTO_PROJECTS,
            _ => MAX_WORDS,
        };
        if list.iter().filter(|w| w.auto && w.kind == f.kind).count() >= cap {
            continue;
        }
        if list.len() >= MAX_WORDS {
            break;
        }
        list.push(Word::new(n).with_auto(true).with_kind(f.kind));
        added += 1;
    }
    added
}

/// First-version shape: `names` (user and project names) and `apps`.
pub fn seed(list: &mut Vec<Word>, removed: &[String], names: &[String], apps: &[String]) -> usize {
    let found: Vec<Found> = names
        .iter()
        .map(|n| Found {
            name: n.clone(),
            kind: Kind::Other,
        })
        .chain(apps.iter().map(|n| Found {
            name: n.clone(),
            kind: Kind::App,
        }))
        .collect();
    seed_found(list, removed, &found)
}

/// Everything from this computer: user names (pass the display name, e.g. from
/// `GetUserNameExW(NameDisplay)`), Start menu apps, and folders under `roots`.
pub fn machine_names(display: Option<&str>, roots: &[PathBuf]) -> Vec<Found> {
    let user = std::env::var("USERNAME").ok();
    let mut v = user_names(user.as_deref(), display);
    v.extend(project_names(roots));
    v.extend(app_names(&start_menu_dirs()));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_names_parse() {
        let v = user_names(Some("udaysinh"), Some("Udaysinh Chauhan"));
        let n: Vec<&str> = v.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(n, vec!["udaysinh", "Chauhan"]);
        let v = user_names(Some("Admin"), Some("uday.sinh@example.com"));
        let n: Vec<&str> = v.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(n, vec!["Admin", "uday", "sinh"]);
        assert!(user_names(None, Some("John Smith")).iter().all(|f| f.kind == Kind::Name));
        assert!(user_names(Some("User"), None).is_empty());
    }

    #[test]
    fn shortcut_names_parse() {
        assert_eq!(shortcut_app_name("Python 3.12 (64-bit)").as_deref(), Some("Python"));
        assert_eq!(shortcut_app_name("Visual Studio Code").as_deref(), None);
        assert_eq!(shortcut_app_name("Figma").as_deref(), Some("Figma"));
        // App names the grammar already knows and the dictionary has are left out.
        assert_eq!(shortcut_app_name("Postman").as_deref(), None);
        assert_eq!(shortcut_app_name("Obsidian").as_deref(), None);
        assert_eq!(shortcut_app_name("Audacity").as_deref(), Some("Audacity"));
        assert_eq!(shortcut_app_name("Blender 4.2").as_deref(), Some("Blender"));
        assert_eq!(shortcut_app_name("Uninstall Zoom").as_deref(), None);
        assert_eq!(shortcut_app_name("Git Bash").as_deref(), Some("Git Bash"));
        assert_eq!(shortcut_app_name("Node.js command prompt").as_deref(), None);
        assert_eq!(shortcut_app_name("OBS Studio").as_deref(), Some("OBS Studio"));
        assert_eq!(shortcut_app_name("Notepad++").as_deref(), None);
        assert_eq!(shortcut_app_name("Calculator").as_deref(), None);
        assert_eq!(shortcut_app_name("Microsoft Teams").as_deref(), None);
        assert_eq!(shortcut_app_name("Adobe Acrobat Reader DC - Help").as_deref(), None);
    }

    #[test]
    fn project_folders_parse() {
        assert_eq!(project_folder_name("skyclimb").as_deref(), Some("skyclimb"));
        assert_eq!(project_folder_name("portfolio26").as_deref(), Some("portfolio26"));
        assert_eq!(project_folder_name("WeForms").as_deref(), Some("WeForms"));
        assert_eq!(project_folder_name(".git"), None);
        assert_eq!(project_folder_name("node_modules"), None);
        assert_eq!(project_folder_name("target"), None);
        assert_eq!(project_folder_name("my project"), None);
        assert_eq!(project_folder_name("2024"), None);
    }

    #[test]
    fn seeding_adds_once_and_respects_removals() {
        let mut list = vec![Word::new("UdaySinh")];
        let found = vec![
            Found {
                name: "udaysinh".into(),
                kind: Kind::Name,
            },
            Found {
                name: "skyclimb".into(),
                kind: Kind::Project,
            },
            Found {
                name: "a".into(),
                kind: Kind::Project,
            },
            Found {
                name: "portfolio26".into(),
                kind: Kind::Project,
            },
            Found {
                name: "Figma".into(),
                kind: Kind::App,
            },
            Found {
                name: "Settings".into(),
                kind: Kind::App,
            },
        ];
        let removed = vec!["Portfolio26".to_string()];
        assert_eq!(seed_found(&mut list, &removed, &found), 2);
        let got: Vec<&str> = list.iter().map(|w| w.word.as_str()).collect();
        assert_eq!(got, vec!["UdaySinh", "skyclimb", "Figma"]);
        assert!(list[1].auto && list[1].kind == Kind::Project);
        assert_eq!(seed_found(&mut list, &removed, &found), 0);
        let mut l2 = Vec::new();
        assert_eq!(seed(&mut l2, &[], &["WeForms".into()], &["Audacity".into()]), 2);
        assert_eq!(l2[1].kind, Kind::App);
    }

    #[test]
    fn walking_real_folders_is_bounded() {
        // This crate's folder as a project root: only project entries come back.
        let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let v = project_names(std::slice::from_ref(&here));
        assert!(v.iter().all(|f| f.kind == Kind::Project));
        assert!(app_names(&[here.join("no such folder")]).is_empty());
    }
}
