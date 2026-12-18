# Wiring skyclimb-wake into skyclimb-voice

`skyclimb-wake` is the small keyword spotter for the Asleep state (spec sections 6 and 6.1).
While Asleep the microphone stays open, the recogniser can be unloaded, and only this spotter
looks at the audio. Nothing is transcribed, stored or sent. A detection only moves the pop-up
to Listening; it never acts on its own.

## Model

`sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01` from the official sherpa-onnx
`kws-models` release on GitHub: a streaming Zipformer transducer, 3.3 M parameters, English,
BPE 500, Apache-2.0. It is the only English keyword-spotting model in that release (the other
English one is the same model with a "mobile" export; the 2025 zh-en model is twice the size).

- Download: one 17.6 MB `.tar.bz2`, SHA-256 pinned in `model::GIGASPEECH_3M`.
- Kept: 5.5 MB (int8 encoder 4.8 MB, decoder 0.28 MB, joiner 0.16 MB, `tokens.txt`, and
  `bpe.model` for turning phrases into model tokens). Each kept file is SHA-256 pinned too.
- Folder: `%LOCALAPPDATA%\skyclimb\voice\models\kws-gigaspeech-3.3m-2024-01-01`
  (`GIGASPEECH_3M.dir()`), next to the recogniser models.
- The archive is treated as untrusted: entries are matched by exact name, nothing else is
  written, and nothing from it is executed.

Install it the way the recogniser is installed, after the user agrees to the size:
`GIGASPEECH_3M.download(&dir, assume_yes)` (asks on stdin unless `assume_yes`) or
`GIGASPEECH_3M.install_from(&archive, &dir)` (no network). `GIGASPEECH_3M.is_installed(&dir)`
checks sizes. From the command line: `skyclimb-wake download-model [--dir DIR] [--yes]`.

## Dependency

```toml
skyclimb-wake = { path = "../skyclimb-wake" }
```

Both crates pin `sherpa-onnx = "=2.0.4"` with the `static` feature, so Cargo links one copy of
sherpa-onnx and ONNX Runtime into the pop-up. The spotter adds no native code.

## API

```rust
use skyclimb_wake::{Config, Detection, Phrase, Spotter, model::GIGASPEECH_3M};

let cfg = Config::default()                 // "okay sky", threshold 0.15, gate on, lean ORT
    .with_phrases(["okay sky"])             // or Phrase { text, threshold, boost }
    .with_sensitivity(0.5);                 // slider 0 strict .. 1 eager; 0.5 = 0.15
let mut s = Spotter::new(&GIGASPEECH_3M.dir(), cfg)?;   // loads the model
s.reset();                                  // clock back to 0, forget audio
let hit: Option<Detection> = s.accept(&samples_f32_16k_mono);   // or accept_i16
let more = s.poll();                        // a second detection from the same chunk, rare
drop(s);                                    // unloads the model and its ONNX sessions
Spotter::check_phrase(&dir, "hey sky")?;    // validate a typed phrase, no model load
```

`Detection { phrase, t_ms, start_ms, score }`:

- `t_ms`: audio time when it fired, in ms since `new` or the last `reset`.
- `start_ms`: where to cut the ring buffer for the recogniser, on the same clock. It is the
  phrase start from the model's token times minus 250 ms, and never later than 1.5 s before
  `t_ms`. For 80% of test detections it fell between 0.7 s before and 0.02 s after the true
  phrase start, which keeps the command whole. The phrase itself will then be in the
  transcript; strip it there.
- `score`: the threshold of the phrase that fired. sherpa-onnx does not expose the keyword
  probability, so there is no per-detection confidence.

Other knobs on `Config`: `gate` (None feeds every sample; keep it on, see below),
`max_active_paths` (16), `trailing_blanks` (1), `boost` (1.0), `pause_before_ms` (0, off),
`lean` (true), `threads` (1).

## Where the calls go

The capture thread already resamples to 16 kHz mono f32 and sends `Ev::Audio(samples, at)`.
Call the spotter from the thread that handles `Ev::Audio` (`App::on_audio`), not from the cpal
callback. A call costs microseconds while the gate is shut and at most one model step (about
10 ms) per 320 ms of speech.

State changes (spec section 6), with the wake phrase setting on:

