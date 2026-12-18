# skyclimb-intent

Offline Windows voice commands. Run from the workspace root in PowerShell.

```powershell
cargo build --release -p skyclimb-intent --offline
.\target\release\skyclimb-intent.exe parse "split these two windows left and right"
.\target\release\skyclimb-intent.exe repl
.\target\release\skyclimb-intent.exe eval crates/skyclimb-intent/phrases.tsv
.\target\release\skyclimb-intent.exe selftest
```

The REPL only executes with `repl --execute`. Even then it supplies no approvals.
The selftest briefly shows two helper windows. It checks their owners and titles,
restricts the session to their handle/PID pairs, verifies the resulting geometry,
and cleans up the child processes. One monitor gives a no-op for the last step.

## INTEGRATION

1. Create a `Context::default()`. Register distinctive, trusted app names with
   `add_app` and window title fragments with `add_title`. Both normalize the words.
   Only app names support launch. Set `ctx.agent_busy` while the agent is acting.
   Before each utterance, copy `ctx.last_layout = session.last_layout()`.
   The top undo entry must be younger than `ctx.undo_window` (default 15 seconds)
   for "undo that" to mean layout undo. Otherwise it means Ctrl+Z and requires approval.
   Keep trusted names fixed through an utterance.
   For low first-launch latency, prewarm `skyclimb_winops::list_apps()` off the audio thread.
2. Use a `Session::default()` per desktop. Populate `exclude_hwnds` or
   `exclude_pids` with the overlay and pop-up identities. This process is excluded
   automatically. Window order approximates recency via foreground then Z order.
   Monitor numbers and window ordinals start at one.
3. Start with `Stream::default()` and reuse it across clauses. For every replacement hypothesis call
   `parse_stream(&mut stream, text, &ctx, now_ms, 0, false)` during speech.
   On each silence tick call
   `parse_stream(&mut stream, text, &ctx, now_ms, silence_ms, false)`
   with the latest full text, a monotonic clock and actual VAD silence. Revisions
   restart the stability timer. The default gates remain 180 and 320 ms.
4. For either call, ignore None. Immediately interrupt on a busy leading stop.
   For an early desktop intent call `session.speculate(&intent)` once and keep
   its outcome. Continue feeding hypotheses. Idle stop waits for a whole stop
   phrase at clause end. Launch, close, keys and scrolling always wait.
5. On the final callback call
   `parse_stream(&mut stream, final_text, &ctx, now_ms, silence_ms, true)`
   and `session.settle(final_text, &ctx, &may_run)` once, even on unchanged,
   empty or revised text. `may_run` is asked after the rollback whether a
   replacement may run locally. Return false when the window in front is not
   the one the user saw. Keep the utterance's original layout context through
   settlement. Settlement takes precedence over the parser event.
   - For `Some(settlement)`, show `line`. With no handoff, replacement or
     forward, keep the original outcome. A `replacement` is always a reversible
     layout command that already ran, with its outcome. A `forward` holds a final
     intent that must not run here (a launch, a close, keys, or any command once
     the front window changed). Route it through the normal dispatcher. Forward
     any `handoff` whole, including
     the original transcript, fired intent, reverted flag and residual state.
     The parser's informational handoff is superseded.
   - For `None`, use the parser event. After a busy interruption forward the
     handoff with its remainder, or do nothing for an unchanged stop. Otherwise
     dispatch a final intent once. Forward compound text, remainder, intent and
     actual outcome together. Outside dictation, for an attended unknown, forward the full
     text once the silence gate has elapsed. If finalization came early or
     revised a reversible command, retry the final parser call after stability.
6. Send Control to the pop-up. Route keys, scrolling, edits and hints through guarded engine dispatch.
   Use `execute(&intent, &mut session)` for ordinary final desktop commands.
   Only use `execute_with(&intent, &mut session, Options { approved: true })`
   after approval for that particular action. Preserve ambiguity candidates.
   Reset the stream after routing and refresh the layout context for the next utterance.

Each session allows one speculation at a time. Other dispatches are refused until
settlement. A matching full intent keeps the effect. A pair on one monitor can
reuse an exact half snap and merge both placements into a single undo. Other
complete commands replace the speculative action after rollback. A compound,
retraction or unrecognized final goes to the model from the original state.
Changed owners, placements or foreground can block rollback. In that case
`reverted` is false, `remaining` describes the unresolved effect and `affected`
lists visible target windows. No replacement runs. Winops samples foreground
at dispatch and rollback and cannot detect a change away and back between samples.

