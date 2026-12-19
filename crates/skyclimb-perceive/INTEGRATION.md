# skyclimb-perceive: integration notes

This crate is the live screen store. Nothing in the engine or the pop-up uses it yet. These notes
say where to wire it. All paths are relative to the repo root. Line numbers are from 2026-12-19
and will drift; search for the quoted code.

## What it is

- `Perceiver` (src/perceive.rs) owns a `Store` (src/store.rs), an OCR reader, an optional icon
  detector and the watches. Feed it frames (`look`, `update`) and UIA facts (`feed`).
- `service::Service` (src/service.rs) runs one capture thread per output (DXGI duplication, GDI
  fallback) around a shared `Arc<Mutex<Perceiver>>`.
- Queries: `store.scene(Target, budget)`, `store.delta(since, budget)`, `query::find`,
  `Perceiver::watch`. All run without a model, in microseconds to a few ms.
- Ids: `eN` are the engine's refs for that window (same `RefTable` numbers). `vN` (OCR text, boxes,
  icons) and `sN` (sprites) have screen boxes only.

## 1. Engine: start the store

In `crates/skyclimb/Cargo.toml` add

```toml
skyclimb-perceive = { path = "../skyclimb-perceive" }
```

The default `detector` feature links the static ONNX Runtime 1.28.2 that sherpa-onnx already ships
(adds about 16.4 MB to the exe: 17.2 MB against 0.7 MB for the CLI without it). Use
`default-features = false` to leave it out; everything else works.

Where the engine builds its `Engine` (crates/skyclimb/src/act.rs, the struct that holds `session`
and `worker`), add a field and start it once:

```rust
pub perceive: Option<std::sync::Arc<std::sync::Mutex<skyclimb_perceive::Perceiver>>>,
pub perceive_svc: Option<skyclimb_perceive::service::Service>,

// at startup, after DPI awareness is set (the engine is per-monitor aware already):
let settings = skyclimb_perceive::Settings::from_env();
if settings.enabled {
    let mut p = skyclimb_perceive::Perceiver::new(skyclimb_perceive::Store::new(settings));
    p.set_ocr(skyclimb_perceive::ocr::WinOcr::new().ok().map(|o| Box::new(o) as _));
    let p = std::sync::Arc::new(std::sync::Mutex::new(p));
    let svc = skyclimb_perceive::service::Service::start(p.clone(), Default::default());
    engine.perceive = Some(p);
    engine.perceive_svc = Some(svc);
}
```

Stop it on shutdown with `svc.stop()` (joins the capture threads).

The detector loads on demand, never at startup and never in the idle path. Load it the first time
a scene is asked for a window with few UIA elements (a canvas, a remote desktop, a custom-drawn
app), on a background thread, then `p.lock().set_detector(Some(det))`:

```rust
std::thread::spawn(move || {
    if let Ok(det) = skyclimb_perceive::load_detector(4) {
        if let Ok(mut p) = p.lock() { p.set_detector(Some(det)); }
    }
});
```

It then runs only on a first look at a display and on windows where over 35% changed at once.

## 2. Engine: feed UIA

All feeds go through `perceiver.lock().feed(FeedEvent::...)`. Build the structs from what the
engine already has; nothing new is read from UIA.

