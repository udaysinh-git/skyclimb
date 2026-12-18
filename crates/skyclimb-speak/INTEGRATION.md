# Neural voice: integration notes

`skyclimb-speak` now has two backends behind the same `Speaker` API:

- `Backend::Windows`: the WinRT and SAPI voices, unchanged. Still the default and the fallback.
- `Backend::Neural(NeuralOptions)`: any model the sherpa-onnx 2.0.4 offline TTS API runs (Piper
  and other VITS voices, Kokoro, KittenTTS, Matcha, ZipVoice, Pocket TTS, Supertonic), chosen by a
  model folder and a voice id.

`say`, `stop`, `stop_current`, `duck`, `is_speaking`, `cache_ready` and the `Event` stream behave
as before. `Event::Started.backend` is `"neural"` for neural audio, and `"WinRT"` or `"SAPI"` when a
reply fell back to the Windows voice.

## Wiring it in

```rust
use skyclimb_speak::{Backend, NeuralOptions, Options, Speaker, WhileLoading};

let mut n = NeuralOptions::new("kokoro-int8-multi-lang-v1_0"); // installed name or a folder
n.voice = Some("af_heart".into());      // None: the manifest's default voice
n.threads = 2;                          // ONNX Runtime threads
n.idle_unload = Duration::from_secs(60);
n.while_loading = WhileLoading::Windows; // or WhileLoading::Wait
let (speaker, events) = Speaker::start(Options {
    backend: Backend::Neural(n),
    max_chars: 600, // replies stream sentence by sentence, so a larger cap than 240 is fine
    ..Options::default()
});
```

Nothing blocks the caller: the model loads on a background thread on first use (or at start
with `load_at_start = true`). Dropping every `Speaker` clone ends both threads and frees the model.

Settings worth showing in the pop-up:

| Setting | Field | Default |
|---|---|---|
| Engine | `Options.backend` | Windows |
| Voice model | `NeuralOptions.model` | none (installed name or folder) |
| Voice | `NeuralOptions.voice` | manifest default |
| Speed | `Options.rate` (0.5 to 2) | 1 |
| Volume | `Options.volume` | 1 |
| Threads | `NeuralOptions.threads` | 2 |
| Unload after idle | `NeuralOptions.idle_unload` | 60 s |
| While loading | `NeuralOptions.while_loading` | Windows voice |

List installed voices with `skyclimb_speak::neural::installed_voices(&neural::manifest::voice_root())`
or `skyclimb-speak voices` (Windows voices first, then neural voices with `"backend": "neural"`).
`Speaker::model_stats()` reports whether the model is loaded, load and unload counts, last load
time, and total synthesis and audio time.

## While the model loads

A reply that arrives before the model is ready:

