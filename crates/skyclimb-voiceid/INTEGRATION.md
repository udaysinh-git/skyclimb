# skyclimb-voiceid: integration notes

Local speaker verification. Given a segment of 16 kHz mono audio, it answers Accept (the
enrolled owner), Reject (someone else) or Unsure, with a score. It runs on the CPU in the
pop-up's process through the same sherpa-onnx 2.0.4 static build as skyclimb-voice, so ONNX
Runtime is shared. It never opens the microphone, never plays sound and never stores audio.

What it does not do:

- Replay is out of scope. A recording of the owner's voice (a voicemail, a video of them, a
  call with them) scores like the owner and is accepted.
- The owner's own voice and microphone are untested. Every number below comes from public
  recordings, synthetic voices and simulated noise and rooms (see "How it was measured").

## Wiring it behind `speaker_trusted`

The seam today is in `crates/skyclimb-voice/src/app.rs`:

```rust
fn speaker_trusted(_segment: Option<u64>) -> Option<bool> { None }
```

`App::trusted()` already requires "Recognise my voice" (`ui_set.recognise_voice`) and
`Some(true)`. The verifier needs the samples of the segment, not only its id, so the
integration has five parts.

1. Dependency, in `crates/skyclimb-voice/Cargo.toml`:

   ```toml
   skyclimb-voiceid = { path = "../skyclimb-voiceid" }
   ```

2. Keep the audio of recent clauses. The `Listener` (listen.rs) counts samples in `fed`. Keep
   a ring of the last 10 s of the 16 kHz samples it is fed, note the sample index where the
   VAD saw speech start for the open segment, and when a `Heard::Clause` is cut, copy
   `[speech start - 100 ms, cut]` out of the ring together with its start time in ms on the
   same clock (`start_sample * 1000 / 16000`). Leading and trailing quiet are trimmed inside
   the crate, so the cut does not need to be exact. Expose it per segment id, for example
   `fn segment_audio(&self, id: u64) -> Option<(u64, Vec<f32>)>` on the backend, next to
   `segment()`. Backends that have no local audio (the cloud backend) return None, and voice
   ID then answers None.

3. Hold one verifier in `App`, created when "Recognise my voice" is on and a profile exists:

   ```rust
   use skyclimb_voiceid::{Ctx, Decision, Verifier};

   // In App: voiceid: Option<Verifier>
   self.voiceid = Verifier::open_default().ok(); // Err: not enrolled or model missing
   ```

   For every clause that is the user's speech (not skyclimb's own spoken replies), call
   `v.hear(start_ms, &samples)`. Call `v.reset()` when a turn ends and when going Asleep.

4. Replace the stub. It becomes a method so it can reach the verifier and the media meter:

   ```rust
   fn speaker_trusted(&mut self, segment: Option<u64>) -> Option<bool> {
       let v = self.voiceid.as_mut()?;
       let (start_ms, samples) = self.backend.as_ref()?.segment_audio(segment?)?;
       let ctx = Ctx { other_audio: self.other.playing() };
       match v.verify_segment(start_ms, &samples, ctx).decision {
           Decision::Accept => Some(true),
           Decision::Reject => Some(false),
           Decision::Unsure => None,
       }
   }
   ```

   `self.other.playing()` is the existing peak-meter check (media.rs) that "Careful while
   audio plays" uses; it selects the stricter threshold. Log the decision and score if useful,
   never the samples.

5. Load and unload:

   - `v.preload()` when an approval card or resume challenge appears. Loading takes 0.4 to
     0.7 s, which the question being said covers. Without it the first decision pays for it.
   - `v.unload_if_idle()` from the pop-up's existing timer (every few seconds is plenty);
     `v.idle` defaults to 60 s. `v.unload()` when going Asleep or when the setting is turned
     off. After unloading, memory returns to where it was (see Memory).
   - Run `verify_segment` off the UI thread or accept the cost: about 20 ms for a 1 s
     segment, up to about 150 ms when context is used (three embeddings).

What each answer must do:

- `Some(true)`: a spoken yes or resume counts without its code.
- `None` and `Some(false)`: exactly today's behaviour, the code is still needed. Never treat
  `Some(false)` as a "no": the owner's voice in a noisy room can be rejected (rarely, see the
  tables). The card may say "Didn't recognise your voice; say the code" for `Some(false)`.

## Enrolment flow for the settings window

The settings window records; this crate only checks and stores. Recording uses the pop-up's
capture path (audio.rs, 16 kHz) with the microphone the user talks to skyclimb with.

