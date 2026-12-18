# Wiring skyclimb-vocab into the pop-up

`skyclimb-vocab` replaces `crates/skyclimb-voice/src/mywords.rs` with the same function names
and shapes where it could. The word list stays in the settings file (`words`,
`words_removed`); nothing new is stored unless you add the optional `kind` key below.

Order of passes for every recognised clause (and partial):

    recogniser -> skyclimb_vocab::correct -> ramble -> intent / model

## 1. Dependency

`crates/skyclimb-voice/Cargo.toml`, under `[dependencies]`:

```toml
# My words: correction pass, spelling by voice, seeding, model context, hot words.
skyclimb-vocab = { path = "../skyclimb-vocab" }
```

Then in `crates/skyclimb-voice/src/bench.rs` replace the three lines

```rust
#[allow(dead_code, unused_imports)]
#[path = "../../skyclimb-vocab/src/lib.rs"]
pub(crate) mod vocab;
```

with

```rust
pub(crate) use skyclimb_vocab as vocab;
```

(`eval.rs` reaches it as `crate::bench::vocab`, so it keeps working.) Once `app.rs` no longer
uses it, delete `mywords.rs` and its `mod mywords;` line in `main.rs`.

## 2. Types

| Item | Shape |
|---|---|
| `skyclimb_vocab::Word` | `{ word: String, sounds_like: Vec<String>, auto: bool, kind: Kind }` |
| `skyclimb_vocab::Kind` | `Name`, `App`, `Project`, `Other` (default); `as_str()` / `Kind::parse` use `"name"`, `"app"`, `"project"`, `"other"` |
| `Word::from_parts(&str, &[String], bool)` | from the settings crate's `Word` fields; kind `Other` |
| `skyclimb_vocab::Lexicon` | built list; `Lexicon::new(&[Word])`, `Lexicon::from_parts(iter of (&str, &[String], bool))`, `is_empty()`, `len()` |
| `Lexicon::correct(&self, &str) -> (String, Vec<Fix>)` | same as `mywords::Lexicon::correct`; `Fix { heard, word }` |
| `skyclimb_vocab::correct(&str, &Lexicon) -> Corrected` | `Corrected { text, edits: Vec<Edit> }`, `Edit { heard, word, start, len, confidence, kind, auto }` |

A conversion helper for `app.rs`:

```rust
fn vocab_words(ws: &[skyclimb_ui::settings::Word]) -> Vec<skyclimb_vocab::Word> {
    ws.iter().map(|w| skyclimb_vocab::Word::from_parts(&w.word, &w.sounds_like, w.auto)).collect()
}
```

## 3. Settings keys

Unchanged: `words` is an array of `{"word": "UdaySinh", "sounds_like": ["uday singh"], "auto": false}`
and `words_removed` an array of strings (auto entries the user removed; never seeded again).

Optional, if you want kinds kept: add `kind: String` to `skyclimb_ui::settings::Word` with
`#[serde(default)]` (values `name`, `app`, `project`, `other`) and pass it through with
`Word::from_parts(..).with_kind(Kind::parse(&w.kind))`. Without it every entry is `other`; only
the model line's ordering and the bench's name/app split use the kind.

A stand-alone file of the same shape also works (`{"words": [...], "words_removed": [...]}`,
default path `%LOCALAPPDATA%\skyclimb\voice\vocab.json`, `words::load_file` / `words::save_file`);
the CLI and the bench read either file, or plain lines such as `UdaySinh = uday singh, today sing`.

## 4. Call sites in `crates/skyclimb-voice/src/app.rs`

Line numbers are from the current file.

| Line | Now | Change to |
|---|---|---|
| 638 | `words: crate::mywords::Lexicon,` | `words: skyclimb_vocab::Lexicon,` |
| 798 | `crate::mywords::Lexicon::default()` | `skyclimb_vocab::Lexicon::default()` |
| 868, 2088, 2513 | `crate::mywords::Lexicon::new(&s.words)` | `skyclimb_vocab::Lexicon::new(&vocab_words(&s.words))` |
| 2882 | `self.words.correct(&p).0` on partials | unchanged (same method) |
| 2890 | `let (fixed, fixes) = self.words.correct(&text);` | unchanged; or `skyclimb_vocab::correct(&text, &self.words)` to log `edits[i].confidence` |
| 861 | `mywords::seed(&mut s.words, &removed, &mywords::machine_names(), &[])` | see 5 |
| 1492 | `mywords::seed(&mut self.ui_set.words, &removed, &[], &names)` (app index) | see 5 |
| 2528 to 2575 | `fn spell`: own run search with `mywords::key` / `lev` | see 6 |
| 4196 | `crate::mywords::spelled(&text)` | `skyclimb_vocab::spelled(&text)` |