1. Listening to Asleep (`App::sleep(Listen::Asleep)`)
   - Keep the microphone open instead of `close_input()` closing it. Today Asleep closes it
     because there is no spotter.
   - Create the spotter if there is none: `Spotter::new` takes 0.6 to 1.4 s of CPU, so do it on
     a worker thread and hand the spotter back through the event channel. Audio that arrives
     before it is ready can simply be dropped, or kept in the ring buffer and fed once.
   - Call `spotter.reset()` and note the ring buffer's total sample count at that moment
     (`asleep_origin`). The spotter's clock starts there.
   - Unload the recogniser as `maybe_unload` already does (`unload_after`), or right away.
2. While Asleep, for every `Ev::Audio` chunk:
   - push it into the 3 s ring buffer (spec: "Audio from the start of the wake phrase is kept in
     a 3 s ring buffer"), then
   - `if let Some(d) = spotter.accept(&samples) { wake_from(d) }`.
3. Detection (`wake_from`)
   - Switch to Listening with the rising cue, start `reload_backend()` if the recogniser was
     unloaded (audio queues meanwhile, as today).
   - Hand the recogniser the ring audio from sample `asleep_origin + d.start_ms * 16` onward,
     then live audio. "Okay sky, open Excel" in one breath then works.
   - Drop the spotter once the recogniser is loaded (it frees about 21 MB), then call
     `trim_ws()`. Keeping it loaded through short Listening spells is also fine: loading and
     dropping it 20 times showed no growth.
4. Mic off: drop the spotter. Nothing is captured.
5. Wake phrase setting turned off: drop the spotter; Asleep closes the microphone as today.

Settings:

- Phrase: offer "okay sky" (default), "sky wake up", "hey sky". A typed phrase is accepted if
  `Spotter::check_phrase` returns Ok (English letters only, numbers as words). The spec rule of
  two or more words and at least three syllables stands; the measurements below back it.
- Sensitivity slider: `Config::with_sensitivity(x)`, 0.5 is the default threshold 0.15; the
  ends are 0.35 (strict) and 0.08 (eager).
- Use one phrase at a time. With several, the first to complete wins and the stream resets, so
  "sky" in the list would always fire before "sky wake up".

## Memory hand-off

Measured with `skyclimb-wake bench` in a process that had loaded nothing else:

| | working set | private |
|---|---|---|
| spotter loaded, idle | +45 MB | +37 MB |
| while decoding speech | +47 to +50 MB | +38 to +39 MB |
| after drop | +22 to +25 MB | +15 to +18 MB |
| a later load on top of that | +22 MB | +21 MB |

Most of this is ONNX Runtime session state, not the 5 MB of weights: the same model loaded as a
plain sherpa-onnx recogniser costs the same. What stays after the first drop is runtime state
and heap that the pop-up already has once the recogniser has been loaded, so inside the pop-up
the spotter should cost about +21 MB private while loaded. That is the number to compare with
the recogniser it replaces (Kroko is about 66 MB private while listening by skyclimb-voice's
own notes, Parakeet more).

During the hand-off both are loaded for the recogniser's load time; drop the spotter after the
recogniser is ready, not before, so a second "okay sky" during the load is not lost (or ignore
it; both are acceptable).

The lean ONNX Runtime settings (no CPU arena, no memory patterns, no pre-packing, written to
`ort-lean.cfg` in the model folder and passed as `cpu:<file>`, the mechanism skyclimb-voice
uses) save about 10 MB of working set here. Graph optimisation level made no difference.
Moving the weights to an external file (`onnx_ext.rs` in skyclimb-voice) could save at most the
4.8 MB encoder copy; it was not tried.

## CPU

`bench --realtime`, 20 ms chunks fed on the clock, one thread:

| input (60 s) | gate open | CPU, % of one core |
|---|---|---|
| quiet room (-70 dBFS) | 0% | 0.13 |
| digital silence | 0% | 0.10 |
| laptop fan, -40 dBFS | 0% | 0.13 |
| pink noise, -35 dBFS | 0% | 0.10 |
| keyboard clicks | 98% | 2.7 |
| background voices, -30 dBFS | 99% | 2.6 |
| speech | 98% | 2.4 |

The energy gate does the saving: it works on pre-emphasised 10 ms frames with an adaptive
floor, so steady fans and hum do not open it, and feeds the model a 300 ms pre-roll plus an
800 ms hangover. It also improves accuracy: without it, the model saw long stretches of
near-silence and missed 18% of clean "hey sky" clips instead of 4%. After 5 s of closed gate
the model stream is recreated, which keeps its buffers from growing.

## Accuracy

Detection delay (detection time minus end of phrase): median 340 to 440 ms, 90th percentile
500 to 560 ms, depending on the phrase.

Test set, all synthetic (see "Limits"): 280 positive clips per phrase (7 Windows voices, 4
speaking rates, 2 wordings, 5 conditions: quiet, laptop fan at 20 dB SNR, five background
voices at 15 dB, a room with reverb at 2 to 8 dB direct-to-reverberant ratio plus fan at 25 dB,
and pink noise at 10 dB), each followed by a short command as in real use. Negatives: 2.14 h of
synthetic speech (7 voices reading varied English prose, a quarter with fan noise, a quarter
in a reverberant room), 0.13 h of real accented speech (Common Voice and other recorded
clips from the speech-to-text tests, read only), and 0.23 h of near misses written to sound like the phrases ("this guy", "ski", "risky",
"hey Scott", "okay, so I", "hey Siri, hey Kai").

At the recommended settings (16 paths, gate on):

| phrase | threshold | false rejects | false accepts per hour, ordinary speech (2.27 h) | near misses (0.23 h) |
|---|---|---|---|---|
| okay sky | 0.10 | 2.1% | 0 | 0 |
| okay sky | **0.15** | **5.4%** | **0** | **0** |
| okay sky | 0.20 | 8.2% | 0 | 0 |
| sky wake up | 0.15 | 3.6% | 0 | 0 |
| hey sky | 0.15 | 6.1% | 0 | 17.6 (4 hits) |
| sky | 0.15 | 12.9% | 7.5 | 361 |
| sky, pause before 400 ms | 0.15 | 20.4% | 6.6 | 110 |

Zero false accepts in 2.27 h means the true rate is below about 1.3 per hour (95% bound), not
that it is zero.

False rejects for "okay sky" at 0.15 by condition: quiet 1.8%, fan 3.6%, background voices
7.1%, room 7.1%, pink noise 7.1%.

What moved the numbers, in order: 16 active paths instead of sherpa-onnx's 4 (about half the
misses), the gate's pre-emphasis and warm-up (noisy rooms), the threshold. Raising the keyword
boost made it worse. Trailing blanks 2 only added delay.

