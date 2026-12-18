# skyclimb-ramble integration

People ramble at a voice assistant: they hesitate, restart, repeat words, correct themselves
("left, no wait, right") and wrap a two-word command in filler. This crate reads every partial
transcript before `skyclimb-intent` sees it and returns:

- the cleaned words, with fillers dropped and self-corrections applied;
- `settled`: false while the speaker is inside a correction, hesitating, withdrew the request
  or used a correction marker the rules could not resolve;
- `command`: the instant command a free phrasing means, written in the grammar's own words
  and parsed by `skyclimb_intent::parse`, so the grammar still decides intent, slots and
  safety class;
- `grammar_text`: the text to feed `parse_stream` in place of the raw hypothesis;
- `hints`: request kind, target, end of intent and the preparation that is safe to start;
- at the end, `Condensed`: a short instruction for the model built only from the speaker's
  own words, with references tied to context slots.

It never acts, never changes a safety class and never touches a window. No model, no network,
no unsafe code in the library. Rules only (see "Why rules" below).

## API

```rust
use skyclimb_ramble::{Rambler, Update, Final};

let mut ramble = Rambler::default();             // one per utterance stream
let u: Update = ramble.feed(partial, now_ms, &ctx);   // every replacement hypothesis
let f: Final  = ramble.finish(final_text, now_ms, &ctx); // clause end; also resets
ramble.reset();                                   // when an utterance is dropped
```

`Update` fields: `cleaned` (text, repairs, open_repair, hesitating, closed, cancelled,
uncertain), `settled`, `command` (intent, safety, canonical, via, remainder, confidence),
`grammar_text`, `hints` (kind, target, end_of_intent, prefetch), `command_since_ms`.
`Final` adds `condensed` (instruction, original, refs, kept_original, repaired, `prompt()`).

`ctx` is the same `skyclimb_intent::Context` the pop-up already builds. Its `apps` and
`titles` also count as app names for repairs and targets.

## Pop-up changes (crates/skyclimb-voice/src/commands.rs and app.rs)

Add `ramble: skyclimb_ramble::Rambler` and `last: Option<skyclimb_ramble::Final>` to
`Commands`. Keep the raw text for logging and for `phrases::mode`.

1. `Commands::partial(text, at)`: unless `self.stream.dictating()`, call
   `let u = self.ramble.feed(text, ms(self.origin, at), &self.ctx)` and use `u.grammar_text`
   everywhere `text` is used today (`self.text`, `parse_stream`, `parse`). While dictating,
   pass the raw text unchanged: dictation payloads are the speaker's words.
2. `Commands::silence`: no change. It resubmits `self.text`, which is now the grammar text.
   A canonical text such as "snap this window to the right" stays identical while the speaker
   trails off with "please" or "thanks", so the existing stability timer keeps running.
3. `Commands::clause_end(text, ...)`: unless dictating, `let f = self.ramble.finish(text, ...)`
   and pass `f.update.grammar_text` to `parse_stream`, `session.settle` and `decide`. Store
   `f` in `self.last`.
4. `Decision::Model` and `Decision::Handoff`: send `self.last.condensed.prompt()` in place of
   the raw clause. `prompt()` is the instruction, compact reference slots such as
   `[this=focused, here=pointer]`, and the words as heard when a repair changed them. Bind
   `focused`, `pointer` and `selection` to the snapshot the engine already reads.
5. Busy stop is unaffected: ramble never rewrites a leading "stop", and the plain grammar on
   the raw words is always tried first.
6. `Commands::line` (typed input) may stay as is.
7. Reset `self.ramble` wherever `self.stream.reset()` is called.

### Acting on `settled` and `command`

- Act only through `parse_stream` on `grammar_text`. When `settled` is false, `grammar_text`
  is the raw hypothesis, which the grammar does not accept, so it keeps holding.
- `command` is a reading, not permission. Do not dispatch it directly.
- Consequential and Launch intents still go through the engine's approval policy exactly as
  now; ramble does not change `Intent::safety()`.
- Speculation stays limited to what `Intent::can_speculate()` allows, with the existing
  automatic revert. A correction that starts after the gate opened ("left ... no wait, right")
  reverts the early layout like today.

### End of intent

`hints.end_of_intent` is true when the request is complete and the speaker is only closing it
("please", "thanks", "that's it", "na", "yaar"). For a reversible layout command the pop-up
may then call `parse_stream(..., silence_ms = stream.stability.cautious_release_ms, false)`
once `command_since_ms` is at least `fast_release_ms` old, instead of waiting for real
silence. Never use it for Close, Launch, keys, hints or edits: those wait for the clause end
as now. In replays this moves layout actions with trailing words from about 320 to 400 ms
after the end of speech to about the end of speech.

### Safe to start on a prediction (`hints.prefetch`)

- `Snapshot(target)`: read the accessibility snapshot of the named or focused window, or of
  the element under the pointer. Read only.
- Resolve an app name to its windows, prewarm `skyclimb_winops::list_apps()`.
- `WarmModel`: keep the model session and its cached prompt prefix warm. No user words, no
  turn, no tool call.