Also `crates/skyclimb-voice/src/phrases.rs:410` (`crate::mywords::spelled(letters)`) becomes
`skyclimb_vocab::spelled(letters)`, and `main.rs:522` (`mywords::prompt_line(..words)`) becomes
`skyclimb_vocab::prompt_line(&vocab_words(&...words))` (see 7 for a per-request line).

The correction never touches command or function words, so it is safe on partials too.

## 5. Seeding (each source optional)

```rust
use skyclimb_vocab::{seed, Found, Kind};
// Startup (line 861): user names and project folders. Pass the display name from
// crate::sys::display_name(); roots default to Projects, source\repos, Documents\GitHub, code,
// dev under the user folder and X:\Projects on C to F.
let mut found = seed::user_names(std::env::var("USERNAME").ok().as_deref(), crate::sys::display_name().as_deref());
found.extend(seed::project_names(&seed::default_project_roots()));
// Start menu shortcut names, if the app index (line 1492) is not used for apps:
found.extend(seed::app_names(&seed::start_menu_dirs()));
// Or, at the app index (line 1492): names from the launch catalogue through the shortcut filter.
let found: Vec<Found> = names.iter().filter_map(|n| seed::shortcut_app_name(n)).map(|name| Found { name, kind: Kind::App }).collect();

// Adding them (same rules for both): skips names already listed, names in words_removed,
// everyday words; caps apps at 150, projects at 80, all at 300. New entries go to the end.
let mut vw = vocab_words(&s.words);
let added = skyclimb_vocab::seed_found(&mut vw, &s.words_removed, &found);
for w in &vw[vw.len() - added..] {
    s.words.push(skyclimb_ui::settings::Word { word: w.word.clone(), sounds_like: Vec::new(), auto: true });
}
```

`seed::machine_names(display, &roots)` returns all three sources at once. The first-version call
`skyclimb_vocab::seed(&mut Vec<vocab::Word>, removed, names, apps)` also exists.

## 6. Spelling by voice

```rust
// Whole utterance: "that's spelled U D A Y S I N H", "spell it capital U D A Y ...",
// "Rahul is spelled R A H U L". Letters may be letters, letter names ("you dee ay why"), NATO
// words, "S as in Sierra", "double L", "capital U", digits.
if let Some(cmd) = skyclimb_vocab::parse_command(&text) {
    let words = vocab_words(&self.ui_set.words);
    // Keep the casing of an entry with the same letters ("Udaysinh" -> "UdaySinh").
    let written = skyclimb_vocab::spell::with_known_case(&cmd.written, &words);
    // Replace the misheard run in the last phrase (or the run the user named in cmd.target).
    let applied = skyclimb_vocab::spell::apply(&last, &written, cmd.target.as_deref());
    // applied: Option<Applied { text, heard }>; text is the corrected phrase to resend,
    // heard ("uday singh") is stored as a sounds-like form.
    // Add or merge (user entry, heard form first, auto flag cleared):
    let mut vw = words;
    skyclimb_vocab::add_word(&mut vw, &written, applied.as_ref().map(|a| a.heard.as_str()), skyclimb_vocab::Kind::Other);
    // then copy vw[0] back into self.ui_set.words (same index logic as now) and drop
    // `written` from words_removed.
}
```

In `fn spell` (lines 2538 to 2553) the run search becomes
`skyclimb_vocab::spell::apply(&last, &word, None).map(|a| a.heard.to_lowercase())`.
`apply` returns None when nothing in the phrase sounds close; then save the word without a
heard form, as now.

## 7. Model context

`skyclimb_vocab::context_line(&words, Some(&lex), request, skyclimb_vocab::CONTEXT_CHARS)`
gives one line, at most 600 characters, entries the request mentions or nearly mentions first,
then the user's names, the user's other words, auto projects, auto apps. Call it per request if
the brain lets the prompt change per turn; otherwise `prompt_line(&words)` at start, as now.