1. plays from the phrase cache if it is a fixed phrase ("Done.", "Stopped.", "Okay.", "Which
   one?", "Shall I go ahead?" plus `NeuralOptions.phrases`), in the neural voice;
2. otherwise, with `WhileLoading::Windows`, is spoken by the Windows voice while the model keeps
   loading;
3. with `WhileLoading::Wait`, waits for the model. It is never dropped.

Fixed phrases are rendered after the model first loads, one at a time and only after 200 ms
without a request, so a reply never waits for more than one phrase. They are kept in memory (1 MB
cap) and as WAV files under `%LOCALAPPDATA%\skyclimb\voice\tts\cache`, keyed by manifest, voice,
rate and shaping version, so the next run has them before any model load.

## Installing voices

```
skyclimb-speak install-voice --from DIR
```

`DIR` holds the model files and a `model.json`. The command checks every file's size and SHA-256,
copies the folder to `%LOCALAPPDATA%\skyclimb\voice\tts\<name>`, moves large ONNX weights into
`.weights` files (mapped from disk instead of copied into private memory, as skyclimb-voice does
for recognition), re-hashes, and swaps the folder in only after the copy verifies. Model data is
untrusted: manifest paths must be relative and stay inside the folder.

`skyclimb-speak stamp-voice DIR` fills in sizes and hashes for a hand-written manifest:

```json
{
  "name": "kokoro-int8-multi-lang-v1_0",
  "engine": "kokoro",
  "sample_rate": 24000,
  "licence": "Apache-2.0",
  "roles": { "model": "model.int8.onnx", "voices": "voices.bin", "tokens": "tokens.txt", "lexicon": "lexicon-us-en.txt" },
  "files": [],
  "voices": [ { "id": "af_heart", "sid": 3, "gender": "female", "accent": "en-US" } ],
  "default_voice": "af_heart"
}
```

`engine` is one of `vits`, `matcha`, `kokoro`, `kitten`, `zipvoice`, `pocket`, `supertonic`.
`roles` uses the sherpa-onnx config field names. Pocket voices name a `reference` WAV instead of a
speaker number. Optional `tuning` carries per-model generation settings, for example
`{"num_steps": 5, "extra": {"lang": "en"}}` for Supertonic.

## Lexicon front end

sherpa-onnx 2.x dropped espeak-ng, so English Piper, Kitten, Kokoro and Matcha voices read text
through a word lexicon. sherpa-onnx keeps the 168k-word lexicon as a hash map (about 55 MB private)
and silently skips words it does not know. For these engines this crate does the lookup itself
(`neural/g2p.rs`): one sorted buffer of about 9 MB, phoneme codepoints passed to the model, and
unknown words pronounced from known parts ("skyclimb" as "sky climb"), a short list of words the
generated lexicon lacks ("or", "her"), or spelled letters. Piper output is sample-identical to
sherpa-onnx's own lexicon path for the same text. Set `"tuning": {"sherpa_lexicon": true}` in a
manifest to use sherpa-onnx's lookup instead. Kitten v0.8 picks its style by token count and the
codepoint path adds one token, so its pace can differ slightly from the text path.

## Text shaping and marks for the reply writer

Replies are cleaned by the existing hygiene filter, then normalised (numbers, times, dates, money,
units, "Dr.", file names such as "report.pdf", codes such as "B-12", acronyms) and cut into
chunks at sentences, colons, semicolons, ellipses and dashes. A long first sentence is also cut at
its first comma so audio starts sooner. Pauses: 150 ms comma split, 230 ms colon or semicolon,
240 ms dash, 300 ms full stop, 380 ms question, 520 ms ellipsis. Pace varies by up to 3 percent
between sentences. The speaker adds no fillers.

Marks the reply writer may use (neural backend only):

- `[pause]` (450 ms), `[pause 700ms]`, `[pause 1.5s]` (capped at 3 s)
- `[slow]` ... `[/slow]`: 0.85 times the pace
- `*word*` or `**a few words**`: a short beat before, 0.9 times the pace

The Windows backend would read the brackets as words, so pass replies through
`skyclimb_speak::shape::plain(text)` while it is active.

The hygiene filter is shared and unchanged: a run of six or more digits (including an ISO date
such as 2026-12-18) makes the whole reply silent on both backends. Write dates in words or as
"18/12" in replies.

## Measured

Windows 11, 10 cores, 2 threads, silent device path, release build. Every run happened while
other agents kept the CPU at 100 percent, so times are about 2 to 3 times slower than on an idle
machine (the research agent measured Piper int8 at RTF 0.24 idle; here 0.55).

First audio is from `say` to the `Started` event: "short" is a 55-character sentence, "long" a
four-sentence reply (only its first chunk counts). Memory is the whole process, private / working
set, in MB.

| Model (installed MB) | Load s | Cold first audio s | Warm first audio ms (short / long) | RTF | After load | Peak speaking |
|---|---|---|---|---|---|---|
| Matcha LJSpeech + Vocos (134) | 4.3 | 5.1 | 295 / 433 | 0.09 | 48 / 176 | 93 / 182 |
| Supertonic 2 int8 (96) | 1.4 | 2.3 | 482 / 664 | 0.14 | 47 / 146 | 75 / 173 |
| Piper en_GB cori medium fp32 (70) | 2.9 | 3.8 | 403 / 529 | 0.15 | 49 / 126 | 111 / 187 |
| Piper en_US lessac medium int8 (25) | 4.3 | 7.0 | 1918 / 2601 | 0.55 | 49 / 81 | 104 / 131 |
| Kitten nano 0.8 int8 (34) | 1.6 | 6.4 | 3264 / 4391 | 0.81 | 92 / 111 | 140 / 159 |
| Pocket TTS int8 (201) | 4.7 | 9.9 | 3634 / 3889 | 1.17 | 215 / 387 | 235 / 408 |
| Kokoro v1.0 int8 (148) | 2.0 | 11.8 | 5802 / 9307 | 2.38 | 130 / 215 | 193 / 283 |

A cached phrase starts in under 0.5 ms for every model. Working set includes the weights mapped
from disk, which Windows can drop under pressure; private bytes are what the voice really costs.
The peak while speaking is the model's activations for one chunk, so it grows with sentence
length (VITS: about 55 MB for a 3.5 s sentence). int8 VITS is slower than fp32 here because weight
pre-packing is off for memory; prefer the fp32 Piper voices. Kokoro and Pocket run slower than
real time on this CPU under load, so long replies have gaps between sentences.

Process before the speaker: 8 MB working set, 2 MB private. Stop: under 1 ms from `stop()` to the
`Stopped` event (the neural worker runs at above-normal priority). After an idle unload about 20 MB
private stays (ONNX Runtime globals and heap).

## Build and size

`sherpa-onnx = "=2.0.4"` with the `static` feature, the same as skyclimb-voice, so both link one
ONNX Runtime. `build.rs` drops `libcmt.lib` (LNK4098) as skyclimb-voice and skyclimb-wake do. The
release binary grows from 0.48 MB to 19.7 MB.

## Not built

- No GGUF or LLM-style voice backend. sherpa-onnx 2.0.4 cannot run those models; one would need its
  own runtime (llama.cpp or similar), a codec decoder, and a streaming token loop, behind the same
  internal `Tts` trait (`neural/engine.rs`).
- No SSML. Marks above are the whole markup.
