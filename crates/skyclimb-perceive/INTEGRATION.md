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
  store masks them; they are never listed). Then `FeedEvent::Foreground(n)` for the foreground.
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