## 8. Hot words

sherpa-onnx 2.0.4 does run hot words with the NeMo TDT model: `OfflineRecognizerTransducerNeMoImpl`
has its own `InitHotwords` and the NeMo modified beam search decoder takes the context graph.
`stt.rs` already does the work (`--beam N --hotwords FILE`, `--hotwords-score`), so no code is
missing. Measured with `transcribe` on 120 synthetic clips (30 bench prompts, Windows voices
Heera and Ravi en-IN, David and Zira en-US), debug build, live RTF as CPU:

| Setting | WER as heard | after My words | live RTF | stable after speech end p50 |
|---|---|---|---|---|
| greedy (shipped) | 7.0% | 6.4% | 0.074 | 706 ms |
| beam 4, no hot words | 7.3% | 6.8% | 0.098 | 833 ms |
| beam 4, 3 user hot words, score 1.5 | 7.3% | 6.8% | 0.100 | 833 ms |
| beam 4, 207 hot words, score 1.5 | 6.3% | 5.8% | 0.126 | 964 ms |

On the 12 name clips only (UdaySinh, skyclimb): score 4 with the 3 user words got 1 of 8
UdaySinh right, score 8 got 6 of 8 but turned "repo" into "rahul" and dropped words ("search up
on" became "search udaysinh"). The default score barely moves names; a score high enough to help
also inserts list words into ordinary speech. The correction pass fixed the same clips with no
false changes on 2,000 sentences, at no extra latency.

Verdict: keep greedy decoding with the correction pass as the default. If you want hot words as
an option (say a "Bias the recogniser to my words" setting, off by default), feed them like this:

```rust
let lines = skyclimb_vocab::hotword_lines(&vocab_words(&s.words), 200);
// Either at start, through the existing options:
std::fs::write(&path, lines.join("\n"))?;  // then --beam 4 --hotwords path (--hotwords-score 1.5)
// or at runtime after the list changes, with the existing Stt::set_hotwords(&lines).
```

`hotword_lines` gives the written form and a split form for camel case and digits
("UdaySinh", "Uday Sinh"), user entries first; `stt.rs` lowercases them for Parakeet's tokens.
It costs about 30% more decoder CPU and 130 to 250 ms more before a clause is final.

## 9. Bench and transcribe

```text
skyclimb-voice bench --wav-dir DIR --stt local --fast [--vocab FILE] [--compare | --configs a,b] [--save-text]
SKYCLIMB_VOCAB=FILE skyclimb-voice transcribe --show-text DIR\*.wav
```

`bench` scores each take as recognised and after the correction pass, lists the misrecognised
words per prompt (expected -> heard), counts them by kind (names, app names, command words,
function words, endings, other) and prints a verdict. Without `--vocab` it uses the words in the
pop-up's settings. `--compare` runs: shipped (Parakeet greedy), hotwords (beam search with the
list as hot words), kroko, kroko-second (Kroko with a Parakeet second pass), pause-250,
pause-500; `--configs` also knows second, stable-150, stable-400. Drop `--fast` to get real-time
latency and CPU figures. These options ride in the forwarded options, so `main.rs` needs no
change; if you prefer flags in `bench_opts`, add `--vocab`, `--compare`, `--configs` and
`--hotwords-beam` to its `OWN` list only after moving the parsing out of `bench::take_extra`.

A run on the 120 synthetic clips (synthetic voices, not the owner's takes; 208 words seeded on
this machine plus UdaySinh and Rahul; `--fast`, debug build):

| | shipped | hotwords (beam 4) | kroko |
|---|---|---|---|
| WER as heard | 7.1% | 6.6% | 6.8% |
| WER after My words | 6.1% | 6.1% | 6.3% |
| exact match, heard / after | 94 / 99 | 98 / 100 | 92 / 94 |
| word errors fixed / made by the pass | 8 / 0 | 4 / 0 | 4 / 0 |
| name words wrong, heard / after | 20 / 12 | 18 / 14 | 20 / 16 |

The names left wrong are ones no safe pass can recover ("search up for the sing", "upison").

## 10. CLI

`skyclimb-vocab correct|key|spell|seed|context|hotwords` (see `src/main.rs`); reads files only.