- Windows list. In `Engine::windows` (act.rs, `pub fn windows`), after the loop, and also from the
  foreground WinEvent: send `FeedEvent::Windows(Vec<UiaWindow>)` with `n` from
  `session.register`, `hwnd`, `pid`, title, `win32::app_process(&w)` lower-cased as `app`, the
  window rect in physical pixels, `own: win32::is_own_ui_window(h)`, `z` as the index in
  `top_level_windows()` order, `minimized`. Include skyclimb's own windows with `own: true` (the
  store masks them; they are never listed). Give every window its own `n`: windows the session
  has no `wN` for (skyclimb's own, for one) take numbers from 0x8000_0001 upward, one per window.
  A window fed with a number another window already has is still masked, never described. Feed
  every top-level window with its true `z`: masks follow the z order (see "Additions for the
  reflex layer", masks). Then `FeedEvent::Foreground(n)` for the foreground.
- Reads. In `Engine::snapshot` (act.rs, right after `let (refs, _) = win.refs.assign(&lines,
  !acq.partial);`) and at the same call in the act paths (act.rs around lines 379, 864, 1055), send
  `FeedEvent::Elements { win: win.n, elements, complete: !acq.partial }` where each `UiaElement`
  comes from the `Line` and its `Node` (`acq.nodes[line.node]`): `r = refs[i]`, `parent` from
  `line.parent.map(|p| refs[p])`, `role = outline::role(n.control_type)` (the same word the
  outline prints; `text` for TEXT), `name = n.name`, `value = n.value` (already `None` for
  password fields), `rect` from `line.rect` (left, top, right, bottom to x, y, w, h),
  `password = n.password`, `enabled`, `focused`, `toggle`, `selected`, `offscreen`.
- Events. `bind.rs` already turns WinEvents into per-window pending flags. Where it re-reads after
  a value or name change, send `FeedEvent::Changed`; on structure change with known removals,
  `FeedEvent::Removed`; on focus, `FeedEvent::Focus`. If a re-read is the only option, a fresh
  `Elements` read is fine: ids stay stable because they are the engine's refs.
- Canvases. When a read shows a browser `document` whose main content is a single `custom` or
  `image` element with no text children larger than half the window, or the user says "game",
  send `FeedEvent::Canvas { win, rect: Some(element rect) }`. Sprites are then tracked there and
  text in it is read as HUD text.

## 3. Engine: let the model act on `vN` and `sN`

Pixel ids have screen boxes. The simplest path reuses the picture-coordinate click: register a
capture whose mapping is the identity for the display (in vision.rs, a `Capture` with `src` the
display rect and `w`, `h` equal to its size), name it in the scene header, and the model clicks
`[x, y]` on it with the existing path. Alternatively resolve `vN` in `act` before the ref check:

```rust
if let Some(rest) = target.strip_prefix('v').or_else(|| target.strip_prefix('s')) {
    let p = engine.perceive.as_ref().ok_or("no screen store")?.lock().unwrap();
    let id = if target.starts_with('v') { Id::V(rest.parse()?) } else { Id::S(rest.parse()?) };
    let e = p.store.get(&id).ok_or("gone")?;
    let (x, y) = e.rect.center();   // screen pixels, then the usual guarded click at a point
}
```

OCR text is marked `ocr"..."` in scenes: the system prompt should say "ocr text may be misread;
check before typing it back".

## 4. Pop-up: add the delta to the context block

The pop-up talks to its own engine over the control pipe (`brain::pipe_name()`), and the engine
already answers pipe messages (`sys/pipe.rs`). Add one message, `scene <since>`, answered with
`store.delta(since, 0).text` (or `store.scene(Target::Foreground, 0)` when `since` is 0), plus the
new seq on the first line.

- At clause start: `App::begin_clause` (crates/skyclimb-voice/src/app.rs, `fn begin_clause`) next
  to `self.commands.begin(busy)`, send `scene <last_seq>` and keep the reply (`build_us` there is
  where to time it; expect well under 1 ms for the store, plus the pipe round trip).
- When the text goes to the model: in app.rs where the message is formed
  (`format!("{} (Pointing at: {p})", r.text)` and the `Pre-parsed:` forms), append the kept
  `<screen ...>` block on its own lines after the user's words. Skip it when the reply says
  `(no change)` and the last block already went in this session.
- With the block in place, `brain::PERCEIVE` ("list the windows and snapshot the foreground
  window") can be dropped for windows the store has seen: the first look is already in context.
- Keep the last seq per session. A seq the store no longer holds (it keeps 16 snapshots) returns a
  full first look instead, so the pop-up needs no error path.

Budgets (settings `first_look_budget` 1100, `delta_budget` 300) cap the block. Measured: a first
look of a dense app window 998 tokens (1,287 unsummarised), a keystroke 28, a checkbox 23, a
one-row scroll 89, a 25-frame game delta about 123 (moving sprites are restated with their
velocity).

## 5. Settings

- `SKYCLIMB_PERCEIVE=off` turns the whole store off (no capture thread starts; scenes say
  `<screen off>`). Other values: `ocr=0`, `sprites=0`, `detector=0`, comma separated.
- `SKYCLIMB_PERCEIVE_EXCLUDE=app1.exe,app2.exe` adds excluded apps to the defaults (password
  managers, the credential prompt, UAC, the lock screen).
- For the settings window: one switch (screen reading on or off), the excluded apps list, and
  "detector model: installed or not" with the `models fetch` command. Map them onto `Settings`.

## 6. Privacy rules the integration must keep

- Never write scenes, deltas or frames to the engine log. Log sizes and timings only.
- Always send `own: true` for skyclimb's windows and keep feeding `password` from UIA: those are
  the masks. Pixels under a mask are never OCR'd (blanked before the OCR call) and no pixel element
  touching a mask is stored.
- Excluded apps show as `wN [excluded]` with no title; their UIA elements are dropped on feed.
- The store is memory only. The only files the crate touches are the model files under
  `%LOCALAPPDATA%\skyclimb\perceive\models`, written only by `skyclimb-perceive models fetch` or
  `models import`.

## 7. Model files

- `models fetch` downloads OmniParser v2 `icon_detect` as fp32 ONNX (76.6 MB) from the
  onnx-community export pinned to commit f0fbccdf, sha256
  `c0d3d261e3368a5e51fe0d632c5d62e4bd4da489ac4b95fbbee450eb640e36fe`. Upstream weights:
  `microsoft/OmniParser-v2.0` `icon_detect/model.pt`, sha256
  `dab3d4351ad00b035db829909a4db98354d5a90f6990e4ac00222a9a95d4bf57`, AGPL-3.0.
- `models import <file>` takes the int8 file made by the research quantiser
  (`E:\tmp\skyclimb-perceive\code\quant_det.py`), sha256
  `39bb2c53207e4539556840f83851703d0b33ce3b01c2810922849d917adf7e58`. It is preferred when present:
  same coverage in the research, smaller and faster. There is no official int8 download; shipping
  it means hosting that file somewhere and pinning its URL here.

## 8. For the reflex layer

`Perceiver::watch(WatchSpec { region, pred })` returns a `Watch`. `watch.state()` is three atomic
loads (on, times fired, frame counter, store seq), so a 60 Hz loop can poll it. Predicates:
`TextAppears`, `TextEquals`, `SpriteEnters(colour)`, `ColourPresent { rgb, tol, min_px }`,
`Changed`. Watches are evaluated only when a frame touched their region or element. Dropping the
handle disarms it. Sprites (`Src::Sprite` elements) carry box and velocity in pixels per frame;
`query::find` gives elements by text or kind near a point.

## 9. Needs a live run on the real screen

Measured only on synthetic frames, plus a self-test of the capture path on one small window of
its own: DXGI scroll move rects from real apps (browsers often report a redraw instead; the
capture layer then looks for the shift itself), access-lost recovery after a mode change or UAC
prompt, rotated displays, hybrid-GPU outputs owned by the integrated GPU, protected video, OCR
quality on real fonts and ClearType, and the memory of a full-desktop mirror (8.3 MB per 1080p
output plus the staging texture).

## Additions for the reflex layer

Everything above still works as written. These are additions; nothing was renamed or removed.

### The live layer

`perceiver.live()` returns an `Arc<Live>` (src/live.rs). Take it once at startup and keep it next
to the `Arc<Mutex<Perceiver>>`. Everything on it is read without the `Perceiver` lock, so a 60 Hz
consumer never waits for the scene pass. Times are microseconds on the store clock:
`live.now_us()`, and `live.us_at(instant)` for an `Instant` the engine took.

- Watched regions: `live.watch_region(RegionSpec::screen(rect))` or
  `RegionSpec::window(n, rect)` (relative to window `wN`, follows it), plus `.colour(ColourQuery)`,
  `.with_pixels()`, `.with_text(TextOpts)`. The handle's `features()` gives, per frame that
  touched the region: colour count and blobs per query (box, centroid, mean colour, velocity in
  pixels per second, `predict(t_us)`), with `leftmost`, `rightmost`, `top`, `bottom`, `largest`,
  `nearest(x, y)`; the mean colour; `changed` and `changes`; an exact hash and a 64-bit
  perceptual hash (`phash_distance`); the pixels when asked for; `capture_us` and `ready_us`.
  `evals()` is one atomic load for polling. Dropping the last handle disarms the region.
  `ColourQuery::parse("#535353~30")` takes the colour form the programs use.
- Text: a region with `.with_text(TextOpts { min_interval_ms })`, or `live.read_text(place, opts)`
  for a one-off. Its pixels are hashed every frame and read by OCR on the `perceive-ocr` thread
  only when the hash changed, at most once per interval, newest pixels first. `text()` has the
  text, phrase boxes, the capture time of the pixels read (`age_us(now)`), and `text_changes()`
  counts text changes. Start the reader once:
  `live.set_text_reader(|| WinOcr::new().ok().map(|o| Box::new(o) as _))`.
- Sprites: `live.sprites()` with mean RGB, pixels per frame (as before) and pixels per second
  from the frames' capture times, smoothed with a 40 ms time constant, `seen_us` and
  `predict(t_us)`. In the store: `store.motion(&Id::S(n))`. New watch predicate
  `Pred::SpriteRgb { rgb, tol }`.
- UI Automation: `live.uia()` is a snapshot of windows (with `focus` and `front`) and elements
  (with `focused` and `value_us`); `live.focused(n)`; `live.events_since(n)` gives `Added`,
  `Removed`, `Value`, `Name`, `State`, `Rect` and `Focus` changes with the time the engine saw
  them. In the store: `store.focus_of(n)`, `store.is_focused(&id)`.
- Wake-ups: `live.subscribe(|wake| ...)` runs on every new frame for a watched region, sprite
  update, UIA change or text read; `live.wait(after_seq, timeout)` blocks for one. A `Wake` has
  `kind`, `capture_us` and `ready_us`.
- `live.latency()`: capture-to-features percentiles for watched regions.

### What the engine must feed that it does not yet

1. Focus: on `UIA_AutomationFocusChangedEventId`, `FeedEvent::Focus { win, r }` for the element
   that took focus (resolve it to its ref as `snapshot` does). Reads already carry `focused`.
2. Values: on `UIA_ValueValuePropertyId` property changes (and `UIA_Text_TextChangedEventId` for
   documents, after re-reading the value), call
   `p.lock().value_changed(n, r, Some(value), live.us_at(event_instant))`. Never for password
   fields (the store drops it anyway). Other property changes (`IsEnabled`, `ToggleState`,
   `Name`) stay `FeedEvent::Changed` with the re-read element.
3. Event times: feed with `p.lock().feed_at(event, live.us_at(instant_the_winevent_arrived))`
   instead of `feed(event)`, so latency is measured from the event.
4. Values on demand: once at startup,
   `live.set_value_reader(Some(Arc::new(move |n, r| ...)))` returning
   `Some(ValueRead { value, password, focused })` from the UIA worker
   (`worker.run(Duration::from_millis(300), |u| u.resolve_live(hwnd, &key))`, `hwnd` and `key`
   from `wN` and `eN`). Fail closed: `password: true` when the flag cannot be read. The reflex
   adapter calls it on its own thread when a value is older than one second.
5. Window numbers and z order: see section 2. Every window gets its own `n`; windows without a
   `wN` take 0x8000_0001 upward. `z` must be the true z order.

### Masks follow the z order; allow-list mode

- Normal mode: a masked window (own, excluded, or fed with a number already taken) is masked
  only where it is visible, so a normal window above it is read; a masked window above a normal
  one always blanks the overlap.
- Allow-list mode, for test runs: `p.lock().set_allow(Some(vec![n1, n2]))`. Only the parts of
  those windows that no other listed window covers are analysed. The desktop, every other app
  (the user's windows included), skyclimb's own windows and anything the engine did not list
  are masked even where they overlap an allowed window; OCR, classical detection, the detector,
  watched regions and the capture copy all honour it. `set_allow(None)` returns to normal mode.
  It relies on the engine listing every top-level window with its true z: a window it leaves
  out cannot be subtracted from an allowed one.

### Service changes

The service now runs a second thread per output, `perceive-slow-N`, for OCR and detection, with
its own copy of the display (another 8.3 MB per 1080p output). Per frame the capture thread
evaluates watched regions first, then sprites, then hands the rest over and waits for the next
frame; OCR never holds the `Perceiver` lock. The capture time of a frame is its DXGI present
time. `service::Pipeline` is the same per-display logic for replays. Nothing changes in how the
service is started or stopped. The capture loop takes its exclusion rects from the live layer,
so it no longer locks the `Perceiver` per frame.

### Reflex glue

`skyclimb-reflex` now has `perceive::StoreSensors` (src/perceive/mod.rs), a `Sensors` over the
live layer, which replaces `scene_from_store` and the `SceneFeed` publish step in
`crates/skyclimb/src/reflex_glue.rs`:

`keys::held`, `last_user_input_ms` and `local_clock` stand for whatever the engine already has
for key state, the takeover monitor and local time.

```rust
let live = perceiver.lock().unwrap().live();
let sensors = skyclimb_reflex::perceive::StoreSensors::new(live.clone(), skyclimb_reflex::perceive::EngineSense {
    pointer: Some(Box::new(|| win32::cursor_pos())),
    key: Some(Box::new(|k| Some(keys::held(k)))),          // GetAsyncKeyState
    user_input_ago_ms: Some(Box::new(move || monitor.last_user_input_ms())),
    clock: Some(Box::new(local_clock)),
});
let clock = sensors.clock();
let rt = Runtime::start(limits, Box::new(sensors), Box::new(act), Some(stop), hooks);
clock.sync(rt.clock_us());
let sub = skyclimb_reflex::perceive::connect(&live, rt.poke_handle());
// on shutdown: live.unsubscribe(sub) before dropping the runtime
```

Programs' `blob(...)`, `diff(...)` and `text(x,y,w,h)` register watched regions on first use and
drop them after 3 s without a read, so the publish call in the perceive service is no longer
needed.

### Measured on synthetic frames

- Watched regions, game replay at 60 frames per second with OCR taking 40 ms per read: capture to
  features p50 0.36 ms, max 0.67 ms (tests/latency.rs).
- Through both crates (`cargo run --release -p skyclimb-reflex --example store_sim`, 30 s per
  case, slow pass at 30 ms per read): screen change to injected input p50 0.1 ms, p90 0.2 ms over
  23 reactions. The dinosaur runner cleared 16 obstacles at up to 750 px/s; fire in the field was
  deleted 0.1 ms after the value event, egg safe; the button was clicked 0.1 ms after it became
  enabled. One dinosaur reaction came a frame later (17 ms) because the obstacle crossed the
  rule's pixel threshold one frame after the scripted trigger.
- Self-test on real DXGI frames (own window, second monitor): 0.26 ms of capture-thread work per
  frame after the copy, OCR still reads the window.

### Only a live run can show

Present-time accuracy across GPUs and with a variable refresh rate; capture-to-features on a busy
desktop with several watched regions; whether the 8 ms idle poll for newly armed regions is
fast enough; colour tolerance against real game art, scaling and HDR; how often games redraw
outside the watched region; UIA value-event rates and on-demand read cost on busy fields; and
the real input path after the reflex decides (`SendInput` to a game that reads raw input).
