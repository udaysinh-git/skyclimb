# skyclimb-reflex: integration notes

The reflex layer runs small programs the model arms in one tool call. They watch the screen at
frame rate and press, click or type on their own until done, cancelled or timed out, then report
back. Nothing in the engine or the pop-up uses it yet. These notes say where to wire it. Paths are
relative to the repo root; line numbers are from 2026-12-19 and will drift, so search for the
quoted code.

Files:

- `crates/skyclimb-reflex`: the library (`lang` parser, `program` rules, `runtime` thread, `sense`
  sensor trait, `act` injector adapter, `voice` cancel phrases) and a CLI for offline runs:
  `skyclimb-reflex check PROGRAM`, `examples`, `sim [NAME|all] [--seeds N] [--tick-only] [--extra MS]`,
  `bench`.
- `crates/skyclimb/src/reflex_glue.rs`: engine glue, not referenced yet (step 1 adds it). It holds
  `Reflex` (runtime plus scene feed), `scene_from_store` (perceive store and frame to reflex scene),
  `scope_for` and `EngineHooks` (field focus, password refusal, value re-read, point check).

## The language

A program is a few statements, one per line or separated by `;`.

```
program NAME [for DUR] [tick HZ] [rate N] [quiet DUR] [in x,y,w,h]     (optional, first)
let NAME = EXPR          re-sensed every tick
var NAME = EXPR          set once, changed by `set`
when COND do ACTIONS [MODS]      fires while COND holds (default cooldown 150 ms)
on COND do ACTIONS [MODS]        fires when COND becomes true
every DUR do ACTIONS [MODS]      timer from arm (`now` fires at arm too)
after DUR do ACTIONS             once
```

MODS: `every DUR` (cooldown), `once`, `until COND`, `for DUR`, `max N times`, `after DUR`, `now`.

ACTIONS, joined by `,` `then` `and`: `press CHORD [in E]`, `down K`, `up K`, `hold K [for DUR]`
(held while a `when` holds, let go after), `type "TEXT" [in E]`, `click [right|middle|double] POS`,
`move [to] POS`, `scroll up|down N [at POS]`, `gesture 'circle r80' [at POS]`,
`caret E N [select M]`, `delete [all] "TEXT" in E`, `wait DUR`, `set v = EXPR`, `stop ['msg']`,
`wake ['msg']`, `note 'msg'`.

Sensors: `text(E | x,y,w,h | all)`, `value(E)`, `exists`, `enabled`, `checked`, `focused`,
`el(button 'OK')`, `dialog('title')`, `blob(#rrggbb[~tol] in REGION [min PX] [leftmost|largest|nearest|...])`,
`thing(REGION)`, `diff(REGION)`, `key(k)`, `changed(EXPR)`, `inside(thing, x,y,w,h)`. A thing has
`x y cx cy left right top bottom w h vx vy text value enabled`. Builtins: `t` (seconds since arm),
`clock hour minute second pointer`. Functions: `has count index len abs min max dist num round`.
Operators: `and or not`, comparisons, `contains`, `matches` (glob, `#` is a digit), `+ - * /`.
Strings take `{expr}`. `E` is `eN`, or a role and name (`button 'Continue'`). Points and regions
are in the scope's pixels: screen pixels for `wN`, picture pixels for `cN`.

Run `skyclimb-reflex examples` for the eleven worked programs with what each shows, and
`skyclimb-reflex check -` to parse one from stdin.

## 1. Engine: build the runtime

`crates/skyclimb/Cargo.toml`:

```toml
skyclimb-reflex = { path = "../skyclimb-reflex" }
```

`crates/skyclimb/src/main.rs` (or wherever the modules are declared): `mod reflex_glue;`.

In `serve.rs`, where `Engine::new(log, o.cfg)?` is built and `Safety::start` has given the stop
signal and the takeover monitor (search `let engine = Engine::new(log, o.cfg)?;`), build one
runtime per engine and keep it beside the engine, not inside it (calls must reach it without the
engine lock):

```rust
let reflex: Arc<crate::reflex_glue::Reflex> = Arc::new(crate::reflex_glue::Reflex::start(
    reflex_limits(&settings),                      // section 8
    keys::reflex_injector(&safety),                // below
    safety.stop.clone(),
    crate::reflex_glue::EngineHooks { node, set_focus, top_at }, // section 3
    {
        let captions = captions.clone();
        move |line: &str| captions.status(REFLEX_TASK, line) // section 5
    },
));
```

`keys::reflex_injector` builds a second `Injector` the way `Keys::new` does (`set_stop(stop)`,
`set_policy(policy())`, `attach(monitor)`), so STOP, the bypass policy, the takeover monitor and
the own-window guard all apply to it. The actuator itself turns pointer restore off, targets the
program's window and pins no generation (so a STOP trips it for good).