For direct `parse` calls, use the same silence and clause-end rules before acting.
The returned span uses UTF-8 byte offsets. Confidence 100 denotes a complete
grammar match. It does not measure ASR accuracy or target resolution certainty.
The parser caps trimmed input at 1024 bytes. The grammar recognizes a limited
set of action verbs after “and” or “then” and leaves uncertain compounds to the model.

### Pop-up dispatch

Use struct update syntax with `..Context::default()`. The new flags default
to false and `labels` to empty. Listening starts without an address requirement.
The recognizer, sleep spotter, audio routing and mic power live outside this crate.
A closed mic cannot hear a wake command.

* Set `require_sky` for addressed listening or during other audio. Call
  `ctx.addressed(text)` before pop-up shortcuts or model fallback. None means
  ignore, including after settling a speculative action. Always settle even
  if the final address disappeared. Pass original text to both parser and
  settlement. The alternative spelling Skye sounds identical. We deliberately
  exclude similar words like "guy". A follow-up window is caller policy.
  Bare Sky cannot wake or resume. With the flag off, only wake and the
  in-dictation command escape consume Sky.
* Keep the pop-up's onset, final segment, echo, expiry, nonce and generation
  checks first. In skyclimb-voice/src/phrases.rs, `answer` owns yes, yeah,
  yep, sure, go ahead, confirm, yes send it and its mishearings, no, nope,
  don't, deny, cancel, stop and related refusals while a question is pending.
  Never convert a local match into consent. Preserve emergency stop. Use
  `resume` only for the confirmed stopped generation. `queue_command` owns
  do that first and skip that. `guide_command` owns next, back, repeat,
  do this step for me, do the rest, why, pause, resume and stop the guide
  in a guide. `mode` also knows show me how and affirmative do it for me.
  Consume overlaps once. During dictation suppress ordinary shortcuts.
* `Parsed` is unchanged. Match new `Control` values and `Intent::Configure`
  locally. Quit opens a spoken confirmation. Loosening approval settings,
  bypass or re-enabling hotkeys opens the protected code prompt. A match
  alone grants nothing. Resolve microphone names and indexes uniquely
  against the current device list. Stop continuous scrolling on interruption
  or target change. Use the requested direction every 600 ms through the
  guarded scroll path. Preserve Page and ToEdge in dispatch.
* Set `hints_showing` for visible numbers, optionally `letter_hints`, or
  `grid_showing` for a grid. Keep these snapshots fixed per utterance.
  Populate `labels` only from current actionable names with mnemonic markers
  removed. `Intent::Hint { verb, id }` is a request to resolve a current ref.
  Reject stale or absent IDs, disambiguate duplicates with numbers and
  invalidate on window change. A grid path moves the referent only.
  Point clicks require owner evidence. Explain uses the identified item.
  Route actions through the engine act path with its approval and self-target
  checks. Never replay an unresolved click as a guess.
* `Intent::Edit { chunk_id, op }` and hints return `RouteToEngine` even
  without local approval. This is routing only. For a successful settlement
  forward call `stream.accept_forward(&mut intent)` once after the gate
  and target checks, before dispatch. It commits a mode change or assigns
  a real ID to a one-shot edit. Stateless parse uses ID zero as a preview.
  Never dispatch the informational `Parsed::Handoff` again. A busy partial
  stop can precede a longer stop phrase. On final handoff check the whole
  clause for stop listening or stop scrolling before forwarding a tail.
* Keep the stream for the dictation session. `reset()` starts another clause
  and preserves mode, formatting, history and the ID counter. Show the
  destination while `dictating()` is true. Serialize edits. Bind each
  nonzero ID to the session, field identity, caret and exact inserted string
  including leading spaces. Send InsertText once as data through guarded
  engine type. Recheck focus, refuse password fields and retain strict
  approval for control characters including newlines. Never interpolate
  text into a command or send it to the model.
* Before Backspace or Select, read the field through UI Automation and
  verify the same field, exact suffix, grapheme boundaries, no selection
  and caret at its end. Use a verified range or an equivalent guarded edit.
  Counts are extended graphemes, not UTF-16 offsets or raw key counts.
  If verification fails, do nothing. Guard Undo (Ctrl+Z), DeleteLastWord
  (Ctrl+Backspace) and Select likewise. On refusal, uncertain result,
  external edit or focus change, discard bindings and call
  `stream.end_dictation()`. The parser assumes ordered successful delivery.
  Scratch retains up to 64 chunks and restores prior spacing. Selection
  and word or application undo clear that history.

