//! The correction against the project's own sentence corpora and a labelled set of misheard
//! names. Corpus sentences must come through unchanged; the labelled set gives precision and
//! recall (printed with `--nocapture`).

use std::time::Instant;

use skyclimb_vocab::{Kind, Lexicon, Word, correct, seed};

fn crates() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(crates().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// A list like the owner's: his own names and handles, then apps and project folders as the
/// seeding would add them (Start menu style names go through the same filter).
fn owner_list() -> Vec<Word> {
    let mut list: Vec<Word> = Vec::new();
    for (w, k, s) in [
        ("UdaySinh", Kind::Name, &[][..]),
        ("Rahul", Kind::Name, &["rahool"][..]),
        ("Shreyas", Kind::Name, &[][..]),
        ("Vikram", Kind::Name, &[][..]),
        ("Dhruv", Kind::Name, &[][..]),
        ("Priya", Kind::Name, &[][..]),
        ("Ananya", Kind::Name, &[][..]),
        ("Bhavesh", Kind::Name, &[][..]),
        ("Thakur", Kind::Name, &[][..]),
        ("Zoya", Kind::Name, &[][..]),
        ("Kshitij", Kind::Name, &["shitij", "kshitiz"][..]),
        ("Siddharth", Kind::Name, &[][..]),
        ("Aishwarya", Kind::Name, &[][..]),
        ("Venkatesh", Kind::Name, &[][..]),
        ("Zeev", Kind::Project, &[][..]),
        ("Namuchi", Kind::Project, &[][..]),
        ("agentdeck", Kind::Project, &["agent deck"][..]),
        ("Tether", Kind::Project, &[][..]),
        ("earshot", Kind::Project, &[][..]),
        ("Parakeet", Kind::Other, &[][..]),
        ("sherpa-onnx", Kind::Other, &["sherpa onyx"][..]),
        ("Kroko", Kind::Other, &[][..]),
        ("Hyderabad", Kind::Other, &[][..]),
    ] {
        list.push(Word::new(w).with_kind(k).with_sounds(s));
    }
    let projects = [
        "skyclimb",
        "portfolio26",
        "WeForms",
        "uday-frontend",
        "freefall",
        "asrlb",
        "mascot",
        "vrauto",
        "hnwork",
        "gdoc",
        "bankpdf",
        "tuiresearch",
        "dist-build",
        "sv-models",
        "walk",
    ];
    let apps = [
        "Audacity",
        "Blender 4.2",
        "OBS Studio",
        "Figma",
        "Docker Desktop",
        "Git Bash",
        "Notion",
        "Zoom",
        "Telegram",
        "Signal",
        "Steam",
        "Epic Games Launcher",
        "VLC media player",
        "7-Zip File Manager",
        "WinRAR",
        "PotPlayer",
        "LibreOffice Writer",
        "GIMP 2.10",
        "Inkscape",
        "Krita",
        "DaVinci Resolve",
        "Unity Hub",
        "Android Studio",
        "IntelliJ IDEA Community Edition",
        "PyCharm",
        "WebStorm",
        "Sublime Text",
        "Notepad++",
        "Cursor",
        "Windsurf",
        "Warp",
        "Wireshark",
        "PuTTY",
        "FileZilla",
        "WinSCP",
        "Brave",
        "Opera GX Browser",
        "Vivaldi",
        "Thunderbird",
        "Anki",
        "Logseq",
        "Joplin",
        "Canva",
        "CapCut",
        "Clipchamp",
        "paint.net",
        "ShareX",
        "Greenshot",
        "PowerToys (Preview)",
        "AutoHotkey Dash",
        "Rufus",
        "CPU-Z",
        "HWMonitor",
        "MSI Afterburner",
        "Razer Synapse",
        "Logitech G HUB",
        "GOG GALAXY",
        "Battle.net",
        "Riot Client",
        "Minecraft Launcher",
        "Roblox Player",
        "BlueStacks 5",
        "pgAdmin 4",
        "MySQL Workbench 8.0 CE",
        "DBeaver",
        "MongoDB Compass",
        "Insomnia",
        "Bruno",
        "Ollama",
        "LM Studio",
        "Zotero",
        "Calibre 7",
        "Kindle",
        "Python 3.12 (64-bit)",
        "Node.js",
        "Postman",
        "Obsidian",
        "Spotify",
        "Discord",
        "WhatsApp",
        "Slack",
        "Visual Studio Code",
        "Microsoft Teams",
        "Calculator",
        "Settings",
        "Camera",
        "Uninstall Zoom",
        "Tor Browser",
        "Proton VPN",
        "NordVPN",
        "Bitwarden",
        "KeePassXC",
        "Malwarebytes",
        "CCleaner",
        "Revo Uninstaller",
        "Ditto",
        "Flow Launcher",
        "Raycast",
        "Arc",
        "Zen Browser",
        "Floorp",
        "Mullvad Browser",
        "Ferdium",
        "Beeper",
        "Element",
        "Hoppscotch",
        "Termius",
        "MobaXterm",
        "Cmder",
        "Alacritty",
        "WezTerm",
        "Neovide",
        "Zed",
        "Lapce",
        "Godot",
        "Aseprite",
        "Pixelorama",
        "Reaper",
        "FL Studio 21",
        "Ableton Live 12 Suite",
        "Audition",
        "Lightroom",
        "Photoshop",
        "Premiere Pro",
        "After Effects",
        "Illustrator",
        "InDesign",
        "Acrobat",
        "Tally Prime",
        "Paytm",
        "PhonePe",
        "Groww",
        "Zerodha Kite",
        "Swiggy",
        "Zomato",
    ];
    let mut found: Vec<seed::Found> = projects
        .iter()
        .filter_map(|p| seed::project_folder_name(p))
        .map(|name| seed::Found { name, kind: Kind::Project })
        .collect();
    found.extend(
        apps.iter()
            .filter_map(|a| seed::shortcut_app_name(a))
            .map(|name| seed::Found { name, kind: Kind::App }),
    );
    seed::seed_found(&mut list, &[], &found);
    list
}

/// Sentences that must come through unchanged: the intent grammar's labelled phrases and test
/// strings, the ramble corpora (as said and as cleaned), and the bench prompts.
fn corpus() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in read("skyclimb-intent/phrases.tsv").lines() {
        if let Some((_, t)) = line.split_once('\t') {
            out.push(t.to_string());
        }
    }
    for f in ["skyclimb-ramble/corpus/tuned.tsv", "skyclimb-ramble/corpus/heldout.tsv"] {
        for line in read(f).lines().filter(|l| !l.starts_with('#')) {
            let cols: Vec<&str> = line.split('\t').collect();
            out.extend(
                cols.iter()
                    .skip(1)
                    .take(3)
                    .filter(|c| c.len() > 2 && **c != "=")
                    .map(|c| c.to_string()),
            );
        }
    }
    for line in read("skyclimb-ramble/corpus/heldout.src").lines().filter(|l| !l.starts_with('#')) {
        out.extend(
            line.split('|')
                .take(3)
                .map(str::trim)
                .filter(|c| c.len() > 2 && *c != "=" && *c != "-")
                .map(String::from),
        );
    }
    for f in ["skyclimb-intent/tests/commands.rs", "skyclimb-intent/tests/hands.rs"] {
        let src = read(f);
        let mut rest = src.as_str();
        while let Some(i) = rest.find('"') {
            let after = &rest[i + 1..];
            let Some(j) = after.find('"') else { break };
            let s = &after[..j];
            if s.contains(' ') && !s.contains('\\') && !s.contains('{') {
                out.push(s.to_string());
            }
            rest = &after[j + 1..];
        }
    }
    for line in read("skyclimb-voice/src/bench_prompts.txt")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
        out.push(line.trim().to_string());
    }
    // Everyday speech near the names in the list.
    out.extend(
        [
            "what day is it today",
            "today sing a song",
            "you say so",
            "the singer is here",
            "discard the changes",
            "the river is wide",
            "vacuum the carpet",
            "drive to the market",
            "a brave new world",
            "zoom in a bit",
            "the anchor was dropped",
            "priority mail",
            "tether the boat",
            "a parakeet in a cage",
            "I heard an ear shot",
            "the walk was long",
            "signal the driver",
            "steam the rice",
            "the cursor moved",
            "warp speed",
            "an element of surprise",
            "arc of the story",
            "a mascot for the team",
            "kindle the fire",
            "the reaper came",
            "audition for the play",
            "an acrobat at the circus",
            "bruno mars song",
            "thank you so much",
            "you did a great job",
            "neither of them",
            "please be quiet",
            "the shredder is broken",
            "seven days a week",
            "hey how are you",
            "you there",
        ]
        .map(String::from),
    );
    out
}

