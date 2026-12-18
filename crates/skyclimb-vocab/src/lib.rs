//! "My words" for skyclimb: a personal word list (names, apps, projects) and what uses it.
//!
//! - `correct` rewrites misheard names in a recognised clause ("search up uday singh" ->
//!   "search up UdaySinh"), after recognition and before ramble and intent. Conservative: see
//!   `lexicon`.
//! - `seed` finds names on this computer (user, Start menu apps, project folders).
//! - `spell` reads "that's spelled U D A Y S I N H" and applies it.
//! - `context` gives the model a bounded line of relevant entries, and hot-word lines.
//!
//! Standard library and `serde_json` only; no network. Submodules are named by path so the
//! sources can also be compiled into another crate with `#[path]` (the voice bench does that
//! until it depends on this crate); for that reason they refer to each other with `super::`.

#[path = "context.rs"]
pub mod context;
#[path = "lexicon.rs"]
pub mod lexicon;
#[path = "phonetic.rs"]
pub mod phonetic;
#[path = "seed.rs"]
pub mod seed;
#[path = "spell.rs"]
pub mod spell;
#[path = "words.rs"]
pub mod words;

pub use context::{CONTEXT_CHARS, context_line, hotword_lines, prompt_line};
pub use lexicon::{Corrected, Edit, Fix, Lexicon, correct, is_command_word, is_common};
pub use seed::{Found, machine_names, seed, seed_found};
pub use spell::{Applied, SpellCommand, parse_command, spelled};
pub use words::{Kind, MAX_WORDS, Word, add_word, load_file, parse_entry, words_from_json};