1. Turning on "Recognise my voice" with no profile starts enrolment. Say plainly what is kept
   (a few numbers that describe the voice, not audio), where, and that a recording of the
   owner's voice can pass.
2. If the model is missing, ask before downloading 28.3 MB from github.com, then run
   `skyclimb_voiceid::model::DEFAULT.download(&DEFAULT.dir(), true)` on a worker thread.
3. Create `Enroller::new(Embedder::load(&dir, LoadOpts::default())?, model::DEFAULT,
   EnrolConfig::default())`.
4. Show the phrases from `enroll::PHRASES` one at a time (5 are needed; there are 6 so one can
   be skipped). Record each from the start of speech until 0.8 s of quiet or 8 s, then call
   `enroller.add(&audio)`. On `Err(problem)`, show `problem.to_string()` (a full sentence such
   as "Too much background noise ...") and record the same phrase again. Show "3 of 5".
5. After 5, call `enroller.finish()`. `Problem::Inconsistent { index }` names a phrase that
   does not sound like the others: `enroller.remove(index)` and record it again.
   `NotEnoughSpeech` asks for one more phrase.
6. `profile.save(&skyclimb_voiceid::profile::default_path())`. It returns `Acl::UserOnly` or
   `Acl::Inherited` (the save worked but the permissions could not be narrowed).
7. Offer a check: "Say yes, then say yes go ahead." Show the decision of each. A bare "yes"
   comes back Unsure; say that this is expected and that the code still works.
8. "Forget my voice": `Profile::delete(&default_path())`, turn the setting off, drop the
   verifier.

Guidance to show: a quiet room, the microphone used with skyclimb, a normal voice at the usual
distance. Enrol again after changing microphone or when most answers come back Unsure.

Checks applied to each phrase (`EnrolConfig::default()`): at least 1.5 s of speech, speech
louder than -42 dBFS, no more than 0.1% of samples clipped, speech at least 15 dB over the
background (when there is at least 0.3 s of quiet to measure it), and from the third phrase on
a score of at least 0.45 against the mean of the earlier ones. `finish` needs 5 phrases and
10 s of speech in total. Recommended: 5 phrases of 2 to 4 s each. Five did better than three
in the measurements (owner accepted at 1 s in quiet: 49% against 44%; at 2 s in babble: 79%
against 74%).

## Where the profile is stored

`%LOCALAPPDATA%\skyclimb\voice\voiceid\profile.json`. JSON with the format version, the model
id, version and SHA-256, the embedding size, one 192-number embedding per enrolment phrase,
the speech length of each phrase and the creation time. No audio. The folder and the file get
a protected ACL granting the current user alone full control (inherited entries for SYSTEM and
Administrators are removed; an administrator can still take ownership). A profile made with
another model or model version is refused (`Verifier::new` returns an error) and the owner
must enrol again.