#[test]
fn corpus_sentences_come_through_unchanged() {
    let list = owner_list();
    let lex = Lexicon::new(&list);
    assert!(lex.len() > 120, "{} entries", lex.len());
    let sentences = corpus();
    assert!(sentences.len() > 1000, "{}", sentences.len());
    let mut changed = Vec::new();
    for s in &sentences {
        let c = correct(s, &lex);
        if c.text != *s || !c.edits.is_empty() {
            changed.push(format!(
                "{s:?} -> {:?} {:?}",
                c.text,
                c.edits.iter().map(|e| (&e.heard, &e.word, e.confidence)).collect::<Vec<_>>()
            ));
        }
    }
    println!(
        "must-not-change: {} sentences, {} entries, {} changed",
        sentences.len(),
        lex.len(),
        changed.len()
    );
    assert!(changed.is_empty(), "changed:\n{}", changed.join("\n"));
}

/// (heard, expected). Expected equal to heard means no change is right.
const LABELLED: &[(&str, &str)] = &[
    // The owner's report and its variants.
    ("search up uday singh on github", "search up UdaySinh on github"),
    ("open chrome and search for uday singh", "open chrome and search for UdaySinh"),
    ("search for udaysin", "search for UdaySinh"),
    ("search for udaysinh", "search for udaysinh"),
    ("search for you day sinh", "search for UdaySinh"),
    ("search for uday sing", "search for UdaySinh"),
    ("search for udai singh", "search for UdaySinh"),
    ("search for oday sinh", "search for UdaySinh"),
    ("look up uday singh's profile", "look up UdaySinh's profile"),
    ("type uday singh.", "type UdaySinh."),
    // Heard by Parakeet from synthetic voices (Windows Heera, Ravi, David).
    ("open chrome and search for udi sin", "open chrome and search for UdaySinh"),
    ("open chrome and search for udai sing", "open chrome and search for UdaySinh"),
    ("open the skyclim repo on github", "open the skyclimb repo on github"),
    ("open the skyclim rapo on github", "open the skyclimb rapo on github"),
    ("open chrome and search for the sink", "open chrome and search for the sink"),
    ("search up i sin on github", "search up i sin on github"),
    // Indian English swaps.
    ("message rahool saying hi", "message Rahul saying hi"),
    ("call wikram", "call Vikram"),
    ("send it to sreyas", "send it to Shreyas"),
    ("send it to shreyas", "send it to shreyas"),
    ("message druv", "message Dhruv"),
    ("message takur", "message Thakur"),
    ("message bavesh", "message Bhavesh"),
    ("message bhaavesh", "message Bhavesh"),
    ("text joya", "text Zoya"),
    ("text priyaa", "text Priya"),
    ("text pria", "text Priya"),
    ("email ananyaa", "email Ananya"),
    ("email an anya", "email Ananya"),
    ("email shitij", "email Kshitij"),
    ("email kshitiz", "email Kshitij"),
    ("email sidharth", "email Siddharth"),
    ("email siddarth", "email Siddharth"),
    ("email aishvarya", "email Aishwarya"),
    ("email ishwarya", "email Aishwarya"),
    ("email venkatesh", "email venkatesh"),
    ("email wenkatesh", "email Venkatesh"),
    ("email venkat esh", "email Venkatesh"),
    // Projects, apps, handles: split and merged.
    ("open the namuchi folder", "open the namuchi folder"),
    ("open the na muchi folder", "open the Namuchi folder"),
    ("open agent deck", "open agentdeck"),
    ("open the sherpa onyx docs", "open the sherpa-onnx docs"),
    ("open the portfolio 26 folder", "open the portfolio26 folder"),
    ("open we forms", "open WeForms"),
    ("open weforms", "open weforms"),
    ("open audasity", "open Audacity"),
    ("open davinci resolve", "open davinci resolve"),
    ("open da vinci resolve", "open DaVinci Resolve"),
    ("open logseek", "open Logseq"),
    ("open dee beaver", "open DBeaver"),
    ("open pycharm", "open pycharm"),
    ("open pie charm", "open PyCharm"),
    ("open hyderabad", "open hyderabad"),
    ("book a cab to haiderabad", "book a cab to Hyderabad"),
    ("open the croco model", "open the Kroko model"),
    ("run the parakeet model", "run the parakeet model"),
    // Things that must stay.
    ("today sing", "today sing"),
    ("what day sing", "what day sing"),
    ("search for singh", "search for singh"),
    ("call rahul", "call rahul"),
    ("the river is wide", "the river is wide"),
    ("zoom in", "zoom in"),
    ("open notepad", "open notepad"),
    ("priority mail", "priority mail"),
    ("vikram vedha movie", "vikram vedha movie"),
    ("drew a picture", "drew a picture"),
    ("open the door", "open the door"),
];