- `PointerAttention`: draw attention feedback at the pointer in the overlay.
- Compute (not apply) the geometry of a layout command.

### Never on a prediction

Focusing or activating any window, launching, closing, keystrokes or typing, clicks, hover
events (they open menus), scrolling, sending a partial as a model turn, starting any tool
call, changing settings or modes, speaking a reply, and any layout beyond the intent crate's
own speculation.

## Requests to the skyclimb-intent owner (not edits)

1. Export the app list and the normalizer (for example `pub fn known_apps()` and
   `pub fn normalize()`), so ramble stops keeping its own copy of app names in sync.
2. An explicit end-of-intent input to `parse_stream` (or a `Stability` override per call), so
   the pop-up does not have to pass a synthetic silence for "put it on the left, thanks".
3. Dictation: "type hello world in notepad" parses as InsertText("hello world in notepad"),
   and "type, uh, see you at five" keeps "uh" in the payload. Consider dropping hesitation
   fillers from the payload and handing "type X in <app>" to the model. These are the only
   wrong actions left in the replays, and they are identical with and without ramble.
4. `Context` could derive `Clone`, so a caller can snapshot it per utterance.
5. The earlier evaluation sets count self-corrections ("put this on the left no wait the
   right", "close chrome i mean notepad") as negatives. With ramble in front these resolve to
   the corrected command; consider moving them to the positives.
6. The grammar refuses bare common words ("close edge", "close word"); ramble keeps that by
   preserving the speaker's form, so any change there carries over.

## Measurements

Reproduce with `cargo build --release -p skyclimb-ramble` and
`target\release\skyclimb-ramble.exe eval | stream-eval | bench`. Corpus: 354 utterances,
`corpus/tuned.tsv` (234, generated by `corpus/gen.py` from templates, tuned on) and
`corpus/heldout.tsv` (120, written by hand in `corpus/heldout.src` from other templates,
fillers, markers and verbs, plus real recogniser transcripts from `E:\tmp\skyclimb-stt`).

| | tuned | held out |
|---|---|---|
| cleaned text exact | 234/234 | 118/120 first run, 120/120 after two general fixes |
| instant recall, plain grammar | 29/144 (20%) | 19/66 (29%) |
| instant recall, ramble | 144/144 | 56/66 (85%) first run, 57/66 (86%) after fixes |
| wrong slot, ramble | 0 | 0 |
| false positives, plain / ramble | 1/90 / 1/90 | 1/54 / 1/54 (same grammar dictation parse) |
| kind / target | 100% / 100% | 98% / 97% |

After the first held-out run four general bugs were fixed ("done" treated as a closer,
missing number words, "for now" split by the frame stripper, "do not" read as a question).
Held-out misses from phrasings the rules do not know ("yank", "nudge", "quit out of",
"would you mind closing", "maybe", "i want spotify on the right", "both of these", "back up
to the top") were left in place.

Earlier sets (natural phrasing, read only): positives unchanged (197/198, 168/175), zero
ramble-only wrong actions; 13 of their negatives are self-corrections that ramble now
resolves to the corrected command.

Streaming replays (synthetic word timing, partial words, pauses at commas and hesitations):
no wrong action is left applied that the plain grammar would not also leave (1 tuned, 2 held
out, all the grammar's own `type ...` dictation). Wrong early layout actions, all reverted:
11 tuned and 6 held out, identical to the plain grammar. With trailing words after the
command the reading is final 498 ms (tuned) and 259 ms (held out) before the end of speech
(median), and layout actions land about at the end of speech. On the slow path the request
kind is known about 1.6 to 1.9 s before the end of speech and the target 0.5 to 0.8 s before
(median). The condensed instruction for rambling handoffs is 65% (tuned) and 73% (held out) of
the raw length; with the reference slots and, after a repair, the words as heard, the whole
prompt is 96% and 106%.

Cost: about 28 us per partial at the median, about 100 us at p99, on this machine; rare
outliers of 6 to 26 ms land on different inputs each run (scheduling). About 124 KB extra
heap at peak; all tables are static.

## Why rules

Option B was measured too: model2vec static embeddings (minishlab potion-base-2M and 8M, int8,
no runtime needed) with nearest-exemplar matching over the tuned utterances, rule slot
filling and the grammar as validator. On held-out data at its strictest setting (cosine 0.95)
it found 26/66 with 1 wrong slot and 1 false positive; at looser settings 46/66 with 12 wrong
slots and 13 false positives. The rules find 57/66 with none. The 2M model holds about 4.3 MB
and costs about 39 us per partial, so it fits the limits, but it loses on precision, which is
the constraint that matters. `embed.rs` stays for measurement (`eval --embed DIR`,
`tune-embed --embed DIR`, `bench --embed DIR`). Nothing is fetched at run time; if a later
version ships it, the launcher would fetch `model.safetensors` and `tokenizer.json` of
`minishlab/potion-base-2M` at a pinned revision and check the hashes in
`E:\tmp\skyclimb-ramble\models\MANIFEST.txt`.

ONNX Runtime models (MiniLM, bge, gte) were not tried: the product links ONNX Runtime
statically inside sherpa-onnx without a general session API, so they would need a second
runtime, beyond the memory budget.