Pass `Arc<Reflex>` into `Server::new` and `Control` next to `stop`.

## 2. The tool: a batch step `watch`

The schema cannot grow (tools/list is at 949 of 950 tokens) and `act`'s op enum is fixed, but batch
steps are free-form objects. So the model sends one batch with one step:

```json
{"window":"w3","steps":[{"op":"watch","value":"when enabled(button 'Continue') do click button 'Continue', stop"}]}
```

The `value` is either a program or a command:

- a program: armed on the batch's window (`wN`, or `cN` for a picture, whose pixels the points use);
- `wait r2 30s` (or `wait all 40s`, `wait last 10s`): blocks until that program ends or the time is
  up, capped at 40 s (below CALL_LIMIT of 45 s), and returns its end report;
- `stop r2`, `stop all`, `stop last`, `stop NAME`;
- `list`.

`Runtime::command(value, scope_fn)` does all four and returns the result line. Patch
`Server::batch` in `serve.rs` (search `async fn batch(&self, Parameters(a): Parameters<BatchArgs>)`),
right after `let window = a.window.ok_or("window missing")?;`:

```rust
if let [step] = a.steps.as_slice()
    && step.get("op").and_then(|v| v.as_str()) == Some("watch")
{
    let value = step.get("value").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let reflex = self.reflex.clone();
    let engine = self.engine.clone();
    // Off the async runtime: `wait` blocks for up to 40 s, and it must not hold the engine lock.
    return tokio::task::spawn_blocking(move || {
        let scope = || -> Result<skyclimb_reflex::sense::Scope, String> {
            // Held only to resolve wN or cN, a few microseconds.
            let mut e = engine.lock().map_err(|_| "engine unavailable".to_string())?;
            e.reflex_scope(&window)
        };
        let mut out = reflex.rt.command(&value, scope)?;
        // Pending notes (other programs' end reports among them) ride along as usual.
        if let Ok(e) = engine.try_lock() { out.push_str(&notes(&e)); }
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?;
}
```

A batch with `watch` mixed among other steps should be refused with
`"watch must be the only step of its batch"`.

`Engine::reflex_scope(&mut self, name: &str) -> Result<Scope, String>`:

- `wN`: `let w = self.session.win(name)?;` refuse when `!w.id.alive()`; refuse
  `win32::is_own_ui_window(w.id.hwnd)`; then `reflex_glue::scope_for(w.n, w.id.hwnd, None)`.
- `cN`: `vision::lookup(name)?` (the `Capture`), refuse a display capture (`hwnd == 0`) or one older
  than `CLICK_MAX_AGE`, then `scope_for(0, c.hwnd, Some(&c))`. Its frame maps picture pixels to the
  screen (origin and scale from `src`).

The arm reply reads like this, so the model knows the ids and the next move:

```
armed r1 "dino" on w3: 1 rule, 60 Hz, ends within 3:00, acts only while w3 is in front and pauses while the user uses it. Its end comes as a note; to sleep until then: watch "wait r1 30s".
```

Parse errors come back as an error result, with the statement and the word:
`not armed: statement 1, near "evry 2s": unknown word "evry"; after the actions write every, cooldown, once, until, for, max, after, now (separate actions with ',' or then)`.

## 3. Hooks

`EngineHooks` takes three closures so the glue does not reach into the UIA worker:

```rust
let node = {
    let worker = worker.clone(); let session = session_refs.clone();
    Box::new(move |hwnd, r| {
        let key = session.key_of(hwnd, r)?;                       // the window's RefTable
        let n = worker.run(Duration::from_millis(300), move |u| u.resolve_live(hwnd, &key)).ok()??;
        Some(reflex_glue::FieldNode { password: n.password, focused: n.focused, value: n.value })
    })
};
let set_focus = Box::new(move |hwnd, r| /* the engine's `focus` op on eN */ ok);
let top_at = Box::new(|x, y| win32::root_of(win32::window_from_point(x, y)));
```

`node` must fail closed on an unreadable password flag (as `uia::password_read` does). The
`top_at` point check runs before every click, move, scroll or gesture: a point over one of
skyclimb's windows is refused, and so is a point over another app's window.

## 4. Reports reach the model

End reports go to an outbox in the runtime. In `serve.rs` `fn notes(e: &Engine)`, add the reflex
outbox (pass `&Reflex` or keep a clone of it in `Engine`):