### Commands and text

Dictate, start typing, start dictation and dictation mode enter persistent
dictation. Type followed by text is one-shot per section 9.2. It supports
immediate scratch or selection. Type a request opens the pop-up input.
Outside dictation, "type of ..." is reserved as ambiguous prose.

During dictation, ordinary commands such as "close this" are text. Whole
edit phrases, stop, stop dictating, stop dictation, end dictation and
command mode are reserved. Stop interrupts and exits. Say "type stop" to
insert it. Sky followed by a recognized desktop or pop-up command exits
and routes that command. An unknown addressed command is suppressed.
With required addressing use "Sky type <text>" for prose and "Sky scratch
that" for edits. Withhold all dictation fallbacks, including formatting-only
clauses that emit None. Retry short final silence with the identical final
text. Persistent dictation waits for a final clause and 320 ms silence by
default, except emergency stop. One-shot typing uses the normal final gate.
This releases one chunk per pause and keeps revised partials out of the field.

| Spoken forms | Safety and destination |
|---|---|
| stop, stop now, stop it, stop that, no stop, cancel, cancel that, wait, hold on, pause, never mind, forget it, not that one | Control, pop-up |
| resume, continue, go on, faster, go faster, speed up, slower, go slower, slow down | Control, pop-up |
| stop listening, go to sleep, mic off, turn off the microphone, Sky wake, Sky wake up | Control, pop-up |
| which microphone, microphone list, next microphone, use the NAME microphone, use microphone N, test microphone N | Control, pop-up |
| guide mode, act mode, switch to guide mode, switch to act mode, show me how, do it for me | Control, pop-up |
| voice replies off/on/brief/full, speak faster/slower, repeat that, say that again, repeat the question, eyes-free mode on/off, read back on/off | Control, pop-up |
| hide/show the bar, move the bar to the top/bottom, show activity, show the queue, clear the queue | Control, pop-up |
| open settings, close settings, go to SECTION settings, what can I say, quit skyclimb | Control, pop-up |
| strict/normal/bypass approvals, hotkeys on/off, start with Windows on/off | Control, pop-up |
| show numbers, show numbers everywhere, show numbers for ROLE, hide numbers, show grid, hide grid | Control, pop-up |
| keep scrolling up/down/left/right, stop scrolling | Control, pop-up |
| type a request, dictation start and exit phrases above, NothingToScratch feedback | Control, pop-up |
| click, double click, right click, focus, hover, open, check, what is followed by ID or known label, what is this | Consequential, engine dispatcher |
| visible badge alone, the third one, grid 3 or 3 5, click at current grid point by saying click | Consequential, engine dispatcher |
| type TEXT, dictated clauses, scratch that/delete that/strike that, undo that, select that, delete the last word | Consequential, guarded engine edits |
| snap/dock/put WINDOW left/right/top/bottom/center, halves, corners or thirds, center WINDOW | Reversible, local layout |
| maximise/maximize, minimise/minimize, restore down, restore WINDOW, toggle maximize, full screen WINDOW | Reversible, local layout |
| split/tile/arrange windows, swap two windows, move WINDOW to next/previous/numbered monitor, undo layout, put it back, undo that with fresh layout | Reversible, local layout |
| switch to APP, focus APP, go back to APP, next window, previous window, switch windows | Reversible, local focus |
| open/launch/start/run APP, including launch settings for Windows Settings | Launch, engine launch policy |
| close this, close window, shut/quit/kill WINDOW, exit APP | Consequential, approval before closing |
| scroll up/down/left/right, a bit/a lot/a page, page up/down, scroll to top/bottom, scroll to the top/bottom | Reversible, engine only |
| zoom in/out, next/previous/last/new tab, copy, control C, select all/everything | Reversible, engine only |
| back/go back, forward/go forward, paste, save, undo, control Z, undo that without recent layout, redo | Consequential, engine only |

Sections are microphone, mic, listening, voice, agent, safety, hotkeys, bar,
startup, about, general, audio, privacy and approvals. Roles are buttons,
links, fields, text boxes, checkboxes, tabs, menus, images and headings.
Standalone open settings targets the pop-up. Existing compound Windows
Settings commands keep their launch interpretation. Unmatched attended
requests and complex relations go to the model after the checks above.

IDs run from 1 to 9999 as digits or spoken digit strings, with cardinal
forms to 999. Twenty one and two one both mean 21. Only visible hints
accept to/too for two and for for four, or first through tenth in "the
third one". Letter pairs accept AZ or A Z with no and OK reserved.
Grid paths have one or two cells from 1 through 9.