The model lives with the other models: `%LOCALAPPDATA%\skyclimb\voice\models\
3dspeaker-campplus-zh-en-advanced\` (`model.onnx` with its weights moved to `model.weights`
so they are mapped rather than copied, and a small ONNX Runtime config next to them). The
download is pinned by size and SHA-256 to the official sherpa-onnx release
`speaker-recongition-models` (the tag is spelled that way).

## Decision policy (`Policy::default()`)

| Setting | Value | Why |
|---|---|---|
| Accept | score >= 0.60 | No accepts in 76,000 impostor trials of 1 to 4 s; 0.003 to 0.04% with a shared microphone |
| Accept while other audio plays | score >= 0.65 | The video case; 1 accept in 19,338 trials at 4 s with a shared microphone, none at 1 or 2 s |
| Reject | score < 0.25 | Owner rejected 0 to 3% of the time; Reject and Unsure both fall back to the code |
| Not scored | under 0.4 s of speech | Unsure |
| No decision of its own | under 0.7 s of speech | Unsure; the score only counts with context |
| Context gap | 0.5 s | Earlier speech must end within 0.5 s of the segment (and of each other) |
| Context length | up to 4 s | |
| Context floor | segment score >= 0.55 | Lowest floor with no other-voice accepts under a shared microphone |

Context: a short segment that is Unsure alone becomes Accept only when the owner's own speech
ended at most 0.5 s before it, that speech alone is accepted, the segment itself scores at
least 0.55, and the two together reach the accept threshold. It never overrides a Reject.
In the approval flow the question is spoken between the command and the answer, so the answer
is almost never within 0.5 s of the command and context will rarely apply there; it helps
when a short confirmation is said in one breath with a command.

## What stays Unsure

- Any segment with less than 0.7 s of speech, such as a bare "yes" or "do it", unless context
  applies. These go to the code.
- About half of the owner's 1 s answers in quiet and most of them in noise or while other
  audio plays (tables below). "Yes, go ahead and send it" (1.5 to 2 s) is accepted most of
  the time in quiet.
- Anything when the model or profile cannot be loaded (`Basis::Failed`).

## How it was measured

No audio was recorded. Data, all on this machine and deleted afterwards:

- LibriSpeech test-clean (OpenSLR, read English): 40 speakers, about 20 utterances each.
  These are the enrolled "owners" and also each other's impostors.
- The accented English clips in `E:\tmp\skyclimb-stt\data\real` (Common Voice and Monsoon,
  Indian and other accents, phone microphones): 80 speakers, used as impostors.
- 7 Windows synthetic voices (System.Speech to WAV), 12 phrases each, as impostors.

Each owner was enrolled from 5 utterances, using the first 3 s of speech of each. Test clips
are other utterances of the same speakers, cut to 0.5, 1, 2 and 4 s of speech. Conditions:
clean; steady low-frequency noise at 10 dB SNR ("noise"); three other talkers at 10 dB SNR
("babble"). Noise and babble rows use the stricter other-audio threshold. A second run passes
every clip, enrolment included, through one simulated laptop microphone and small room
(`eval --channel`): every voice then shares the owner's channel, as when a video plays near the
owner's microphone. That run is the security-relevant one: the score that only 0.1% of
impostors reach rose by 0.06 to 0.10.

Run it again with `tools/mkdata.py` and `skyclimb-voiceid eval <dir> [--channel]`.

Equal error rate, %:

| Length | clean | noise | babble | shared mic, clean | shared mic, noise | shared mic, babble |
|---|---|---|---|---|---|---|
| 0.5 s | 6.4 | 10.1 | 10.4 | 8.2 | 11.9 | 14.3 |
| 1 s | 1.7 | 3.9 | 2.7 | 2.2 | 4.6 | 4.4 |
| 2 s | 0.34 | 1.0 | 0.81 | 0.53 | 1.8 | 2.0 |
| 4 s | 0.22 | 0.42 | 0.22 | 0.39 | 0.45 | 0.22 |

At the recommended policy: impostors accepted (count of trials) and the owner's outcome
(accepted / Unsure / rejected, %). Noise and babble use the 0.65 threshold.

| Length | Condition | Impostors accepted | Owner accepted | Owner Unsure | Owner rejected |
|---|---|---|---|---|---|
| 0.5 s | any | 0 (Unsure by rule) | 0 | 100 | 0 |
| 1 s | clean | 0 of 29,484 | 48.8 | 50.8 | 0.3 |
| 1 s | noise | 0 of 29,484 | 8.1 | 89.1 | 2.9 |
| 1 s | babble | 0 of 29,484 | 15.1 | 83.2 | 1.7 |
| 2 s | clean | 0 of 27,484 | 93.1 | 6.9 | 0 |
| 2 s | noise | 0 of 27,484 | 43.8 | 56.0 | 0.2 |
| 2 s | babble | 0 of 27,484 | 63.6 | 36.1 | 0.3 |
| 4 s | clean | 0 of 19,338 | 98.9 | 1.1 | 0 |
| 4 s | noise | 0 of 19,338 | 78.6 | 21.4 | 0 |
| 4 s | babble | 0 of 19,338 | 90.5 | 9.5 | 0 |
| 1 s | shared mic, clean | 1 of 29,484 (0.003%) | 49.5 | 50.3 | 0.2 |
| 2 s | shared mic, clean | 3 of 27,484 (0.011%) | 95.1 | 4.9 | 0 |
| 4 s | shared mic, clean | 8 of 19,338 (0.041%) | 99.6 | 0.4 | 0 |
| 1 s | shared mic, noise | 0 of 29,484 | 6.7 | 92.0 | 1.3 |
| 2 s | shared mic, noise | 0 of 27,484 | 49.8 | 50.0 | 0.2 |
| 4 s | shared mic, noise | 1 of 19,338 (0.005%) | 86.4 | 13.6 | 0 |
| 1 s | shared mic, babble | 0 of 29,484 | 10.6 | 88.1 | 1.3 |
| 2 s | shared mic, babble | 0 of 27,484 | 58.7 | 41.3 | 0 |
| 4 s | shared mic, babble | 1 of 19,338 (0.005%) | 88.7 | 11.3 | 0 |

Context (a short reply straight after 3 s of the owner; 3,670 other-voice trials per row,
floor 0.55): a 0.5 s reply from the owner was accepted 9.5% of the time (shared mic 10.9%), a
0.8 s reply 58% (61.6%) against 14% (12.8%) alone; other voices 0 of 3,670 in both runs. With a
floor of 0.50 the shared-microphone run let 5 of 3,670 other voices through at 0.8 s, which is
why the floor is 0.55.

All accepted impostors were LibriSpeech speakers accepted as other LibriSpeech speakers (same
accent, same kind of recording). The accented and synthetic impostors never came near: their
highest scores were 0.51 and 0.53 even with the shared microphone. That says more about how
different they are from the enrolled speakers than about how accents are handled; a family member
or someone with a similar voice and accent to the owner is the harder case and was not tested.

Zero counts are not zero risk: with about 20,000 to 30,000 trials per row, drawn from 127
speakers, the true rate could be up to roughly 0.01 to 0.02% and still show no accept.

## Model choice

Speaker-embedding models from the official sherpa-onnx release, same data and protocol (clean
and 10 dB noise rows of the first run, EER %), CPU per 1 s segment on one thread of an
i7-12650H:

| Model | Download | CPU, 1 s | 1 s clean | 1 s noise | 1 s babble | 2 s babble |
|---|---|---|---|---|---|---|
| 3D-Speaker CAM++ zh+en "advanced" (chosen) | 28.3 MB | 17 ms | 1.68 | 3.86 | 2.69 | 0.81 |
| 3D-Speaker CAM++ VoxCeleb | 29.6 MB | 16 ms | 2.01 | 4.53 | 6.21 | 2.01 |
| 3D-Speaker ERes2Net VoxCeleb | 26.5 MB | 47 ms | 1.85 | 4.71 | 6.54 | 2.52 |
| WeSpeaker CAM++ VoxCeleb | 29.3 MB | 16 ms | 1.85 | 5.00 | 4.52 | 1.48 |
| WeSpeaker CAM++ VoxCeleb LM | 29.3 MB | about 16 ms | 2.86 | 6.71 | 6.37 | 2.03 |
| WeSpeaker ResNet34 VoxCeleb | 26.5 MB | 41 ms | 1.51 | 4.38 | 3.89 | 1.17 |
| NeMo TitaNet small | 40.3 MB | 16 ms | 1.38 | 4.36 | 5.37 | 2.88 |
| NeMo SpeakerNet | 23.4 MB | 9 ms | 5.20 | 11.09 | 11.94 | 6.21 |

The chosen model is best or close to best everywhere and clearly best with other talkers in the
background, which is the case that matters here, at the lowest CPU cost of the accurate ones.
TitaNet small is slightly better in quiet at 1 s but worse in babble and larger. ResNet34 is
competitive but costs about 2.4 times the CPU. Not tried: ResNet34 LM (same cost as ResNet34),
ERes2NetV2 and the large ResNet and ERes2Net models (71 to 116 MB), and the Chinese-only
models.

## Memory and time

Measured with `skyclimb-voiceid bench` (private bytes of the process, one thread, lean ONNX
Runtime settings, weights mapped from `model.weights`):

| | Private memory |
|---|---|
| Loaded, ONNX Runtime already in use in the process | +12.6 MB |
| After 150 decisions | +14.3 MB |
| After unload | -0.3 MB (all returned) |
| First ONNX Runtime session in a process (not the case in the pop-up) | +27 MB, of which 15.5 MB stays after unload |
| Same, stock ONNX Runtime settings, after 150 decisions | +26.8 MB |
| Same, weights left inside the model file | +41 MB |

| Segment | Time (median) |
|---|---|
| 0.5 s | 11 ms |
| 1 s | 18 to 19 ms |
| 2 s | 31 to 33 ms |
| 4 s | 60 to 63 ms |
| Model load | 0.5 to 0.7 s |

A decision that uses context computes up to three embeddings (segment, context, both), about
150 ms at most with 4 s of context.

## CLI

```
skyclimb-voiceid download-model [--model ID] [--from FILE] [--yes] [--list]
skyclimb-voiceid enroll --from-wavs [--profile FILE] <WAV>...
skyclimb-voiceid verify [--profile FILE] [--other-audio] <WAV>...
skyclimb-voiceid eval <DIR> [--channel] [--enrol N] [--lengths ..] [--conditions ..]
skyclimb-voiceid bench [--model-file F] [--stock-ort]
```

`enroll` and `verify` default to the real profile path; pass `--profile` when trying it with
someone else's recordings so the owner's profile is not replaced.
