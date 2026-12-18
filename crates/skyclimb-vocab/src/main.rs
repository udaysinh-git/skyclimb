//! `skyclimb-vocab`: try the word list from a terminal. Offline; reads files only.
//!
//! ```text
//! skyclimb-vocab correct [--words FILE] TEXT...    rewrite misheard names in TEXT
//! skyclimb-vocab key TEXT...                       the phonetic key of TEXT
//! skyclimb-vocab spell TEXT...                     parse "that's spelled ..."
//! skyclimb-vocab seed [--root DIR]... [--display NAME]  names found on this computer
//! skyclimb-vocab context [--words FILE] [TEXT...]  the model context line
//! skyclimb-vocab hotwords [--words FILE] [--max N] hot-word lines for --hotwords
//! ```
//!
//! `--words FILE` is a settings file, a vocab.json, or lines like "UdaySinh = uday singh".
//! Without it the pop-up's settings file is read (%LOCALAPPDATA%\skyclimb\voice\settings.json).

use std::path::PathBuf;
use std::time::Instant;

use skyclimb_vocab::{Lexicon, Word, context_line, correct, hotword_lines, load_file, parse_command, phonetic, seed, spell};

fn settings_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("skyclimb").join("voice").join("settings.json")
}

fn take_value(args: &mut Vec<String>, key: &str) -> Option<String> {
    let i = args.iter().position(|a| a == key)?;
    if i + 1 >= args.len() {
        args.remove(i);
        return None;
    }
    let v = args.remove(i + 1);
    args.remove(i);
    Some(v)
}

fn words(args: &mut Vec<String>) -> Result<Vec<Word>, String> {
    let path = take_value(args, "--words").map(PathBuf::from).unwrap_or_else(settings_path);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    load_file(&path)
}

fn run() -> Result<(), String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "help" {
        println!(
            "{}",
            include_str!("main.rs")
                .lines()
                .skip(2)
                .take(8)
                .map(|l| l.trim_start_matches("//! "))
                .collect::<Vec<_>>()
                .join("\n")
        );
        return Ok(());
    }
    let cmd = args.remove(0);
    match cmd.as_str() {
        "correct" => {
            let ws = words(&mut args)?;
            let t = Instant::now();
            let lex = Lexicon::new(&ws);
            let build = t.elapsed();
            let text = args.join(" ");
            let t = Instant::now();
            let c = correct(&text, &lex);
            let took = t.elapsed();
            println!("{}", c.text);
            for e in &c.edits {
                println!(
                    "  {:?} -> {:?} (confidence {:.2}, {}{})",
                    e.heard,
                    e.word,
                    e.confidence,
                    e.kind.as_str(),
                    if e.auto { ", auto" } else { "" }
                );
            }
            eprintln!(
                "{} entries, built in {:.2} ms, corrected in {:.3} ms",
                lex.len(),
                build.as_secs_f64() * 1000.0,
                took.as_secs_f64() * 1000.0
            );
        }
        "key" => {
            let text = args.join(" ");
            println!("{}", String::from_utf8_lossy(&phonetic::key(&text)));
        }
        "spell" => {
            let text = args.join(" ");
            match parse_command(&text) {
                Some(c) => println!("written {:?}, target {:?}", c.written, c.target),
                None => match spell::spelled(&text) {
                    Some(w) => println!("letters only: {w:?}"),
                    None => println!("not a spelling"),
                },
            }
        }
        "seed" => {
            let display = take_value(&mut args, "--display");
            let mut roots = Vec::new();
            while let Some(r) = take_value(&mut args, "--root") {
                roots.push(PathBuf::from(r));
            }
            if roots.is_empty() {
                roots = seed::default_project_roots();
            }
            for f in seed::machine_names(display.as_deref(), &roots) {
                println!("{}\t{}", f.kind.as_str(), f.name);
            }
        }
        "context" => {
            let ws = words(&mut args)?;
            let lex = Lexicon::new(&ws);
            let text = args.join(" ");
            println!(
                "{}",
                context_line(&ws, Some(&lex), &text, skyclimb_vocab::CONTEXT_CHARS).unwrap_or_default()
            );
        }
        "hotwords" => {
            let max = take_value(&mut args, "--max").and_then(|v| v.parse().ok()).unwrap_or(100);
            let ws = words(&mut args)?;
            for l in hotword_lines(&ws, max) {
                println!("{l}");
            }
        }
        other => return Err(format!("unknown command '{other}'; see skyclimb-vocab --help")),
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("skyclimb-vocab: {e}");
        std::process::exit(1);
    }
}