#[test]
fn precision_and_recall_on_the_labelled_set() {
    let list = owner_list();
    let lex = Lexicon::new(&list);
    let (mut tp, mut fp, mut fn_, mut tn) = (0, 0, 0, 0);
    let mut wrong = Vec::new();
    for (heard, want) in LABELLED {
        let c = correct(heard, &lex);
        let should_change = heard != want;
        let did_change = !c.edits.is_empty();
        match (should_change, did_change, c.text == *want) {
            (true, true, true) => tp += 1,
            (true, true, false) => {
                fp += 1;
                fn_ += 1;
                wrong.push(format!("wrong fix: {heard:?} -> {:?}, want {want:?}", c.text));
            }
            (true, false, _) => {
                fn_ += 1;
                wrong.push(format!("missed: {heard:?}"));
            }
            (false, true, _) => {
                fp += 1;
                wrong.push(format!("false fix: {heard:?} -> {:?}", c.text));
            }
            (false, false, _) => tn += 1,
        }
    }
    let precision = tp as f64 / (tp + fp).max(1) as f64;
    let recall = tp as f64 / (tp + fn_).max(1) as f64;
    println!(
        "labelled: {} cases, {tp} right fixes, {fp} wrong or false fixes, {fn_} missed, {tn} rightly unchanged; precision {:.3}, recall {:.3}",
        LABELLED.len(),
        precision,
        recall
    );
    for w in &wrong {
        println!("  {w}");
    }
    // Wrong rewrites are worse than missed ones.
    assert_eq!(fp, 0, "{wrong:#?}");
    assert!(recall >= 0.85, "recall {recall:.3}: {wrong:#?}");
}