## Recommendation

- Phrase: "okay sky", threshold 0.15. "sky wake up" is as good (3.6% missed, no false wakes)
  but longer to say. "hey sky" misses a little more and fires on "hey"-plus-something near
  misses.
- "Sky" alone should not wake. It fired 7.5 times an hour on ordinary speech and constantly on
  near misses, and a pause-before rule does not fix that. If the product keeps "Sky, open
  Excel" as a form, treat it as "okay sky" said fast; it is not tested here.

## Limits

- Every positive clip is synthetic (Windows voices). Synthetic speech is cleaner and more
  regular than people, so these false reject rates are better than real use will be.
- The owner's own voice and accent are untested. Before shipping, the owner should try the
  phrase a few dozen times in their room and move the sensitivity slider if it misses.
- Real negative speech here is only 8 minutes; most negatives are synthetic too, and they do
  not include TV, music or video calls, which are where false wakes usually come from.

## Reproducing

From the repository root, with the model installed in `DIR`:

```
python -I crates/skyclimb-wake/tools/mkset.py jobs OUT
pwsh -NoProfile -File crates/skyclimb-wake/tools/synth.ps1 OUT/jobs/pos.tsv   (and neg0..neg6)
python -I crates/skyclimb-wake/tools/mkset.py mix OUT --real <real speech folder>...
skyclimb-wake eval --model DIR --thresholds 0.1,0.15,0.2 --jobs 12 OUT/set
skyclimb-wake bench --model DIR --realtime --cycles 3 silence:60 OUT/noise/speech.wav ...
```

`synth.ps1` must run under PowerShell 7 (`pwsh`): Windows PowerShell 5 lists only the two
desktop voices. Nothing is recorded or played; voices are written straight to WAV files.

`SKYCLIMB_WAKE_DEBUG=1` prints sherpa-onnx's model log and each raw keyword result.

## Build note

The static sherpa-onnx library makes a 1.1 GB rlib, and every test or binary link copies it,
so a link needs that much free disk next to the target folder.
