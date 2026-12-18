# Wiring the settings window into the pop-up

`skyclimb-ui` is a library plus a small binary (`skyclimb-ui shots DIR`, `skyclimb-ui demo`).
The pop-up links the library and opens the window in its own process. No new process, no web view.

## Opening it

Open it on the pop-up's UI thread (the thread that runs `run_popup`'s message loop). The window
needs a message loop on its thread, and that loop already exists.

```rust
use skyclimb_ui::{open, OpenOpts, Section, Settings, Show};

let path = skyclimb_ui::settings::default_path(); // %LOCALAPPDATA%\skyclimb\voice\settings.json
let (settings, _report) = Settings::load(&path);
let mut o = OpenOpts::new(settings, Box::new(MyHost::new(/* ... */)));
o.path = Some(path);                 // the window saves after every change
o.section = Section::Microphone;     // or the one asked for ("go to safety settings")
o.show = Show::Activate;             // only on a real click, the tray, or the user's phrase
o.on_change = Box::new(move |s, fields| {
    let _ = core_tx.send(Ev::Settings(s.clone(), fields.to_vec()));
});
let handle = open(o)?;               // a second call brings the open window to the front
```

- One window per thread. `open` returns a `SettingsHandle` (`Send + Clone`) for the core thread.
- `Show::Activate` calls `SetForegroundWindow`. Windows allows that when our process had the last
  input (a click on the pill, the tray, a hotkey).
- Closing the window frees its fonts and buffers; nothing is allocated before it opens.

## Settings in and out

- In: `Settings::load(path)` never fails. It migrates old files, keeps unknown keys, resets only
  bad values, and moves an unreadable file to `settings.bad.json`. Bypass is never read back.
- Out: after each change the window writes the file (temp file, then rename) and calls
  `on_change(&settings, &[Field])`. `Field::needs_restart()` says whether the running session
  can take it now.
- Changes made elsewhere (voice "voice replies off", the tray): call
  `handle.settings_changed(new)` so the window shows them. Save them yourself with
  `settings.save(&path)`.
- Command lines: `flags::popup_args(&s)` gives `skyclimb-voice` flags that exist today;
  `flags::engine_args(&s)` gives `skyclimb serve` flags. Put the engine ones into
  `BrainConfig.server_args` before the MCP config is written; they apply at session restart.
  Settings with no flag yet (microphone, reply voice, rate, listening mode, wake phrase,
  auto-sleep, bar, startup) are read by the pop-up from `Settings` directly.
- `approvals` should go to the engine live through a paired `approvals ask|strict|bypass` pipe
  command (spec 8.5). That command does not exist yet; until it does, treat it as restart-only.
- `start_with_windows` is stored only; the host writes or removes the `HKCU\...\Run` value.
- `bar_reset` counts up on "Reset"; when it changes, forget the saved bar position.

## The Host trait

Implement `skyclimb_ui::Host` on the UI thread. Every method must return at once.

| Method | What to return |
|---|---|
| `microphones()` | cpal capture devices: endpoint id, name, is default, present |
| `meter(Some(choice))` / `meter(None)` | open or close a level-only test stream; never feeds the recogniser |
| `voices()` | `skyclimb_speak::voices()` mapped to `VoiceInfo` |
| `hotkey_status(h)` | `Ours` if `hotkey_claimed`, else `Free` if `hotkey_free`, else `Taken` |
| `memory_now()` | one line, e.g. from `bench::mem_info` |
| `about()` | version lines, model folder, log folder |
| `busy()` | a task is running (Restart now is disabled) |
| `mic_off()` | mic is off: the meter says so and opens nothing |
| `action(a)` | `RestartSession`, `OpenSoundSettings`, `PreviewVoice`, `WhatCanISay`, `Reveal(path)` |

Live values are pushed, not polled: `handle.set_level(0.0..=1.0)` at most 15 times a second
while a meter is open, `handle.host_changed()` when devices, voices or busy change (the
`IMMNotificationClient` callback is a good place). The window has no timers.

## Voice

- "open settings", "go to microphone settings": `open(...)` or `handle.go_to(Section::parse(..))`.
- "close settings": `handle.close()`.
- While a confirm row is open, pass what the local recogniser heard to `handle.spoken(text)`.
  It accepts "confirm 4 7 2" style phrases only. This path must be the user's own speech; the
  model gets no tool for it.

## What the engine must exclude (spec 13.2)

The settings window is a normal top-level window with a taskbar button, so the engine's
tool-window filter does not hide it. The engine must refuse every target that belongs to it:

- window class `SkyclimbSettings` (`window::CLASS`), and any window of the pop-up's process id;
- in `windows`, `snapshot`, `find` (also at the cursor), mouse fallback clicks, drag ends, `desk`
  and `draw`;
- `handle.raw_hwnd()` gives the handle if a direct check is easier.

The window already:

- takes clicks only from hardware (`window::real_input`, the same test as the pop-up). Posted,
  sent and `SendInput` clicks, and input carrying skyclimb's 0x5C1B signature, are dropped.
  Press and release must be real and on the same control;
- takes keys that came through the input queue and are not skyclimb's own
  (`window::key_input_ok`): keyboards, key remappers, IMEs and Windows voice typing inject keys,
  so a hardware-only test turned real typing away. Each typed character needs an accepted key
  press behind it;
- takes the user's spoken `type ...` from the pop-up (`handle.type_text`) into its focused text
  field while it is the foreground window;
- exposes no UI Automation patterns (no child windows, no providers);
- is excluded from capture (`WDA_EXCLUDEFROMCAPTURE`).

Every option is a plain toggle (the owner's decision): no confirm codes. The file is read as
saved; a version 2 file moves once to everything on, bypass and Opus.