#[test]
fn a_typical_clause_takes_well_under_a_millisecond() {
    // The owner's list padded to the 300-entry cap with made-up names.
    let mut list = owner_list();
    let syl = [
        "ra", "vi", "ka", "shan", "de", "mo", "ni", "tu", "la", "pa", "ji", "ro", "su", "me", "dh",
    ];
    let mut i = 0usize;
    while list.len() < skyclimb_vocab::MAX_WORDS {
        let name = format!("{}{}{}", syl[i % 15], syl[(i / 15) % 15], syl[(i / 225 + i) % 15]);
        if !list.iter().any(|w| w.word.eq_ignore_ascii_case(&name)) {
            list.push(Word::new(&name).with_kind(Kind::Name));
        }
        i += 1;
    }
    let t = Instant::now();
    let lex = Lexicon::new(&list);
    let build = t.elapsed();
    let clauses = [
        "open chrome and search for uday singh on github",
        "put this window on the left and vs code on the right",
        "okay so um can you like open the downloads folder please",
        "message rahool saying I will be late for the meeting today",
    ];
    let _ = correct(clauses[0], &lex);
    let n = 400;
    let t = Instant::now();
    for i in 0..n {
        std::hint::black_box(correct(clauses[i % clauses.len()], &lex));
    }
    let per = t.elapsed().as_secs_f64() * 1000.0 / n as f64;
    println!(
        "{} entries: built in {:.2} ms, {per:.3} ms per clause ({})",
        lex.len(),
        build.as_secs_f64() * 1000.0,
        if cfg!(debug_assertions) { "debug build" } else { "release build" }
    );
    let budget = if cfg!(debug_assertions) { 10.0 } else { 1.0 };
    assert!(per < budget, "{per} ms");
}