| Dictated words | Insert or effect |
|---|---|
| comma, full stop, fullstop, period, question mark, exclamation mark/point/sign, colon, semicolon, semi colon | Standard punctuation, sentence endings capitalize the next word |
| new line, next line, line break, new paragraph | One or two line feeds |
| open/close quote, double quote or single quote with open/close, open/close bracket or parenthesis, open/close square bracket | Paired quotes, round or square brackets |
| dash, hyphen, minus, plus, equals, underscore, dot, point, slash, forward slash, backslash, ampersand, apostrophe, star | Joined symbols |
| at sign, at rate, at the rate, at the rate of, percent, per cent, hash, rupees, rupee sign, dollar sign | @, %, #, ₹, $ |
| cap, all caps, no caps, no space, literal | Change next word case, suppress the next space, or escape the next token as in literal comma |
| twenty one, two hundred and six, one two zero | 21, 206, 120 |

## Evaluation

Release build, offline MSVC, 100 passes per file. Means cover parsing alone.
The new sets are synthetic and include template variations. They measure
transcript matching, not microphone accuracy or independent speakers.
Each timing pair gives positive and negative file means in microseconds.

| Data | Recall | False positives | Mean us |
|---|---|---|---|
| phrases, tuned including old labels | 304/322 (94.41%) | 0/189 | 1.628 |
| probes, regression | 43/44 (97.73%) | 0/97 | 1.494 |
| untuned, historical plus new examples | 57/68 (83.82%) | 0/45 | 1.753 |
| hands-dev, tuned new grammar | 177/177 | 0/316 | 0.328 / 2.081 |
| heldout, fresh after freeze | 188/188 | 1/370 | 0.408 / 2.344 |

The first hands-dev pass missed five spoken hundreds and matched "type of
microphone matters". Those cases informed changes. The separate heldout
false positive was "type two diabetes", interpreted as typing "2 diabetes".
A transcript alone cannot establish intent. Keep the guarded typing path.
The older labels for standalone open settings, bare maximize and type close
this window changed to match the new requirements.

At 400 ms after each word, hands-stream.tsv had 40 cases, one rollback,
zero wrong left applied, zero lost transcripts and zero final mismatches.
Round 2 had 108 cases, 30 rollbacks and eight final mismatches on corrections
and compounds handed off. Round 3 had 30 cases, nine rollbacks and zero
final mismatches. Neither left a wrong action or lost text in simulation.
All 33 dictation.tsv rows matched, including Unicode scratch and mode changes.
No live desktop, audio or engine results are implied.


Run `eval FILE` on `phrases.tsv`, `evaluator.tsv`
(supplied positives and negatives), `probes.tsv` or `untuned.tsv`.
Each row has tab-separated class, phrase and optional parameter constraints.
A dash accepts Unknown or Incomplete and ignores any category in column three.
Constraints use lowercase unquoted intent JSON fragments such as
`window:current zone:left` or `direction:down amount:page`. Separate alternatives
with `|`. Use `pair:[{named:chrome},{named:excel}]` to require order. The supplied
app abbreviations calc and task mean calculator and task manager.
The CLI lists mismatches and times 100 passes over the file.

The round 2 fixture combines the supplied TSVs and restores optional
`allow CLASS CONSTRAINTS` negative alternatives from negatives.txt.
Allowed matches are printed and excluded from the precision denominator.

Run `stream-eval crates/skyclimb-intent/round2-stream.txt [--hesitate MS]`.
The tab-separated columns are ID, class, constraints, earliest allowed word
count, text, and optionally a comma-separated list of VAD silence durations
in milliseconds, one per word. For example, this row pauses after Chrome.

```text
demo	-		99	focus chrome tomorrow	0,200,0
```

Each word first arrives with zero silence, then repeats with its pause.
The default pauses are zero except for 500 ms after the last word.
`--hesitate` overrides all pauses, including the last. A separate final callback
uses at least 500 ms of silence. The simulation deliberately keeps the clause
open through each hesitation, even at 400 ms. Replay uses the same settlement
plan as the desktop and assumes successful operations, unchanged focus and
geometry, and eligible pairs on one monitor. Exact extensions and identical
intents before the fixture minimum are itemized inside correct early releases.
Final label mismatches are separate from unresolved speculative actions.
See [round 3 results](round3-results.md) and [round 1 replay](stream-results.txt).