```rust
fn notes(e: &Engine, reflex: &Reflex) -> String {
    let mut v: Vec<String> = e.notes.lock().map(|mut n| std::mem::take(&mut *n)).unwrap_or_default();
    v.extend(reflex.rt.take_reports());
    v.iter().map(|n| format!("note: {n}\n")).collect()
}
```

A report is one line, for example:
`r1 "fire" on w3 ended: time limit reached after 10m00s. rule 1 fired 14x (last 41s before the end). 28 actions, paused 12s (user input 12s, window not in front 0s).`
(the exact numbers vary; `Last:` lists the program's variables, and up to three `note` lines follow).
A `wait` that returns a report removes it from the outbox, so it never comes twice.

A program that ends with `wake 'msg'` is the way to call the model back. The pop-up should treat a
woken end like a new user turn when no turn runs: the engine sends `reflex woke r1 MSG` on the
event pipe it uses for guide events, and the pop-up starts a turn with
`Reflex r1 woke: MSG` as the message. Until that exists, the report waits for the next tool call.

## 5. Status line

While programs run, the runtime calls `on_status` with one line per program at most once a second,
and with an empty list when the last one ends. Show the first line as a status caption in its own
task slot, so it does not fight the model's answers:

- slot: `REFLEX_TASK = 9` (the `task=N` range is 1 to 9; 9 is unused by the pop-up today);
- text: `watching: r1 dino: 14 fired, 2:40 left` plus `(+1 more)`, with `, paused while you use
  it` or `, paused: w3 not in front` when paused;
- in `caption.rs` status lines expire after `STATUS_MS` (8 s); the line carries the time left, so
  the hook fires once a second and the line stays up. On the empty list call
  `captions.clear_task(ov, REFLEX_TASK)`.

In-process, call `captions.show(&ov, Line { kind: ReplyKind::Status, task: Some(9), text, .. })`
directly; over the pipe it is `caption status task=9 :watching: r1 dino ...`.

## 6. Stop and cancel

- STOP: `Runtime::start` takes the stop signal and subscribes to it. A trip cancels every program
  within one wake (measured under 2 ms in tests), lets go of every held key, and reports `STOPPED`.
  `Control::stop_now` needs no change for that. Add `reflex.rt.stop_all();` there anyway, so
  programs end even if the signal is reset at once.
- `cancel-task` does not trip the signal and does not end programs (a program is not the running
  task). Voice and the pipe do:
- Control pipe: add `("reflex", Some(_))` to `Control::handle`, taking `reflex stop SEL` and
  `reflex list`, and answering with `reflex.rt.command(rest, || Err(..))`.
- Pop-up: in `skyclimb-voice/src/intent.rs`, before `is_stop` decides an utterance is the
  emergency stop, call `skyclimb_reflex::voice::parse(text)`. It returns `Some(sel)` for
  "stop watching", "stop all the timers", "stop that one", "stop watching the dino", "stop r2",
  "stop program two", and `None` for a bare "stop" and anything else ("stop the music" stays a
  request for the model). On `Some`, send `reflex stop SEL` and say what ended. The pop-up then
  needs `skyclimb-reflex` as a dependency, or a copy of `voice.rs` (60 lines, no other imports
  than `Select`).
- User input: programs that inject pause while the user types or moves the mouse, and go on after
  `quiet` (1.5 s by default) with no input. In bypass this is a pause, not a cancel. Set
  `on_user_input = Cancel` for the stricter levels. Programs that only watch keep running.
- The window going behind another pauses injecting programs; the window closing ends them.

## 7. Feeding the sensors

The runtime reads a `Scene` from `SceneFeed`. Publish one per captured frame of a watched window:

```rust
// in the perceive service, after pp.look(...) / pp.update(...), when reflex.rt.running() > 0:
let crop = reflex_regions_for(display);         // union of the armed scopes' regions on it
let scene = reflex_glue::scene_from_store(&pp.store, &windows, Some((&dup.mirror, origin)), crop,
    user_input_us, local_clock());
reflex.publish(scene);                         // wakes the runtime at once
```

`publish` pokes the runtime, so it evaluates on the new frame instead of waiting for the next tick.
That poke is what brings latency from about 23 ms (tick only) to about 11 ms in the simulator. With
no frames (nothing changes on screen) the 60 Hz tick still runs timers and time conditions.

`user_input_us` comes from the takeover monitor: `monitor.last_user_input()` as micros on the
runtime's clock (`reflex.now_us() - ago`).

What `scene_from_store` needs from the screen store that it does not have yet:

- Pixels of the armed region at frame rate: a crop of `dup.mirror` for the program's region. Without
  it `blob(...)` falls back to the store's sprites, which carry a colour name, not RGB, so a colour
  match there is coarse. Programs that use `blob` are refused at arm with a clear message when the
  scene has no pixels (`caps.pixels = false`).
- OCR on demand for a region a program reads with `text(x,y,w,h)`, at most every few hundred ms
  (the store reads text only when a region changes, which is the right trigger).
- A focus bit on UIA elements (`focused(e5)`), and UIA value change events so `value(e5)` is fresh
  without a re-read.
- Sprite velocity in pixels per second (the store has pixels per frame; the glue multiplies by 60,
  which is wrong for other capture rates). The runtime also tracks velocity itself from frame to
  frame for pixel blobs.
- Key state for `key(k)`: `GetAsyncKeyState` per tick is enough; no store support needed.

## 8. Settings

`program::Limits`, with suggested env names:

| field | default | env |
|---|---|---|
| tick_hz | 60 | `SKYCLIMB_REFLEX_HZ` (max 120) |
| max_programs | 8 | `SKYCLIMB_REFLEX_PROGRAMS` |
| max_rules | 12 | |
| default_life | 5 min | `SKYCLIMB_REFLEX_LIFE` (max 60 min) |
| rate | 20 actions/s per program | (max 100, per program with `rate N`) |
| quiet_ms | 1500 | `SKYCLIMB_REFLEX_QUIET_MS` |
| on_user_input | Pause | Cancel outside bypass |
| no_effect | 20 fires | a rule firing this often on unchanged input ends its program |
| max_refusals | 5 | refusals in a row that end a program |
| max_wait_ms | 40000 | |

Windows timer resolution: the runtime paces ticks with `skyclimb_input::sys::timer::HiResTimer`,
so ticks land on time without `timeBeginPeriod`. Measured with the real thread (`skyclimb-reflex
bench`): tick only p50 8.2 ms, p90 14.8 ms; with frame pokes p50 35 us, p90 71 us.

## 9. Prompt paragraph

For `SYSTEM_PROMPT` in `skyclimb-voice/src/brain.rs` (about 110 words):

```
For anything that must react faster than you can (a game, a value to watch, a dialog to dismiss, a repeat every N seconds), arm a reflex: batch the window with one step {op:"watch", value: PROGRAM}. It runs on its own at 60 Hz until it stops, times out (5 min unless "program NAME for 10m") or the user says stop watching. Rules: when COND do ACTIONS, on COND (once per change), every 50s do ..., with let names. Sensors: value(eN), enabled(button 'OK'), dialog('title'), text(x,y,w,h), blob(#rrggbb in x,y,w,h leftmost) with .x .left .vx. Actions: press, hold, type 'text' in eN, click POS, move POS, stop, wake 'msg'. Examples: `let o = blob(#535353 in 140,240,500,60 leftmost); when o.left < 230 do press space` and `every 50s do press ctrl+end in e5, type '🐛' in e5`. Its end arrives as a note; watch "wait r1 30s" sleeps until it ends.
```

Tool-description hint: there is no room (tools/list is at 949 of 950 tokens). If a token frees up,
append `|watch(value program)` to the op list in the batch description.

## 10. Simulated results and limits

`skyclimb-reflex sim all --seeds 10` (release build) (deterministic; latency is from the
sensed change to the injected input, with 3 ms capture delay and 0.3 ms injection):

| example | result | p50 | p90 |
|---|---|---|---|
| fire | 10/10, egg safe, at most 1 fire burning | 10.6 ms | 11.1 ms |
| feed | 10/10, 12 feeds, longest gap 50.0 s | | |
| dino | 10/10, 22 obstacles at up to 900 px/s | 13.1 ms | 18.6 ms |
| button | 10/10 | 10.7 ms | 11.0 ms |
| dialog | 10/10, 12 of 12 dismissed | 10.8 ms | 11.1 ms |
| follow | 10/10, 4.2 px from target, inside 100% | | |
| car | 10/10, stopped at 797 for 800 | | |
| mole | 10/10, 59 hit, 0 escaped | 11.6 ms | 18.3 ms |
| text | 10/10 | 9.7 ms | 13.8 ms |

All reactions: p50 10.8 ms, p90 17.8 ms over 1345. Tick only (no frame pokes): p50 23.1 ms, p90
30.3 ms, all examples still pass. With a model in the loop (`--extra 2000`) dino, fire and mole fail;
dino already fails at 100 ms.

## 11. What only a live run can show

Capture to scene latency on real DXGI frames and how often the perceive service publishes; whether
`SendInput` lands within a frame in games that read raw input or DirectInput (some ignore injected
keys); the pause on user input with a real mouse; caption flicker from a status line refreshed once
a second; UIA focus and value read cost on a busy field; and colour tolerance on real game art and
scaled displays.
