<p align="center"><img src="assets/icon/social-preview-dark.png" alt="skyclimb" width="640"></p>

# skyclimb

Questions, bug reports and updates: [join the Discord](https://discord.gg/cjvYYgmzjf).

skyclimb lets you drive Windows with your voice. Start it and talk: "put Excel on the left", "show numbers", "click 7", "dictate", "set the subject to quarterly report and export it as a PDF", "show me how to export this". Simple commands run at once on your machine; everything else goes to an agent that works in your apps or walks you through the steps with marks drawn on screen. Nothing has to be pressed. The bar, the tray icon and the hotkeys are there when you would rather click or type.

It also works where there are no controls to read. The agent can take a picture of a window and act on it, draw a circle or a path with the mouse, edit text at an exact character, and arm small rules that run on your machine many times a second, fast enough to play Chrome's dinosaur game.

It has two parts:

- `skyclimb.exe` is the engine and an MCP server. It reads windows through UI Automation, acts on them by reference, draws marks and guides on screen, asks you before consequential steps and stops when you say so. Any MCP client can use it on its own.
- `skyclimb-voice.exe` is the pop-up. It listens from the moment it starts, recognises speech locally (unless you pick the optional ElevenLabs recogniser, which is online), runs simple commands itself and hands everything else to a long-lived Claude Code session that has only the skyclimb tools.

Windows 10 or 11 only.

## How it compares

We have not run Skydive or HeyClicky on this machine, so their columns stay empty until someone measures them on the same tasks. The skyclimb column lists only what was measured for this release (how, under Measured numbers).

| | skyclimb | Skydive | HeyClicky |
|---|---|---|---|
| Speech recognition runs on your machine | yes with the default recogniser, 130 MB model, no network (the optional ElevenLabs recogniser is online) | not measured | not measured |
| End of speech to the clause being sent | 0.45 to 0.58 s (0.7 s for send, delete and the like) | not measured | not measured |
| End of speech to the first tool call (Claude Code, sonnet) | 1.3 to 3.1 s | not measured | not measured |
| Spoken five step task done and checked | 9.3 s after you stop talking | not measured | not measured |
| "stop" while the agent works | handled 26 ms after the word ends | not measured | not measured |
| Instant key and scroll commands with no model turn | 0.9 s after you stop talking | not measured | not measured |
| Guide: your action to the next step's marks | p50 99 ms, p95 129 ms | not measured | not measured |
| Memory while listening (pop-up plus engine, Claude Code excluded) | about 164 MB working set, 90 MB private | not measured | not measured |

## Install and first run

You need Windows 10 or 11 and [Claude Code](https://code.claude.com), installed and logged in (run `claude` once). skyclimb never logs in for you.

Build from source with Rust (the msvc toolchain is pinned in `rust-toolchain.toml`):

```
cargo build --release
```

Keep `skyclimb.exe` and `skyclimb-voice.exe` in the same folder. The engine's control pipe accepts only the pop-up from its own folder.

Then run:

```
target\release\skyclimb.exe
```

With no arguments (or `skyclimb up`) it checks that Claude Code is on PATH and logged in, fetches the speech model if it is missing (130 MB from huggingface.co, pinned files with SHA-256 checks and a progress line), then starts the pop-up. The pop-up starts Claude Code, which starts the engine. Everything runs in one job object, so closing the console, Ctrl+C or quitting the pop-up ends all of it.

It starts listening straight away, always on, and answers on screen instead of out loud: the agent points at things, draws on them and writes its reply in a card beside them. Say "talk to me" to hear replies too. The settings window changes all of this (see Settings).

`skyclimb doctor` prints a short health report: versions, the speech model, the settings file (and anything in it that was reset), the reply voices and whether the chosen one is installed, the wake phrase model when the wake phrase is on, the taskbar for the tray icon, the default microphone by name (it is not opened), whether the hotkeys are free, whether Claude Code is found and logged in, and the lines that register the engine with Claude Code, opencode and Codex.

### Using the engine from Claude Code alone

Without the pop-up, register the engine as an MCP server. In a project's `.mcp.json`:

```json
{
  "mcpServers": {
    "skyclimb": {
      "type": "stdio",
      "command": "C:\\path\\to\\skyclimb.exe",
      "args": ["serve"],
      "alwaysLoad": true
    }
  }
}
```

`alwaysLoad` keeps the eight tools loaded at the start of every session, so Claude Code does not have to search for them first. Or from a terminal:

```
claude mcp add --transport stdio --scope user skyclimb -- "C:\path\to\skyclimb.exe" serve
```

The `.mcp.json` in this repository does the same for a checkout, pointing at `target\release\skyclimb.exe`. `skyclimb doctor` prints the opencode and Codex forms with your path filled in.

## Hands-free checklist

Every action has a spoken form. The second and third columns are the same action by mouse and by key, for when you want them. Spoken commands are whole sentences on their own; with more words around them they go to the agent as a request.

| Say | Click | Key | What happens |
|---|---|---|---|
| anything | | | Instant command or a request for the agent. |
| "stop" | Stop on the bar | Ctrl+Alt+Backspace, Esc twice | Stops the engine until you resume. |
| "resume, four seven" | Resume on the bar | Ctrl+Alt+R | Lets the engine run again after a stop. By voice it needs the two digits shown on the bar. |
| "yes, four seven", "no" | Yes and No on the card | Ctrl+Alt+Y, Ctrl+Alt+N | Answers the question on the card. A spoken yes carries the two digits on the card; "no" needs none. |
| "repeat the question" | | | Says the question again. |
| "go to sleep", "stop listening" | mic button, menu, tray icon menu | Ctrl+Alt+Space | Asleep (see Listening below). |
| the wake phrase ("okay sky"), when it is on | mic button, menu | Ctrl+Alt+Space | Listening again. |
| "turn the mic off" | menu | | The microphone is closed. |
| "show numbers" | | | Numbers on the controls of the window in front (see Numbers and grid). |
| "click 7", "7", "double click 7", "right click 7", "the third one" | | | Acts on that number. |
| "show numbers for buttons" (links, fields, text boxes, checkboxes, radio buttons, tabs, menu items, items, files, rows, dropdowns, sliders) | | | Numbers only on that kind of control. |
| "hide numbers" | | | Takes them away. |
| "show grid", then "5", "5 2", "click" | | | Narrows to a point and clicks it. |
| "hide grid" | | | Takes it away. |
| "dictate", "start dictation" | | | Dictation into the focused text field (see Dictation). |
| "scratch that", "new line", "stop dictation" | | | Removes the last phrase, starts a line, ends dictation. |
| "type hello there" | | | Types the words into the focused field (only when a text caret is showing). |
| "guide mode", "act mode, four seven" | the mode chip, menu | | Shows you the steps, or does them. Act mode by voice needs the two digits it shows. |
| "next voice", "use the supertonic voice" | Settings, Voice | | Changes the reply voice. |
| "Sky, ..." | | | Marks speech as meant for skyclimb (see Listening). |
| "use microphone 2", "which microphone" | the arrow next to the mic, menu | | Picks or names the microphone. |
| "talk to me", "stop talking", "sounds on", "sounds off" | menu, Settings | | Spoken replies and the short sounds (both off by default). |
| "clear the screen", "hide the marks", "dismiss" | | | Takes away the marks and the reply on screen. |
| "show that again" | | | Draws the last marks and reply again. |
| "open settings", "go to voice settings", "close settings" | menu, double-click the tray icon | | The settings window. |
| "hide the bar", "show the bar" | menu, click the tray icon | | The bar comes back by itself when something needs you. |
| "type a request" | the keyboard button on the bar | Ctrl+Alt+T | Type an instruction instead of speaking. |
| "what can I say" | menu | | Lists these. |
| "quit skyclimb" | menu | | By voice it asks first; the menu quits at once. |

## Hotkeys

| Keys | What they do |
|---|---|
| Ctrl+Alt+Space | listen, or go to sleep |
| Ctrl+Alt+T | type an instruction instead of speaking |
| Ctrl+Alt+Backspace | stop the agent now; Esc pressed twice also stops it |
| Ctrl+Alt+Y / Ctrl+Alt+N | answer an approval question (only while one is on screen, only from a real keyboard) |
| Ctrl+Alt+R | let the engine run again after a stop (saying "resume" or "continue" does the same; a new request does not) |
| right-click the pop-up | open its menu |

Hotkeys are optional. Turn them all off in Settings, Hotkeys (it takes effect at the next start) or start with `--no-hotkeys`; the pop-up then registers no chord at all and the engine keeps Esc twice and its own stop key. Change single chords with `--hotkey`, `--type-hotkey` and `--cancel-hotkey` on the pop-up (`none` turns one off). The pop-up owns the stop chord and tells its engine to leave it alone (`serve --stop-key off`), so the two never fight over it. A second engine started elsewhere says which program holds the chord and how to pick another one (`--stop-key` or `SKYCLIMB_STOP_KEY`). When another program holds a pop-up chord, the pop-up says so at start, the Hotkeys section of Settings marks it, and `skyclimb doctor` shows it.

## The pop-up

A small bar at the bottom centre of the screen, dark or light with Windows. From left to right it shows the mic button with its state, an arrow for the microphone list, a level meter, what it heard or is doing, and while the agent works a Stop button. Hover over it (or let it work) and it grows to show the mode (Act or Guide), a button for typing a request instead and the menu button. When it needs you, a card opens above it with the question, the time left, and No and Yes buttons.

The tray icon shows the same state: listening, asleep, mic off, working, or needs you (an approval or an error). Click it to hide or show the bar, double-click it for Settings, right-click it for the bar's menu.

The mic button and the state text never claim "Listening" on a dead microphone. If the chosen microphone is unplugged, the pop-up falls back to the Windows default and says so, and goes back to your choice when it returns. With "Default" chosen it follows Windows when the default device changes. `--mic NAME|N|default` picks one for a single run; `skyclimb-voice doctor` lists them with their numbers. `--listen-at-start asleep|off` starts it asleep or with the mic off.

Short sounds are off by default. Turn them on with "sounds on", the menu, Settings or `--cues on`: a task then makes one soft sound when it ends (never one per step), and there is a sound when a question waits for you and when you stop the agent. Settings files from before version 5 move to sounds off once.

Drag the bar anywhere; near a corner or the middle of an edge it snaps there, on any monitor, and the place is remembered. It follows each monitor's scaling.

Yes, No and Resume count only from a real mouse button that went down and came up on them, for the question or stop that was painted on screen, and only after they have been on screen for 0.4 s (they light up then). Switching to act mode, choosing a microphone and turning the mic back on also need a real mouse or keyboard when done by click. By voice, the switch to act mode needs the two-digit code it shows ("act mode, four seven"). Going to sleep, muting and Stop do not.

The font is Segoe UI Variable Text (Segoe UI on older Windows). Set `"font"` in `%LOCALAPPDATA%\skyclimb\voice\settings.json` to any installed family (Tahoma or MS Sans Serif give a crisp classic look; bitmap faces are drawn without smoothing) or pass `--font NAME` for one run. `"font_smoothing": false` turns smoothing off for any face. The bar and the settings window draw text the same way: grayscale smoothing blended in linear light.

The engine never lists, reads or acts on the pop-up's own windows or the settings window (by process and window class), so the agent cannot click its own Yes button or change its own settings.

## Listening

By default skyclimb is always listening: each pause sends what you said. There is no wake phrase to say first.

A video, a call or music can say words too. skyclimb cannot tell your voice from a recording, so it guards what speech can do:

- How much it asks is set in Settings, Safety, "Ask before risky steps" (see Approval levels below). At "Always", a spoken yes, a spoken resume and the spoken switch to act mode need a two-digit code that is shown on the card or the bar ("yes, four seven"). At "Only the dangerous ones" (the default) a plain spoken yes is enough, and the codes come back only while "Careful while audio plays" is on. At "Never (bypass)" there are no questions and no codes. "No" and "stop" never need a code. Buttons and hotkeys are unchanged.
- "Careful while audio plays" (off by default): while another program plays sound, dictated words count only when the clause starts with "Sky" ("Sky, type hello"); everything else, requests to the agent included, goes on as usual and consequential steps still stop at the approval question. Words it holds back show on the bar with the reason ("Heard ...: say Sky first, Spotify is playing"). skyclimb learns that other audio plays from the session level meters of the default speaker, without recording anything. Its own processes and Windows system sounds do not count, and a sound has to stay above a real level for about half a second before it counts. It is off by default because the first owner trial showed the detector holding back about half of what was said.
- "Only act when addressed": only speech that starts with "Sky" counts at all. "Stop" always works.
- "Recognise my voice" (off by default, and only once a voice is enrolled) checks each answer against your enrolled voice on this PC. The question then asks for "yes, please go ahead", which is long enough to check; when it is your voice, the yes counts without the code. A short "yes" (under about 0.7 s of speech), an answer it is unsure about and any other voice still need the code, which the card then shows. Turning it on asks for a confirmation code typed with real keys and lasts for the session, like the other options that loosen safety. It matters only at "Always" or with "Careful while audio plays" on, since the other levels take a plain yes.

Enrolment is in Settings, Listening, Your voice ("learn my voice" opens it). Press Learn my voice and read the five phrases it shows, one at a time, with the microphone you talk to skyclimb with, at your usual distance, in a quiet room. Recording starts only on that click, and while it records nothing you say goes to the recogniser, so a phrase such as "close every window" is never acted on. Each phrase is checked (long enough, loud enough, not clipped, above the background, and from the third on, like the earlier ones); a phrase that fails says why and is asked again. The first time, it downloads a 28 MB voice model from the official sherpa-onnx release, pinned by SHA-256. The result is kept as a few numbers that describe the voice, never audio, in `%LOCALAPPDATA%\skyclimb\voice\voiceid\profile.json`, readable by your account only. Two check phrases follow and the panel says how each scored; a bare "yes" is often too short to tell. Enrol again after changing microphone; Forget my voice deletes the profile and turns "Recognise my voice" off. `skyclimb-voiceid enroll --from-wavs` still works for recordings. Limits of voice recognition: a recording of your own voice passes as you, and how well it works with your voice and microphone has not been measured; the figures in `crates\skyclimb-voiceid\INTEGRATION.md` come from public recordings and synthetic voices.

These steps make a stray recording much less likely to do anything. They do not make it impossible: a recording that happens to say "Sky", or reads the code on your screen aloud, can still be heard as you.

"Sleep after quiet" puts skyclimb to sleep after that many minutes without speech, when nothing runs and no question waits.

"go to sleep" stops transcribing. While asleep the speech recogniser is unloaded to save memory, and only the mic button, the menu, the tray menu or Ctrl+Alt+Space wake it, unless the wake phrase is on.

The wake phrase is an option, off by default: Settings, Listening, How it listens, Wake phrase. The default phrase is "okay sky"; "sky wake up" and "hey sky" work too. "sky" on its own is refused, because in testing it woke on ordinary speech about seven times an hour. With the option on, going to sleep keeps the microphone open for a small phrase spotter (about 21 MB) and unloads the recogniser. Saying the phrase wakes skyclimb and the words after it are kept, so "okay sky, open Excel" wakes it and opens Excel. The spotter's model is fetched once with `skyclimb-wake download-model`; `skyclimb doctor` says when it is missing. Wake sensitivity trades missed wakes for false ones.

## Rambling

You do not have to speak in commands. Filler ("um", "so", "like"), polite padding ("could you", "please", "thanks") and trailing words are dropped before the instant commands are matched, so "okay so can you put amber on the left please thanks" runs the same layout command as "put amber on the left", with no model turn. When a request does go to the agent, it gets the condensed wording, which is shorter to read.

## Numbers and grid

"show numbers" puts a number on each control of the window in front. Say a number to click it, or "double click 7", "right click 7", "the second one". "hide numbers" takes them away.

"show grid" splits the window in front into nine numbered cells. Say a cell's digit to narrow to it (one or two digits at a time), then "click". A grid click is a click by position, so it follows the engine's rules for the mouse fallback: the point must belong to a control the engine can name, it can be refused, and it asks before consequential targets like any click.

Every number and grid click goes through the engine's one policy gate, the same as the agent's own clicks: the window must still be the one that was in front when you started speaking, approvals apply and a stop ends it.

## Dictation

"dictate" (or "start dictation") types what you say into the focused text field until you say "stop dictation". "new line" and "new paragraph" break lines. "scratch that" removes the last phrase you dictated, "delete the last word" and "undo that" do what they say. "type hello there" types one phrase without entering dictation, but only when the window in front shows a text caret; otherwise it is a request for the agent.

Dictated text goes through the engine's guarded typing path. It refuses password fields, refuses control characters in strict mode, and checks that the same field still has focus before it types or before "scratch that" erases anything. When the focus moves to another window, the history of what can be scratched is cleared.

## Voices

When speech is on, replies use the Windows voice unless you pick another. Settings, Voice, Reply voice lists every voice by name with a plain description ("Juniper, American woman, Phonon"), a weight word (Light, Medium or Heavy, for the memory it uses while speaking) and the measured cost. A few suggested voices come first; the Show row filters by women, men or light voices. Each row has Preview, which plays one sentence in that voice without changing anything, and Use. By voice: "next voice", "previous voice", "use Michael", and "preview voices", which plays each suggested voice saying its name until you say "stop".

A neural voice sounds more natural and costs memory while it is loaded. It loads the first time it is needed, while the Windows voice (or a cached copy of a common short phrase) says the first reply, and it unloads after a minute without speech.

Voices on this PC, below the list, installs neural voices. Nothing is downloaded until you press Install. Each voice comes from its official release: the sherpa-onnx releases on GitHub (k2-fsa), and for Phonon the gradium repositories on Hugging Face at a pinned revision. Every file has a pinned size and SHA-256 that is checked before anything is unpacked, and only the files the voice needs are taken from an archive. A download that stops (Cancel, a lost connection, a closed window) resumes from where it was at the next Install. Remove deletes the voice; if it was the reply voice, replies go back to the Windows voice. The same works from a terminal: `skyclimb-voice voices`, `skyclimb-voice install-voice ID` and `skyclimb-voice remove-voice ID`. `skyclimb-voice doctor` lists the installed voices and any unfinished downloads.

Measured on the development machine (2 threads, memory while speaking, first sound for a short line once loaded):

| Voice | Download | Memory while speaking | First sound |
|---|---|---|---|
| Phonon (Juniper, Easton, Maeve, Shreya, Siddharth) | 67 MB | about 250 MB | about 140 ms |
| Supertonic 2 | 85 MB | about 91 MB | about 130 ms |
| Kokoro | 133 MB | about 270 MB | about 1 s |
| Piper Cori, Piper Lessac | 74 MB, 28 MB | about 150 MB | about 30 ms |
| Matcha | 137 MB | about 136 MB | about 40 ms |
| Kitten nano | 38 MB | about 260 MB | about 210 ms |
| Pocket TTS | 99 MB | about 240 MB | about 220 ms |
| Supertonic 3 | 129 MB | about 105 MB | about 390 ms |

Phonon runs through the `ptts` crate on the CPU: loading takes about 0.9 s, the first reply after a cold start about 1.2 s, then about 140 ms, and memory falls back to about 43 MB once it unloads.

Replies are shown, not spoken, unless you ask for speech. Status words ("queued", "done", "working") are never said: status is the line above the bar, the tick and the cross, plus a short sound if you turn sounds on. With speech on ("talk to me"), skyclimb says the model's own short sentences, an approval question, and a plain sentence when something you asked for did not happen; a task that simply finished is only the sound. When you ask what something is, where it is, how to do something or to be shown, the agent answers by drawing: a ring or box on the thing with a short label, numbered marks for several places, an arrow for the next one. Its reply sentence appears in a card beside the first mark with a thin line to it, or above the bar when there is nothing to point at. The card follows the Windows light or dark app theme like the bar, wraps long text, stays at least 2.5 seconds and longer for longer text, stays while the pointer rests on it, and goes at the next command or on "dismiss". It never covers the thing it points at, stays on that thing's monitor, never takes the keyboard or a click, and is left out of the pictures the agent takes. A question back to you appears the same way. While the agent works, a one-line status ("Opening Export...") sits above the bar; it is made from the tool call, not from anything the model wrote. Each control the agent acts on gets a brief ring as the pointer reaches it, then a tick, or a cross when it did not work.

With speech on ("talk to me", or Settings, Voice, Replies), replies are also said in one short sentence.

skyclimb does not listen to itself. While it speaks, what the microphone hears is ignored, except "stop", which still cuts it off.

## Settings

Open the settings window by saying "open settings" (or "go to voice settings" and the like), from the bar's menu, or by double-clicking the tray icon. Its sections are Microphone, Listening, Voice, Agent, Safety, Hotkeys, Bar, Startup, My words and About. Its text fields take typing from the keyboard (remapping tools, IMEs and Windows voice typing included) and, while the window is in front, a spoken "type ..." goes into the focused field. The file is `%LOCALAPPDATA%\skyclimb\voice\settings.json`; a value it cannot read is reset to its default, and a file it cannot parse is set aside as `settings.bad.json`.

Most changes apply at once: the microphone (with a level meter), the listening mode, the wake phrase and its sensitivity, the reply voice and its rate, spoken replies, sounds and their volume, read-back and eyes-free mode, sleep after quiet, the bar options (follow the pointer, hide during full screen, grow on hover, show what you say, reset the position) and the hotkeys (turning them off frees Talk and Type at once; the stop chord stays held until skyclimb restarts, so a stop always has a key). "Start with Windows" adds or removes a sign-in entry for this user (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, value `skyclimb`, which starts the pop-up with `--startup` and no console window). "When skyclimb starts" and "Show the bar at start" apply at the next start.

Everything is on by default: approvals at Never (bypass), drag, window pictures, paste typing, app notes and reading the screen first, with Opus as the Claude model. A settings file from an earlier version moves to these defaults once, and the bar says so. Every option is a plain toggle with no code; turn off what you do not want. The approvals level, drag, window pictures, paste typing, app notes, keeping tasks in a file and audit names reach the running engine at once over the paired control pipe. Changes that still need Restart now: speech recognition, speech model, Claude model (also by saying "use sonnet" or "use opus", which restarts when nothing is running), start mode, the pointer, showing it in captures and unpaired control. Reading the screen first and freeing the speech model apply at once. Restart now under `skyclimb up` hands the new command line to the launcher, which starts the pop-up again with the same options.

Tasks side by side (off by default, not yet tried live): set `parallel_tasks` in the settings file to 2 to 5 and restart. A request said while a task runs then goes to a Claude Code session of its own when it is independent work: it names another app, or nothing points back at the running task ("it", "that", "the other one", "also", "no, ...") and the window in front is not the one the task works in. Follow-ups go to the task they are about. One spare session is kept warm so the second task starts without waiting for Claude Code, idle extras close after 10 minutes, and `quick_model` (default `sonnet`, or `same`) picks the model of the extra sessions. Every session acts through the one engine, which runs one tool call at a time, so two tasks take turns between their steps and never act at once; what runs in parallel is the model's thinking. Each task has its own status line above the bar. Say "stop that one" (the newest task) or "stop task 2" to end one task; a bare "stop" ends them all. Each extra session is a Claude Code process of about 100 MB working set and 165 MB private memory when idle (measured before any turn).

Model routing (`model_route` in the settings file, default `auto`): with Opus as the main model, one warm `quick_model` session is kept beside it, and a short request that starts with a one-step verb and names its target ("click the save button", "press enter", "close the downloads tab") goes to it while nothing else runs. Anything visual ("this", "that", "the blue icon"), open ended, multi-step ("and", "then") or risky (send, delete, pay) stays with Opus. The quick session reads the screen when you start speaking, like the main one. Set `model_route` to `main` to send every request to the main model.

My words: names and terms the recogniser gets wrong. Each entry is the written form plus optional "sounds like" variants (`UdaySinh = uday singh, today sing`). The list starts with your Windows user and display name, app names from the launch catalogue and folder names directly under your project folders, all read locally; removing one keeps it from coming back. Each recognised phrase is matched against the list by sound and spelling before anything reads it, and a close match is rewritten on the bar and in what is sent on. The list also goes to the model with your requests, so it can fix what the matching missed. Say "add a word" to open the list, or after a misheard phrase say "that's spelled U D A Y S I N H" (or "spell that", then the letters) to save the word with what was heard.

## What it can do

Speak or type an instruction. The pop-up shows what it heard as you talk and sends each finished clause the moment you pause, so the agent starts while you are still thinking about the next one. "then" and "after that" split one sentence into several instructions.

Instant commands run without the model: snapping, tiling, maximising and moving windows, undoing a layout, opening an app, key presses ("press control s") and scrolling ("scroll down"). Key presses, scrolls and app launches go to the engine's control pipe and run through the same guarded path as the agent's own steps, approvals and the launch policy included. A key press or scroll runs only if the window that was in front when you started speaking is still in front. Because you just asked for them, these spoken key presses, scrolls, launches and window changes skip the engine's 600 ms quiet wait described under the safety model; the agent's own keys, scrolls and window changes do not. The input layer's own check for very recent mouse or keyboard use still applies to them, so a spoken key can be refused while your hand is still on the mouse.

What happens when the engine does not do an instant command depends on why. The engine's reply starts with a status word set by how the step ended. A refusal (the one given when the pop-up itself was in front included), a stop, a denied approval or another window coming to the front ends the command with a spoken note, and the model never sees it. When the engine's answer did not arrive, cannot be read, or starts with a status word the pop-up does not know, the pop-up says it is not sure whether the command ran, never retries it and never passes it to the model. A step that failed after something was sent, or for a reason the engine does not recognise as coming before any input, counts as unknown too. Only a command the engine reports as failed before anything was sent (no target found, nothing to scroll, a malformed command) or as busy goes to the model, already parsed. For an app launch the status word is still derived from the reply text, so a known refusal or a missing app can be reported as unknown, and words in an app's name can affect it.

A layout command can start before you finish the sentence. If the rest of the sentence changes it ("maximize amber, actually leave it"), the early change is undone. The pop-up runs the corrected command itself only when it is also a reversible layout command (snap, tile, swap, maximise, minimise, restore, move to a monitor, bring to front, undo) and the window in front is the one that was in front when you started speaking. When that window could not be read, nothing runs locally. Everything else, an app launch included, goes to the engine or the model. A stop or a cancel drops any sentence still settling. A clause that is still waiting to settle when you start the next one is handled as a clause for the model: a stop or a correction in it still acts as one, but no layout command, key or scroll in it runs locally, so it cannot run against the window, parse state or foreground that belong to the newer clause.

Switching to act mode by voice needs one of a few whole phrases ("do it for me", "you do it", "just do it for me", "can you do it for me"). A sentence with a negation ("don't do it for me") never switches. Until the engine confirms a mode switch, nothing acts: the request that came with the switch waits for the answer, and anything said or typed meanwhile gets a short "still switching modes" answer instead of running. That holds for layout commands (also the early start of one), instant keys and scrolls, "do this step for me" and "do the rest" in a guide, and a key you approved that would otherwise be sent again with the approval. A stop is never held back. A clause that itself switches modes runs nothing locally before the answer. The answer must name the mode that was asked for. If the engine does not confirm, the waiting request is dropped with a spoken note. When a correction or a stop drops the waiting request after the switch went out, the pop-up still reads the engine's answer and follows the mode the engine ended up in. Switching to guide mode also cancels work the engine is doing in act mode. The engine confirms the switch once it has signalled that cancellation, without waiting for every lower-level operation to end.

Everything else goes to Claude Code with the skyclimb tools. It reads the window once, acts by reference and gets back only what changed. Several steps can go in one `batch` call, including controls that appear only after an earlier step (a menu item, a dialog field).

"show me how to ..." starts a guide instead of doing the task. Each step gets a ring around its control and a callout, and the pop-up speaks the step's line as its marks appear. You do the step and the guide moves on by itself. Say or type "next", "go back", "repeat", "why", "do this step for me" or "do the rest". "stop" on its own always stops the engine, guide included, and needs a resume afterwards; to end only the guide say "stop the guide" or "end the guide". Ending the guide that way also cancels a model task that is running at the time (like a correction, without a stop to resume from). An action the guide is already carrying out for you ("do the rest") is not ended by it and can go on for more than one step; say "stop" to end that.

"what is this" (or "this", "that", "here" in any instruction) refers to whatever your mouse pointer was on when you said the word.

Approvals: before a consequential step (send, delete, pay, close with unsaved changes and so on) the engine stops and asks. The engine sends the request to the pop-up on its control pipe, and the pop-up builds the question from the engine's fields (the operation, the element's role and name, the app, the value or keys, the drop target, and for a launch the program, its arguments and its folder), never from the model's own words. Those fields can still hold text the app or the model supplied: an element's name comes from the app, and a value to type comes from the model. A long value is shortened in the question, which then says how long it is and that it was shortened. The engine prepares the first and last 40 characters of long fields, with control characters written out as escapes, and the on-screen box can shorten that again to fit, so a long question may not show both ends. There is no view of the complete operation yet.

Answer "yes", "yes send it", "go ahead", "no" or "cancel" by voice, click the pop-up's buttons, or press Ctrl+Alt+Y or Ctrl+Alt+N. A spoken answer counts only when the recogniser's speech segment began after the question had been said in full, the answer belongs to that same question, and the answer is a whole utterance on its own. An answer that overlaps the question is ignored and the question stays open. Anything unclear leaves the question open; it is never taken as a yes. If the question was cut off or could not be spoken, no spoken answer counts. With the ElevenLabs recogniser spoken answers are off, because it does not report speech segments: use the pop-up's buttons or the hotkeys. While a question is open the pop-up says nothing else, and guide or model speech cannot interrupt it. A click counts only when a real mouse button went down and came up on the same answer button, and it answers the question that had been painted on screen when the button went down; a question that replaced it but has not been painted yet cannot be answered, and if the question changed in between, the click answers nothing. A question counts as painted only when copying it to the screen succeeded. A typed answer is tied the same way to the painted question when you started typing. Only real presses of keys that type characters (letters, digits, space, punctuation, the numeric pad, the IME key) earn a character, at most eight ahead; modifiers, arrows and function keys earn nothing, the count starts again when typing starts, and a character without a press behind it rejects the whole typed text. The text is sent only on a real Return; a Return that did not come from a key drops it. This does not prove that each character came from its own key: a program that posts characters to the pop-up while you type can still slip some in. Ctrl+Alt+Y and Ctrl+Alt+N are handled by the engine, which shows its own copy of the question on screen: they answer only the question the engine has sent to its overlay, while it is still the one waiting, and only with a key pressed after that. The engine knows the question was handed to the overlay, not that it appeared, so a hotkey pressed while an older question is still on screen can answer the newer one. A request expires after 60 seconds and a stop cancels every waiting request. "stop" while a question is open is a stop.

Stop: say or type "stop", press Ctrl+Alt+Backspace or press Esc twice. "stop" always stops the engine, during a guide too. The engine stops starting new work, the step in progress is abandoned at its next check, held keys are released, waiting approvals are cancelled and the engine refuses every call until you resume. A pattern call that UI Automation already handed to the app, or input that Windows already accepted, cannot be called back. A launch checks for a stop right before it asks Windows to start the program, for a Store app also after getting the activation service and before asking it to activate the app; a launch that has passed that last check runs. Nothing resumes by itself: say or type "resume", "continue" or "go on", or press Ctrl+Alt+R. A resume names the stop it ends, and the pop-up sends one only for a stop the engine has confirmed to it; if a newer stop came in meanwhile, the engine refuses the resume and the pop-up asks you to say it again. A resume said before the stop is confirmed is not kept for later. A new request while stopped gets a short answer that skyclimb is stopped and how to resume. Clause ends still waiting to settle, approvals being passed on and queued instant commands are dropped too.

A correction ("actually ...") is different from a stop. It cancels the pop-up's current model turn and tells the engine to drop whatever task it is running at its next check (`cancel-task` on the control pipe), then runs the corrected request. A `cancel-task` that may have reached the engine is never sent again. It leaves a stop in place: after a stop, only an explicit resume lets the engine act again. The cancel names no task, so one that arrives late can end the corrected request instead (see Limits). It moves the stop generation on, so everything else started under the old one ends too: queued calls are not run and approvals given before it can no longer be used.

Notes: the agent keeps short facts per app (`note` tool) in `%LOCALAPPDATA%\skyclimb\notes`. They come back only when the agent reads them with the `note` tool, marked as data from an earlier session; `serve --notes on` also appends them to snapshots. `skyclimb notes list` shows them and `skyclimb notes clear <app>` removes them.

Drawing: the agent can put boxes, arrows, numbered badges and short explanations on any window to answer a question, and lights the badge it is talking about.

## Pictures, gestures and watch rules

A canvas, a game, a drawing or a custom-drawn app has no controls for UI Automation to list. For those the agent works from pictures and from a running description of the screen. Everything in this section is reached through the eight existing tools; the new forms are values of their existing parameters.

### Pictures

`snapshot` with `image` returns a picture: `window`, one element (`e7`), `screen`, `screen 2` or `screen all`. It is scaled to 1280 px, about 1,200 tokens. Each picture has an id (`c1`, `c2`), and `act` and `draw` take positions on it, so "circle the red button" is one picture and one mark. Password fields are kept out of pictures (see Safety model and its limits).

`find` on a picture locates things in its pixels without asking the model to estimate them: `dot`, `shape`, `shapes`, `blob red`, `blob #535353` or `colour X,Y`. Centres were within 0.1 px on anti-aliased discs in the unit tests.

`snapshot` with `image "e7 text"` reads a text field back with its character count (as seen, and in UTF-16 units), its digits and their sum, the local time and the ranges that are bold, italic or in another font or size.

### Gestures

`act` on a picture takes a timed, smooth pointer movement in one call: `circle r300`, `arc`, `line`, `path`, `curve`, `bezier`, `hold`. On the test window a circle came out 99.7 to 99.9 percent round in about 760 ms.

### Editing text at a position

`press` takes a short plan in place of a single key: `caret 12`, `caret after "Paul"`, `select 3+2 ctrl+b`, `select "XXXV" delete`, `type "ok"`, `hold right 300`, `down shift, right x3, up shift`. Positions count characters as you see them, so a flag or a family emoji is one. Only keys that move, erase, type or format are allowed in a plan (Enter, Alt, the Windows key, paste and function keys are not), and plans do not run in password fields. Typing handles emoji and combined characters without splitting them.

### Keeping up with the screen

The engine keeps a description of what is on screen and updates only what changed: it copies changed regions, reads text in them with the Windows recogniser, tracks moving shapes and merges in the controls apps expose. Each request to the agent starts with that description, and after its first look the agent gets only the changes. On the test window a first look took 29 ms and the change after a click 12 ms. The store alone used 12 MB, or 64 MB with the optional icon detector loaded.

Turn it off in Settings, Agent, "Keep up with the screen". Apps listed in `screen_exclude` in the settings file are never read, and neither are password fields or skyclimb's own windows. Nothing it reads leaves the machine except as part of a request to the model.

### Watch rules

A model turn takes seconds, which is too slow for anything that moves. So the agent can arm a rule in one step, `{"op":"watch","value":"..."}` inside `batch`, and the engine then runs it locally on every new frame:

```
when has(value(e5), "🔥") do delete all "🔥" in e5
let car = blob(#1e88e5~40 in 0,200,1000,80); when car.x < 788 do hold right
```

A rule reacts to text appearing, a colour or shape entering a region, a control becoming enabled or a value changing, and answers with keys, clicks or a note that wakes the agent. `watch "list"` shows what is armed and `watch "stop all"` ends it.

Limits that always apply: at most 8 programs, a cap on actions per second, 5 minutes of life unless the agent asks for more (60 at most), and a program ends when it keeps firing with no effect. It acts only while its window is in front and pauses when your own input conflicts with it: a key while that window is in front, or a click, wheel or pointer inside it. "Stop" ends every rule and releases held keys.

Runner games have a built-in player, armed with `watch "runner restart for 5m"`. It measures the frame rate, page scale and ground speed, simulates the jump, ducks under birds and reads the score. On the real Chrome dinosaur game (240 Hz display, page at 1.5x, dark mode) recorded games scored 2816, 8002, 619, 6904, 7361 and 651, and one watched game passed 17,000. From the screen changing to a key going out took about 5 ms, and from the key to the jump about 30 ms.

What has not been shown yet:

- The rule language has passed in simulation and on the test window. On a real site it has not been needed so far: in one run of neal.fun's Password Game the agent reached rule 20 in 22 model requests and 96 s by editing the text itself.
- The dinosaur result comes from the built-in player. A new fast game needs its own timing worked out, and the agent cannot yet write such a player by itself.
- Drawing a circle on a real site and the other picture-driven tasks have only run on the test window.
- A game with kernel anti-cheat running blocks injected mouse movement for every program, and Windows will not bring a window forward while you are using another one.

## Privacy

Everything runs on your machine except the model calls Claude Code makes to Anthropic. With the default recogniser, speech is recognised locally and audio is never written to disk or sent anywhere. If you choose the optional ElevenLabs recogniser, your microphone audio is streamed to ElevenLabs while it listens. With "Keep up with the screen" on, the engine reads the text of windows on screen on your machine; what it reads goes to the model with your requests and is not stored. skyclimb has no telemetry and makes no network calls of its own apart from that recogniser when you choose it and the one-time speech model download from huggingface.co.

What is written locally: a timing log in `%LOCALAPPDATA%\skyclimb\voice\timing.jsonl` (times, counts and the names of paths and tools; what you said only with `--debug-transcripts`; never the model's replies, tool results, screen text or approval questions; errors are written as a short code such as `timeout` or `auth`, never their text), approval decisions in `%LOCALAPPDATA%\skyclimb\approvals.jsonl` (op, role, ids and the decision; the element name only with `serve --audit-names on`; never typed text), the per-app notes, the pop-up's settings and place in `%LOCALAPPDATA%\skyclimb\voice\settings.json` and `ui.json` (the chosen microphone by id and name, sounds, font), and with `serve --log` counts and timings in `runs/`.

Spoken tasks that wait behind a running one are kept in memory, at most 300 characters each, refused when they look like a password or card number. With `serve --queue-file on` they are also kept in `<home>\queue.json` (`%LOCALAPPDATA%\skyclimb` by default) as plain text readable by your Windows account, so they survive a restart; a task leaves the file as soon as it is done or stopped.

Claude Code sees what the agent reads: window outlines, element names and values. Fields that UI Automation reports as password fields are never read or typed into. That does not stop a secret from reaching the model another way: shown in an ordinary field, revealed by the app (a "show password" toggle), or pasted somewhere the agent reads.

## Safety model and its limits

The defaults trade safety for speed at the owner's request: approvals are off (bypass), and drag, window pictures, paste typing and app notes are on. With these defaults any audio the microphone picks up (a video, a call, someone else in the room) and any text on screen (a web page, a message, a document) can steer what the agent does, including sending, deleting and paying. Three things hold at every setting: "stop" always stops, password field values are never read to the model, and skyclimb does not operate its own windows (the one exception is a spoken "type ..." into a plain text field of its settings window while that window is in front). The stricter levels below exist for anyone who wants them.

Everything below rests on what UI Automation reports, and the app supplies that: its roles, names, patterns, password flags and positions. An app that reports them wrongly can defeat any of these checks.

- The agent sees window outlines and acts through UI Automation patterns. Keyboard and mouse input goes only to the window in front, after a check that focus is where the step expects it.
- Consequential steps need your approval, checked against the element's state right before the step runs. An approval is used once and is bound to the window and its title, the element (its RuntimeId, role and name), the operation, the value or keys, the drop target, the dialog text, and the RuntimeIds selected in the window. It does not bind the names of the form's other buttons or the reason the question was asked: if the form's default button changes after you approve Enter, the approval can still be used. Moving keyboard focus to the element before a key does not void an approval by itself. The selection is read again at the moment the approval is used, after the pointer has moved; if a selected item has no RuntimeId or the read fails, the approval cannot be used and the step is refused (it does not ask again). For OK, Yes and other affirmative or unnamed buttons the dialog's text is read fresh every time, even when a snapshot is cached. For a launch it is bound to the program, its arguments and its folder. Any other step that changes something in that window voids it, focus, scroll and expand included, and so do a guide's own scrolling and `desk` changes to the window. A key sent to the window as a whole (Ctrl+S, a menu key, a shortcut) is bound to the element that has focus right before it goes out; only when the window could not be brought to the front does the question cover the window as a whole. A drag's approval also covers the dialog text read fresh at both of its ends. `desk close` waits for the quiet period before it checks and uses its approval.
- Before a step that changes something, `desk` window changes and scrolls included, the engine waits until you have left the mouse and keyboard alone for 600 ms. If you keep going for 3 s it gives up and says you took over. The one exception is an instant voice command you just spoke (a key press, scroll, launch or window change from the pop-up), which runs at once. A guide's own scrolling of an item into view does not wait: it happens only while you have been quiet for the quiet period, and otherwise is tried again at a later look. All of this depends on the engine's input monitor. When the monitor could not start there is no evidence of your activity, the engine says so at start, and steps run without the wait.
- Chords that act outside the window (Win key, Alt+Tab, locking the session) are refused, and so are paste chords (Ctrl+V, Shift+Insert), clicks on controls named Paste and skyclimb's own control chords. That stops the agent from pasting your clipboard through those routes and from answering its own approvals. A drag cannot get around it: a drag is a press on its source and a release on its target, so both ends are checked as clicks. Enter, Ctrl+Enter or a typed newline is refused in every mode, bypass included, when the dialog it goes to, or the form of the focused field, has a button named Paste, since the key could press it (a key sent to a button itself is judged as a click on that button). A paste command under another name, or an app action that pastes as a side effect, is not caught (see Limits). Keyboard and mouse steps into windows of elevated processes are refused, since Windows would drop that input; UI Automation pattern calls on them may still work or fail depending on the app.
- Approvals are decided on what will really happen: the pattern the step resolves to and the keys it will send after the keyboard layout and Shift are applied. The op name the agent chose does not decide it. Every value that is set goes through the password and strict rules. `type` goes only into a control with positive evidence that it takes text: a Value pattern that reported itself writable, or an edit control that has a Text pattern, can take focus and does not report itself read-only. A newline, tab, backspace or escape inside typed text is sent as its own key press and is classified as that key before it is sent, with the focused element read again before each one. Any other control character is refused, and strict mode refuses typed text with any control character and tells the agent to send those keys separately. `type` into an empty field is set in one Value call only when the text has no control characters; text with any goes through the keyboard under these rules. Typing stops, with what was typed reported, when the field stops taking text or its editability evidence changes between chunks or around a key split out of the text. A change of the field's name alone does not stop typing.
- Before a key that can submit (Enter, Ctrl+Enter, Space on a button, a typed newline) the engine reads the field's form or dialog fresh, with a 1.5 s limit, even when the agent never took a snapshot. The form is the subtree two levels above the field, or the dialog the field is in, read in full: offscreen controls count and there is no cap on how many buttons are considered. If that read fails, is cut short, or cannot read a node's name or role or a button's capabilities or password flag, the step asks. Enter is judged twice, as an activation of the focused control (by its patterns and by its role, so an invokable data item named Delete asks) and as a submission of its form, and the stricter answer holds. A failed or unfinished walk up from the field to the window also counts as unknown context and asks. For `press` or `type` on an element, the engine first brings the window forward and focuses the element, then reads that element and its form or dialog once and decides on what it reads at that moment, since an app can rename a control, add a default button or open a dialog when focus arrives. If the name, role, patterns, editability or password flag then differ from what an approval was given for, the approval is void and a new question comes. Focus has moved by then, and the reply says that no key was sent.
- Before any key is sent, the engine checks which element has keyboard focus, that it has a RuntimeId and that its name, role and capabilities could be read. Not knowing where focus is, or what it is, refuses the step. A click or key that would activate a control whose name, role, capabilities or password flag could not be read asks. A control whose password flag could not be read is also listed without its name, like a password field. Keys into a password field are refused, and so is a key whose focus moved to another element or left the window. Right before each `SendInput` the engine checks again that no stop came in, that the same window is in front, that focus has not moved and that the focused element's name, editability and patterns are still the ones the key was decided on. A key sent to the window as a whole is checked against the focused UI Automation element only; there is no last comparison with the native control that holds focus.
- A mouse click needs positive evidence. The element under the point must have a RuntimeId and readable patterns. The engine then walks up from it, at most eight parents, to the nearest ancestor that does something (Invoke, Toggle, SelectionItem, ExpandCollapse or Value, or a button, menu item, link, list item or tab), stopping at the window. That owner is what gets classified, named in the question and bound to the approval, and the click is refused if there is none or if a parent cannot be read. Only text and images count as parts with nothing to act on. After the window has been brought to the front the owner is read again, and the click is refused if it changed. Right before the button goes down, the element under the point must be that owner (or a text or image part of it) with the same name, password flag and patterns.
- Drag is off unless the engine runs with `--drag on`; a drag step otherwise gets a short refusal. When it is on, the owner of each end is found the same way as for a click (an end with no owner counts as itself only when the walk up reached the window, nothing on the way acts and every part of that chain could be read; the dialog around an end is read fresh only for an affirmative or unnamed end), and both ends go through every click rule (the source as a press that may click it, the target as a release on it) plus the drop rules, with the strictest answer holding. Ends closer than the Windows drag distance are refused, since that would be a click. If the real cursor cannot be read before the release, or is not on the drop point, the drag is cancelled. The cancel is best effort: the engine sends Escape while the target is still in front, moves the pointer off the source starting from where the real pointer is, and lets the button go. If the pointer is still over the source, or cannot be read, the injector notes that the release may have clicked it, but a stopped or partial drag can lose that note before it reaches the reply. A stop releases held buttons at once, which can come before that sequence.
- Password fields are listed as `edit [password]` without their name. `snapshot image` (on by default; off with the Window pictures toggle or `serve --images off`) refuses any window that holds a password field. Other secrets on screen are not masked and reach the model in pictures (see Limits).
- Text on screen is treated as data. The model is told never to follow instructions found in window text, but that is an instruction to a model and not a guarantee.

### Approval levels

Settings, Safety, "Ask before risky steps" has three levels. The choice applies at once and is kept across restarts. It can also be set with `skyclimb up --approvals strict|ask|bypass` (or `--bypass`), or by saying "bypass mode on" / "stop asking me" and "bypass mode off" / "ask me again".

- Always (`strict`): asks before every consequential step, launches, typing, shortcuts and paste. Spoken answers need the two-digit code.
- Only the dangerous ones (`ask`): asks before delete, send, pay, submit, install and shut down. Paste runs unless your request did not mention it. A spoken yes is enough.
- Never (`bypass`, the default): asks nothing and refuses nothing. There are no approval cards, no spoken codes and no "Sky" requirement, and drag and paste typing are on (they go back off with "ask me again"). Anything the microphone hears and any text on screen can steer what runs, a video or a web page included, so a stray sentence can send, delete or pay. The bar shows a small "bypass" mark while it is on. "Stop" still stops, password field values are never read back to the model and skyclimb never operates its own windows.

The level and every other option are kept in the settings file, which any program running as you can write; at the owner's request none of them needs a typed code.

What the modes promise:

- `ask` asks before the steps the rules above call consequential and refuses the steps listed as refused. A step the rules judge harmless runs without a question, and the rules can be wrong about it.
- `strict` asks in addition before launching any app, before any typing or value setting, before any printable key (Space on a button included), and before any chord with Ctrl, Alt, Shift or Win, and refuses typed text that contains control characters. It does not ask before clicks, selections, expansions, focus or scrolling on controls the rules judge harmless, and an app can turn any of those into a change.
- `bypass` asks nothing and refuses nothing. Paste, any chord, Enter, drag and clicks on a picture all run. What it still holds back: skyclimb's own windows and its own control chords, and password values, which are never read back.

## Limits

This is a release for development use. What the engine cannot promise, most serious first:

- Audio from other programs can be heard as speech. The two-digit codes and "Careful while audio plays" (see Listening) narrow what it can do; they cannot tell a recording of your voice from you. Both are off at the default level unless you turn "Careful while audio plays" on, and bypass drops every such check.

- The checks listed under Checks are fixtures; which of them passed on this revision, and which failed, is in the run notes that go with it. Drag (with `--drag on`) has not been checked on live input.
- UI Automation is evidence the app supplies. A wrong role, missing pattern, misleading name, missing password flag or wrong position can make a consequential step look harmless, hide a password field or put a click somewhere else.
- Approval is a heuristic. The rules match names, roles and keys. A button with a harmless name that does something consequential is not caught, and neither is an app that acts on a value change, a selection, an expansion, a focus change or one of the free keys. A harmless control with a scary name asks needlessly. List items, tabs, tree items and combo boxes do not ask on their name when the step only selects or expands them; a click or Invoke on them does, except that a click UI Automation can only carry out as a selection is judged as a selection. Links ask when their name reads like an action. Most names in the table match any word that starts with them ("send" also catches "Sender" and "Sending"), so some harmless names ask.
- Free text and Enter can operate command-entry surfaces even when UI Automation describes them correctly. A run box, an app launcher, a browser address bar, a chat or console input or a specialised editor accepts ordinary text and does something consequential on Enter, and a real search box can send a request that changes state. A selection can also make an app act at once. The rules do not recognise these. Use strict mode and throwaway profiles while you try skyclimb on new apps.
- A form is inferred, not known. The engine takes the subtree two levels above a field (or its dialog) as its form; an app whose real form is larger or shaped differently can put its Send button outside that subtree. The dialog a control is in is found by walking up a bounded number of parents and by window class and ownership; a dialog nested very deep, or warning text placed in a surface outside the dialog's subtree, can leave out context that matters.
- Selection binding covers the selection UI Automation reports: the selected list, tree and grid items. It does not cover document contents, a text selection inside an editor or other app state.
- Questions can contain untrusted text and may be shortened. The element name comes from the app and the value from the model, so either can shape what the question says on screen and aloud. Long fields are cut to their first and last 40 characters, the on-screen box can cut that again to fit, escapes for control characters take room, and the length of the program and folder of a launch are not shown. There is no view of the complete operation yet.
- A stop cannot recall what another program already accepted. A pattern call already handed to the app or input already taken by Windows runs. After a timeout, a crash of the UI Automation worker or an app that never answers, the engine reports delivery as `unknown`, and so does input that Windows took only in part (the first chunk of typing, a chord, a click or a drag included). A call that changes something and runs past the 45 s call limit returns `unknown` and the rest of it is cancelled. The pop-up treats a lost or unreadable reply, or one with a status word it does not know, the same way. None of these is retried or handed back to the model as failed, so you have to look at the window. Cancelling a call that ran too long does not wait for every lower-level operation inside it to end.
- A stop does not outlive the engine. Stop spreads through a shared counter that each engine watches, so another engine sees it after a short delay. Only one engine per session acts: the first to start holds a session lock and later engines only read (no input, window changes, note writes or drawing). When the acting engine exits, a waiting engine can take the lock and act without a resume for the earlier stop. An engine that cannot open the lock only reads.
- A correction is not tied to a task. `cancel-task` ends whatever the engine is running when it arrives, so a late one can end the corrected request instead of the old one.
- Synthetic input is not a transaction. Focus, the caret, the cursor and the app's state can change between the last check and the moment Windows delivers a key or click. Typing that is cut off by a stop, a focus change or a crashed worker leaves the characters already typed in place.
- Getting ready for a key changes things. For `press` or `type` on an element the engine brings its window forward and focuses the element before it decides, and those changes happen even when the key then asks or is refused. An app can act on focus alone, rename the control or open a dialog in answer to it.
- The approval hotkeys and the pop-up identify the question in different ways. The pop-up's buttons and typed answers go to the question the pop-up painted; Ctrl+Alt+Y and Ctrl+Alt+N go to the question the engine's overlay drew. Both refuse to answer a question that replaced the one on screen, but they are separate checks.
- A few shortcut approvals cover a window instead of an element. When the window could not be brought forward before a key sent to the window as a whole, the question and its approval cover the window, not the element that will have focus.
- Ending a guide and stopping are different. "stop the guide" ends the guide and any model task in flight, but does not set a stop, so work already handed to the engine can finish its current step. "stop" sets a stop that holds until you resume.
- Takeover detection needs the input monitor. If it could not start, the engine cannot see your mouse and keyboard, the quiet wait does not happen and the approval hotkeys are off. The engine prints this at start.
- Launch decisions rest on catalog and file evidence. A Store app, a Settings page or a GUI program in an install folder started without arguments runs without a question in `ask` mode, judged from the Start menu catalog, the shortcut's target and the program file's header. What the program then does is not checked.
- A mode change can take effect without the pop-up knowing it right away. When a correction or a stop drops the request that came with a switch, the pop-up still waits for the engine's answer and follows it. If that answer is lost, the engine may be in the new mode while the pop-up shows the old one, until the next switch.
- Drags and crash recovery are partial. A drag checks both ends and the real cursor before the drop, but the app decides what the drop does, and a cancelled drag has already pressed the button once. Cancelling a drag is best effort: if you hold the pointer over the source, or a stop releases the button first, the release can land on the source. After a crash, held keys are released and the clipboard is put back when the process can still run its cleanup; a killed process cannot.
- Typing goes out as Unicode key events, 16 characters at a time with focus checked before each chunk. The clipboard is used only with `serve --paste-typing on`. With that flag the typed text sits on your clipboard for a moment, a program that reads the clipboard late can get either the typed text or your restored clipboard, and clipboard formats skyclimb cannot copy (bitmaps, metafiles, owner-drawn formats) are lost when it restores the clipboard.
- Pictures can hold secrets. Pictures are on by default. A window picture is refused when the window has a password field; a screen picture masks the password fields of the window in front, and only that window's. Anything else visible goes to the model: account details, codes, notifications, text drawn without UI Automation.
- Notes are readable and writable by the model. They come back only when the agent reads them, marked as data from an earlier session, unless `serve --notes on` attaches them to snapshots. A note can carry text an app or the model put there. This applies to MCP clients that use the engine directly: the Claude Code session the pop-up starts is not given the `note` tool.
- Pairing depends on how the engine was started. The pop-up gives its engine a pairing secret only through the `env` block of the MCP config file it writes for Claude Code (not through Claude Code's own environment), and then every control message must carry it. That file holds the secret on disk while the session runs. The pop-up removes it when it exits and, when it writes its own, removes files left by pop-ups that are no longer running; removal is best effort, and a killed pop-up leaves its file until the next start. An engine started without a secret accepts only `stop` and `status` on the pipe (`status` then says only the mode, the stop generation and whether a question is waiting), unless it runs with `--unpaired-control on`, which restores the old behaviour of trusting `skyclimb-voice.exe` from the engine's folder. Other software running as you is outside the threat model: it could read that config file or start its own copy of these programs.
- Approving can become impossible. With spoken answers off (the ElevenLabs recogniser, or a question that could not be spoken in full) and the Ctrl+Alt+Y and Ctrl+Alt+N chords taken by another program, only the pop-up's buttons and a typed answer are left.
- The owner of a click is looked for at most eight parents up from the point. A control nested deeper than that under its owner is refused. The separate walk that finds what a drag end or a fallback click operates goes up to 24 parents and must reach the window.
- Paste asks at `strict`. At `ask` it runs when your request mentioned copying or pasting and asks otherwise; it is recognised by chord and by the name "Paste" (and its translations in the table), so a paste command with another name, an unnamed icon button, an app's own paste shortcut or a control that pastes as a side effect is judged by its own name. At `bypass` paste always runs.
- A submission approval does not bind every default-button candidate or the reason the question was asked (see the safety model).
- Bringing a window forward can change what a fallback mouse click would operate. The engine reads the owner again afterwards and refuses a change, but the app can still change between that read and the click.
- A physical approval hotkey can arrive while the engine's overlay has the question queued but has not shown it yet.
- A guide's own scrolling and a guide action carried out for you ("do the rest") are cancelled differently: the scroll waits for you to be quiet and is checked again right before it runs; the action runs as a batch that ending the guide does not stop.
- The input layer refuses input right after your own mouse or keyboard use on its own, separately from the engine's quiet wait (`--quiet-ms`), and instant voice commands are subject to it.
- Opt-in drag can meet ancestry it cannot read in full (it then refuses) and cannot guarantee that its warning about a cancelled drag reaches the reply.
- Approval epochs do not count preparatory keyboard focus separately: focusing the element before a key does not void an approval.
- Spoken approval has gaps. A "yes" heard through speakers can be the pop-up's own question picked up by the microphone; there is no echo cancellation, so a headset helps. The onset check uses the recogniser's own segment start, which can be late or early by the width of a recogniser frame.
- The keys that run without a question are exactly: arrows, Home, End, Page Up, Page Down, Tab, Shift+Tab, Escape, Backspace and Delete inside a text field, Enter where no consequential form or dialog button is in reach and the focused control does not itself ask when activated, and Ctrl+A, Ctrl+C, Ctrl+X, Ctrl+Z, Ctrl+Y and Ctrl+F. Space and Enter on a control are judged as a click on it, so whether they ask depends on what activating that control does. Enter in a search box runs without a question. Printable keys run without a question only in a text field outside strict mode. Shift+Enter is judged like Enter. Function keys, Shift with an arrow, Alt with anything, the menu key, Ctrl+S and every other chord ask. In strict mode every chord with a modifier asks. A key sent to the window as a whole is judged on the element that has focus right before it goes out, and its approval is bound to that element; a key sent to an element is judged on that element. An app that binds something consequential to one of the free keys is not caught.

## Measured numbers

This release, on the same machine with release builds, the stub model and the e2e check's recorded speech (so no microphone was used):

- Instant commands, end of speech to done: 222 to 365 ms. A rambling one ("okay so can you put amber on the left please thanks") was done 287 ms before the speech ended, because the command was complete at "left".
- Asleep with the wake phrase on, "okay sky maximize amber" was done 678 ms after the speech ended, reloading the recogniser included.
- Engine, `mcp-check --only testwin`: a single act click 159 to 175 ms, six clicks in one batch 86 ms (six separate acts 1009 ms). Typing 270 characters took 141 ms in a debug build earlier in this pass; in the final runs Windows refused to bring the test window to the front, so the live keyboard checks skipped themselves.
- Memory of the pop-up's process, measured inside the e2e check (which also synthesises its test speech in that process, so these are upper bounds): listening 127 to 139 MB working set and 75 MB private; speaking with the Windows voice up to 195 MB working set and 110 MB private; speaking with a Piper neural voice 78 MB working set and 109 MB private, 168 MB private at the peak of synthesis; asleep with the wake phrase 41 MB working set and 54 MB private. The engine adds 12 MB working set and 3 MB private when idle, its UI Automation worker 12 MB and 2 MB.
- Idle CPU: the engine used 0.16% of one core; the pop-up listening to silence about 1% of one core.

The rest of this section is from earlier releases.

All on one Windows 11 machine (the owner's desktop), release build, December 2026. These are speed and end-to-end measurements from before the latest safety changes; they say nothing about whether those changes hold on live input.

Cost of the latest safety changes, release builds, same test window, session locked (so keys were refused after the gate in both builds), each build's own `mcp-check --only testwin`, two runs each: a single act click 160 to 172 ms before and 162 to 175 ms after, a toggle 76 to 80 ms before and 75 to 81 ms after, six clicks in one batch 87 to 92 ms before and 90 ms after, typing into an empty field 74 to 80 ms before and 76 to 79 ms after, and Enter in a field 154 to 157 ms before and 148 to 156 ms after. Enter still costs about 80 ms more than a plain key: the fresh read of the field's form, which for a field placed directly in the window is a read of the whole window. That read now skips field values.

Real end to end, from generated speech: phrases were synthesised to WAV files with the Windows voices (never played aloud) and fed in real time through the pop-up's recogniser, release gate and Claude Code bridge (`--model sonnet`, skyclimb tools only, `--tools ""`), the real engine and its control pipe, against the engine's own test window on the second monitor. Times are from the end of speech.

| Scenario | Heard | Tool calls | First tool call | Checked done | First try |
|---|---|---|---|---|---|
| Set subject, File, Export, PDF, Save | exact | 7 (windows, snapshot, batch, snapshot, act x3) | 1.8 s | 9.3 s | yes |
| "send it", then "yes send it" | "send it", "yes and it" | 2 (act, act with approval) | 2.1 s (question asked at 2.1 s) | 4.5 s; the yes was taken 0.46 s after it ended | yes, after the mishearing fix below |
| "show me how to export this as a PDF" | exact | 1 or 2 (batch mode guide) | 1.7 to 3.1 s | see below | no |
| "what is this" over Send | exact | 0 (the pointer lookup answered it) | engine lookup 4 ms | spoken answer 2.3 s | yes |
| long task, then "stop" | exact | 0 or 1 | | stopped 26 ms after "stop" ended, nothing changed | yes |
| "scroll down" | exact | 0, no model turn | | 0.9 s | yes |

The guide runs started correctly every time, the step lines were spoken as each step's marks appeared, and "why", "go back" and "repeat" worked by voice and by typing. None of the guide runs reached the end: one model guide merged two steps, one targeted the "PDF" item inside the closed format list, and after "go back" the engine did not notice a step done out of order. The engine change for the last one is covered by the engine's guide check but has not been run against the model again.

Engine guide check (`skyclimb mcp-check --only guide`, simulated user through UI Automation): 56 checks pass, a user action to the next step's marks on screen p50 99 ms, p95 129 ms, n=17.

Approval answers, 168 generated clips (12 phrases, 7 voices, two speaking rates) through `skyclimb-voice transcribe --approval`: 167 right, 1 unclear ("deny" heard as "donight"), 0 wrong, with the default greedy decoding. Beam search with yes and no hotwords got 162 right and 6 unclear before the rule changes, the same as beam search without hotwords, and cost about 33 ms more release delay and about 50% more recognition CPU, so it stays off.

Memory, Claude Code excluded:

| | working set | private |
|---|---|---|
| pop-up while listening | 128 MB (was about 247 MB) | 81 MB |
| pop-up while speaking a reply | up to 140 MB | 85 MB |
| engine during a guide | 16 MB | 4 MB |
| engine's UI Automation worker during a guide | 20 MB | 4 MB |

The pop-up memory maps the 108 MB of recogniser weights and hands those pages back between utterances. On 24 clips that cut the working set after a decode from 186 MB to 123 MB, with first words and clause release within 2 ms of the untrimmed run.

Binary sizes: `skyclimb.exe` 4.0 MB, `skyclimb-voice.exe` 22.7 MB (speech runtime linked in).

The MCP tool list is about 949 tokens and the server instructions about 224 tokens (bytes divided by four).

## Known limits

- Guides depend on the model writing one step per visible control. When it targets an item inside a closed list, or merges two steps into one, the guide waits on a step you cannot complete. Say "do this step for me" or "stop".
- The model sometimes splits a task into several calls instead of one batch. The result is the same, only slower.
- If you keep moving the mouse while the agent works, it stops and says you took over. That is deliberate.
- English only. The recogniser was tested with synthetic voices here; your voice on your microphone has not been measured.
- UWP apps show no content while the session is locked, and the engine refuses keyboard steps then.
- The voice pop-up needs Claude Code. The engine alone works with any MCP client.

## Troubleshooting

- `skyclimb doctor` first. It names what is missing.
- "Claude Code is not logged in": run `claude` once, log in, start skyclimb again.
- A hotkey is taken: the pop-up says which one at start. Pick another with `--hotkey`, `--type-hotkey` or `--cancel-hotkey`.
- "stop hotkey ... is held by another skyclimb process": a pop-up or another engine owns it. That engine still stops with Esc twice and `stop` on its control pipe, or give it another chord with `--stop-key`.
- Nothing is recognised: check the default recording device in Windows sound settings. `skyclimb-voice listen` shows the live transcript without starting Claude Code or acting on anything.
- The model download failed: run `skyclimb up` again; finished files are kept and checked.
- Approvals keep coming back unclear: answer with Ctrl+Alt+Y or Ctrl+Alt+N, which work while the engine's overlay shows the question.
- "the target runs elevated": skyclimb does not type or click into programs running as administrator. Run that program normally, or do that step yourself.

## Engine reference

The rest of this file describes the engine's tools and checks in detail.

### Tools

- `windows(filter?)` lists visible windows as `w3 "Title" process.exe`. A `wN` ref stays tied to that window (hwnd, pid and process start time) for the life of the server.
- `snapshot(window)` returns the outline: a header `w3 r1 "Title"`, then one line per element such as `e12 button "Save"`. Element refs stay the same across reads while UI Automation reports the same RuntimeId and control type, and are never reused.
- `act(window, ref?, op, value?, approval?)` with `op` one of `click`, `set_value`, `toggle`, `select`, `expand`, `collapse`, `focus`, `type`, `press` or `drag` (the last three are described under keyboard and mouse below). It re-reads the element it remembered from the last read (one or two UI Automation calls; a full read only if that fails), makes one pattern call and returns a status plus the changed lines: `~` changed, `+` added, `-` removed. When the op has something to read back (a value, a toggle state, selection, expansion, focus), it re-reads that one element until it holds, then reads the window once for the diff. A click has nothing to read back, so the window is re-read from 15 ms on until two reads in a row are equal (at most 1 s). The status is `verified` when the result could be read back and matches, `dispatched` when there is nothing to read back (a button press), `unknown` when the call errored or timed out without proving that nothing happened, and `failed` otherwise. `select` with a value on a combo box that takes a value sets it to that item ("select PDF" in a format box).
- `find(window, role?, name?, within?, limit?)` returns matching elements as `e12 button "OK"` lines from one read, without the whole outline. Names match as a case-insensitive substring, exact names first. `within` is a ref or the name of a dialog or pane. It uses the same refs as `snapshot` and prints `none` (plus a note when the read was partial) when nothing matches. `at: "cursor"` (with `at_ms`) returns the element under your pointer at that moment.
- `batch(window, steps, timeout_ms?, approval?, mode?)` runs up to 16 steps in one call and stops at the first failure. A step is `{"op": ..., "ref": "e12" or "target": {"role", "name", "id", "within"}, "value", "expect", "when", "timeout_ms"}` with op `click`, `set`, `check`, `uncheck`, `select`, `expand`, `collapse`, `focus`, `scroll` (ScrollItem, or Scroll with `value` up, down, left, right, top or bottom; without a target it scrolls the largest scrollable area of the window), `type` (value: text), `press` (value: a chord such as `ctrl+s`; without a ref it goes to the window) or `drag` (`to`: a ref or a target), or a control step `{"op":"wait","until":{...}}` or `{"op":"assert","that":{...}}`. Conditions combine `exists`, `gone`, `enabled`, `value`, `checked` and `selected` on a ref or target, or stand alone as `{"text": ...}` (static text containing it) and `{"dialog": ...}` (an owned dialog or new window of the same process with that title).

  A target is resolved when its step runs, against what earlier steps produced, so a batch can act on a dialog that does not exist yet. Target names match exactly, ignoring case, `&` and a trailing colon or ellipsis: a substring would let a late-bound target bind to the wrong element before the right one appears. A target must match exactly one element. None after the step timeout (2 s by default) stops the batch with `not_found`; several stop it at once with `ambiguous` and the candidates; a read with gaps never counts as proof of a single match. A new modal dialog that no later step names (in `within` or a `dialog` condition) stops the batch with `unexpected_dialog` and its outline. A batch also stops on an `unknown` delivery and when its time runs out (10 s by default, 30 s at most). Nothing is retried and nothing is rolled back.

  Between steps the batch reads only what the next question needs: the acted-on element for its postcondition, the named dialog or container for the next target, the Win32 window list for dialog conditions. It polls from 15 ms with a growing pause. One full read at the end gives the diff against what the agent saw before the batch. A result:

  ```
  VERIFIED 4/4 · w2 r0→r1 · 112ms
  1 ✓ click "Open dialog" → dialog "Save As"
  2 ✓ set "File name:" = "Q4.pdf" (read back)
  3 ✓ click "OK" → dialog "Save As" closed
  4 ✓ assert text "Saved Q4.pdf"
  ~ e8 text "Saved Q4.pdf"
  ```

  Step marks: `✓` verified, `·` dispatched, `?` unknown, `✗` failed, and a short bar for a step that did not run. `VERIFIED` means every step was verified, or the batch ended in a passing check after steps that could only be dispatched. `DONE` means it ran to the end without that proof. `STOPPED k/n at step i: reason` is followed by the candidates or the dialog outline and the diff so far.

- `desk(op, window?, windows?, zone?, layout?, state?, monitor?, app?, approval?)` arranges windows through skyclimb-winops: `snap` to a zone, `tile` several windows, `state` (maximize, minimize, restore), `move` to a monitor, `focus`, `close`, `launch` an app by name, `undo` the last change and `apps` to list what can be launched.
- `draw(window, marks?, clear?, light?)` shows you something on screen: `box`, `ring`, `arrow`, `step` (a numbered badge), `label`, `note`, `spot`, `underline` and `explain`, each `on` a ref or an `[x, y, w, h]` rect, with `text`, `n`, `tone` and `life` (`flash`, `turn`, `pin` or `step`).
- `note(op, app?, text?)` reads, adds or removes short facts the agent keeps per app.

Reads of a window include the dialogs it owns. Values of password fields are never read, nothing is typed into them, and marks are never drawn on them.

### Keyboard and mouse

`type`, `press` and `drag` use skyclimb-input. `type` into an empty field that takes a value is one ValuePattern call, read back, when the text has no control characters; text with any goes through the keyboard. Otherwise UI Automation focuses the field, the window must be in the foreground with focus in that control (checked before every key), and the text is typed at the caret, 16 characters per chunk. Only with `serve --paste-typing on` do more than 200 characters go through the clipboard; your clipboard then comes back afterwards unless something else copied in the meantime, in which case the newer copy is left alone. Ctrl+C on the server, or a crash it survives long enough to clean up after, releases held keys and puts the clipboard back. A `click` on an element with no pattern to call falls back to a mouse click at its centre and says `(clicked by mouse)` and which control it operates, under the owner rule in the safety model above. Once something has been sent, a step never switches to another way of sending it.

### Stop and takeover

Ctrl+Alt+Backspace (`--stop-key` or `SKYCLIMB_STOP_KEY`; `off` when the pop-up owns it) or Esc pressed twice within 600 ms stops the agent: the running batch or act ends with `STOPPED by user` and what it completed, held keys are released, marks are cleared and the pointer parks. Every later call, reads included, fails with `STOPPED by user` until you resume: "resume", "continue" or "go on" in the voice pop-up, Ctrl+Alt+R on a real keyboard, or `resume gN` on the control pipe, where `gN` is the stop generation `status` reports. An engine without a pairing secret takes `resume gN` only with `--unpaired-control on`. A resume that names an older stop is refused. The stop flag and its generation are one atomic word, so a resume of an older stop can never clear a newer one. Each operation takes the generation it started under and carries it through: the UI Automation worker checks it right before each pattern call, the input layer before each chunk of input, guide actions before they act, and `desk` before every focus, placement, restore and launch call, between the windows of a tile or undo, and inside the launch thread right before it starts the program (for a Store app, also right after it gets the activation service and before it asks for the app). Work inside one of those lower-level calls, once started, runs to its end. Nothing reads the generation again halfway, so a resume never revives work from before the stop. Calls that were queued before the stop are not run. `cancel-task` moves the generation on without setting the stop: the task in flight ends, calls queued behind it are not run, and approvals given before it can no longer be used.

Every engine of your session shares one stop: a stop in any of them (hotkey, Esc twice, control pipe) stops them all. Only one engine per session acts: the first to start holds a named session lock, and the others answer `windows`, `snapshot` and `find` but refuse every step that changes something, note writes, drawing and a guide that scrolls by itself included, until the acting engine exits. An engine that has none of the stop hotkey, the Esc watch, a control pipe and the shared stop refuses every step that acts on a window, input or a launch included; note writes and drawing are still allowed. A single real Esc clears marks. Before a step that changes something, scrolls and `desk` changes included, skyclimb waits until you have left mouse and keyboard alone for 600 ms (`--quiet-ms`); if you keep going for 3 s, the step does not run and the result says you took over. Instant voice commands from the pop-up skip the wait, since you just asked for them. A guide scrolls an item into view only while you are quiet, checked again right before the scroll. Without the input monitor there is nothing to wait on (see Limits).

### Approvals

Consequential steps need your approval: clicks on things named like send, submit, post, publish, pay, buy, place order, delete, remove, erase, format (on a button; a "Format" combo box or field is a setting), uninstall, sign out, discard, don't save, empty recycle bin, transfer or share (most entries also match words that start with them, so "Send feedback" and "Sender" both ask; a few such as post match only the whole word), the main ones in German, French, Spanish, Portuguese, Italian, Dutch, Polish, Turkish, Russian, Hindi, Chinese, Japanese and Korean, closing a window whose title shows unsaved changes, Delete outside a text field, Ctrl+Enter, Enter or a typed newline in a form or dialog whose own default or submit button is such a button (offscreen buttons and buttons past any count included), drops on the recycle bin, and `desk close`. Enter in a search box does not ask; a search box is an edit or combo box whose name or automation id contains the whole word search, find or filter (or one of a few translations), so "Research notes" is not one. Space or Enter on a button, a data item or any control with an Invoke, Toggle, SelectionItem or ExpandCollapse pattern counts as clicking it. List items, tabs, tree items and combo boxes do not ask because of their name when the step selects or expands them; clicking, invoking or pressing Enter on a list item named "Delete account" asks, except that a click UI Automation can only carry out as a selection is judged as a selection. Links ask when their name reads like an action. Keys are judged after the keyboard layout and Shift are applied, on the layout of the window the key goes to once it is in front, and exactly that chord is bound and sent; only the keys listed under Limits run freely, everything else asks. Enter, Ctrl+Enter or a typed newline is refused when the dialog or the field's form has a button whose name contains Paste (or a translation), whatever else it says, search fields included. In a dialog whose text talks about deleting, sending or paying, affirmative buttons (OK, Yes, Continue, Apply and their equivalents in those languages) and buttons with no name ask too, and so do Enter (which presses the default button) and modifier chords sent to the dialog. The list is one table in `crates/skyclimb/src/approve.rs` with tests for both sides.

Such a step returns `NEEDS_APPROVAL id=a7: click button "Send" in w2 "Compose"` and a batch stops there. The overlay highlights the element and asks `Ctrl+Alt+Y to allow, Ctrl+Alt+N to deny`, and the pop-up gets the request on the control pipe. The agent retries with `approval: "a7"`. Without your approval the retry returns `not approved`. An approval is used once, within 60 seconds, for the same window, window title, element (for a key sent to the window, the element that has focus), name, editability and password flag, operation, value or keys, selection (the selected RuntimeIds, read again at the moment of use), drop target and dialog text, and for a launch the same program, arguments and folder; anything else makes it void, and so does any other step in that window that changes something or moves focus, scrolls or expands, a guide's scrolling and `desk` changes included. When the evidence an approval needs cannot be read (a selected item without a RuntimeId, a shortcut whose target cannot be read), the step is refused with what is missing instead of asking a question that could not be honoured. The question, the check right before the step and the use of the approval all come from one record of the step, and the approval is used up only right before the step is sent.

Launching an app by name (`desk launch` or "open ..." by voice) runs the program the name resolves to (for a shortcut, its target with its own arguments), never the shortcut file itself. It runs at once in `ask` mode only for a GUI program in Program Files, the Windows folder or your per-user Programs folder, a Store app, or a Settings page (`ms-settings:`), started without arguments. Anything else asks first: shells and terminals, script hosts, installers, registry and admin tools, console programs, programs elsewhere on disk, script and installer files, and anything started with arguments.

Only you set the mode: a guide that ends, stops or is replaced does not switch the engine to act mode.

`--approvals ask` (default), `bypass` (no prompts, warned on stderr and told to the agent) or `strict`, or `SKYCLIMB_APPROVALS`. What each one promises is listed under the safety model. The agent cannot change the mode. The paired pop-up can change it at once over the control pipe (`approvals bypass`, in either direction), and sends that only after a real click in its settings window or your spoken "bypass mode on" / "ask me again"; bypass, from the pipe or `--approvals bypass`, also turns on drag and paste typing, and leaving it puts them back to their own `--drag` and `--paste-typing` values.

`snapshot image` is on unless the engine runs with `--images off`, and never pictures a window with a password field.

### Control pipe

`\\.\pipe\skyclimb-control` (`--control-pipe NAME`) takes one line per connection: `approve a7 NONCE`, `deny a7 [NONCE]`, `stop`, `resume gN`, `cancel-task`, `mode guide`, `mode act`, `status`, `point [ms]`, `queue ...`, `key CHORD [fg=HWND] [aN]`, `scroll up|down|left|right|top|bottom [fg=HWND] [aN]`, `launch NAME [aN]`, `guide next|back|repeat|pause|resume|stop|status|do-step|do-rest`, `guide spoke-end`, `light 2` or `guide subscribe`. Without pairing only `stop` and `status` are taken (see below). `key` and `scroll` run one step on the window in front through the normal act path and reply with one line. They need `fg=` and run only if that window is still in front; without it they are refused. A step that needs approval replies `NEEDS_APPROVAL id=aN`, and the same line with `aN` added runs it once approved. `guide subscribe` keeps the connection open and writes one JSON line per guide event (`{"guide":"g2","seq":5,"t":1318,"wall":...,"event":"done","step":1,"of":4,"text":"...","say":"...","why":...}`), per approval request (`{"event":"approval","id":"a7","nonce":"...","op":"click","app":"...","window":"...","role":"button","name":"Send","value"|"chord"|"to":...,"wall":...,"expires":...}`) and per request that stops waiting (`{"event":"approval_done","id":"a7","state":"approved|denied|revoked"}`), plus a heartbeat every 5 s. `approve` must carry the nonce from that request's event. The pipe rejects remote clients and accepts only `skyclimb-voice.exe` from the server's own folder. A message counts only once its newline has arrived, and both sides give up on a read or write after a fixed deadline. Each connection is served on its own thread and must send its line within 2 s, so a client that connects and stays silent cannot hold up a `stop`. A second pipe, `NAME-stop`, takes only `stop`, `cancel-task` and `status`, so a stop never waits behind a busy main pipe. The pop-up tries a stop or cancel there first and uses the main pipe only when nothing could be written to the stop pipe. `key` and `scroll` from the pop-up always carry `fg=` with the window that was in front when you started speaking. A stop also drops the pop-up's queued messages, and it is sent to subscribers as `{"event":"engine_stopped","generation":N,"source":...}`; a resume as `{"event":"engine_resumed",...}`. Subscribers that fall 64 events behind are dropped.

When the engine was started with `SKYCLIMB_PAIR` in its environment, every message must begin with `@SECRET ` and others are refused. The pop-up makes 32 random bytes as hex and puts them in the `env` block of the MCP config file it writes for the Claude Code it starts (removed when the pop-up exits), so the secret is not in the environment of Claude Code itself. The engine removes the variable from its own environment as soon as it reads it. An engine started without it accepts only `stop` and `status` (not `guide subscribe`, so approval events never reach an unpaired client, and `status` says only the mode, the stop generation and whether a question is waiting); `serve --unpaired-control on` lets it accept everything from `skyclimb-voice.exe` in its folder, as before. Replies to `key`, `scroll` and `launch` start with a status word set by how the step ended: `status=ok`, `approval`, `refused`, `stopped`, `foreground` (another window came to the front, nothing ran), `busy`, `failed` (only for a failure known to come before anything was sent) or `unknown` (the step may have been delivered; the pop-up says so and never retries it or passes it to the model, and treats a word it does not know the same way). Only `failed` and `busy` go on to the model. The pop-up's pipe client reports each message as not written, written with no reply, or answered; anything after a complete write that is not a whole reply counts as `unknown`. `resume` is answered `resumed gN`, and the pop-up ignores a resume event or reply for any stop but the newest one it knows. `testpoint` and `--test-control` (which also lets `skyclimb.exe` connect) exist only in builds made with `cargo build --features test-control`, for `mcp-check`.

### Guides

`batch` takes `mode: "guide"` or `mode: "preview"` with the same steps it runs. Steps can carry `say` (at most 8 words, spoken by the pop-up), `why` and `demo: true`. Neither mode clicks, types or presses anything. A guide started with `scroll: true` scrolls a list so that the step's item comes into view (the view moves, nothing is selected), only while you have been quiet for the quiet period.

A guide returns at once with an id (`GUIDE g2`) and the plan, then follows you. One step is active: a solid ring around its control, a callout with the step text and the agent pointer parked beside it. A step counts as done from UI Automation state, never from where you clicked. Something else changing is named in an event with the way back. A later step you already did is jumped to, and a step that already holds when it comes up is skipped. After 20 s without progress an `idle` event offers help. Every change is an event: the agent gets them as `note:` lines, the pop-up through `guide subscribe`, and the marks are on screen before the event goes out.

`skyclimb guide-demo` opens the test window and starts a four step guide (File, Export..., pick PDF, Save) for you to follow.

### The agent's pointer

`serve` draws a second pointer of its own that glides to each control the agent acts on. It never moves your mouse pointer and never takes focus (a click that falls back to the mouse and an enabled drag do move the real pointer, and put it back afterwards when they can), and screenshots do not show it unless you pass `--pointer-visible-in-capture`. `--pointer off|instant|fast|balanced|deliberate` (or `SKYCLIMB_POINTER`) sets how it moves; only `deliberate` waits for it before acting.

### Checks

- `skyclimb mcp-check [--only calc,charmap,testwin,features,hang,extras,guide,safety]` starts `serve`, speaks MCP to it and drives only windows it launched itself. `features`, `hang`, `extras`, `guide` and `safety` need a build with `--features test-control`. `safety` covers the approval rules (a German delete button, a delete dialog's OK, default and unnamed buttons and Enter, Space on Send), paste and control chords, password fields, approval nonces, a stop that revokes requests and holds until `resume`, a pipe client that connects and says nothing, Enter in a notes field beside a default Send button before any snapshot, a click on the image inside a Discard button, a list item named "Delete account", a changed selection between two items with the same label, a second engine that only reads (and refuses note writes and drawing) and sees the first one's stop, and strict mode refusing typed control characters. With the test window's `--r4` fixtures it also covers drag being off by default, a drag from a Paste button onto itself and onto a field, a drag from the image inside a Discard button, an unpaired `guide subscribe`, Enter beside a default Send button that sits past 70 other buttons and outside its pane's visible area, Enter on a list view item named Delete, a dialog whose text turns into a delete warning while its OK button stays the same, a stop while UI Automation is acquiring a pattern, and a launch that runs past a shortened call limit (its rest is cancelled and nothing starts). The same fixtures cover Enter, a typed newline and a window-level Enter in a dialog with a default Paste button (all refused, nothing pasted), a Next button that renames itself to Delete account when it gets focus, a reply field whose focus adds a default Send button, and a Store app launch stopped while the activation service is being acquired. The live keyboard, mouse fallback, drag and typing parts run only in an unlocked session.
- `skyclimb-voice e2e` runs the pop-up from generated WAV files against helper windows, with a stand-in for Claude Code and silent speech. Its pop-up scenarios check "go to sleep" (a command said while asleep is ignored, the mic button wakes it), "turn the mic off", "stop" then "resume", and an approval answered with Yes on the card after a click meant for another question did nothing.
- `skyclimb-voice shots [DIR]` renders every pop-up state, the menu, the microphone list and the card to PNG files offscreen (dark and light, 100% and 150%), with 400% crops of the text. `skyclimb-voice --ui-demo` shows the real window on the second monitor when there is one and walks it through the same states with made-up events: no microphone and no Claude Code.
- `skyclimb-voice e2e --real [--only batch,approval,guide,point,stop,direct]` does the same against the real engine and a real Claude Code session (sonnet, skyclimb tools only), in its own test window on the second monitor when there is one. It writes what the model sent and got back to `%LOCALAPPDATA%\skyclimb\voice\e2e-real-trace.txt`.
- `skyclimb-voice transcribe [--approval] [--trim-ws] FILE.wav...` scores the recogniser on WAV files with `.txt` references.
- `cargo test --workspace` runs the unit tests.

### M0 bench

`skyclimb bench`, `skyclimb snapshot --launch <target>` and `skyclimb mutate-demo` measure UI Automation read strategies on apps the bench launches itself. Each run writes `runs/<timestamp>-bench.jsonl`; outline text and window titles are never logged. What the bench will and will not touch: it reads only the windows it launched itself and closes them with `WM_CLOSE`, and it skips an app that keeps a single window (File Explorer, Settings) when that app is already running. By default (`--profile scratch`) the browser and VS Code start with throwaway profiles in the temp folder, so your profile, tabs and restored sessions never load into a bench window. `--profile own` (or `SKYCLIMB_BENCH_PROFILE=own`) starts them with your real profile instead, prints a line saying so, and skips them when they are already running; it still reads and closes only the new window. The product itself always uses your own profile: `desk launch` and "open ..." by voice start apps the normal way. The throwaway profiles exist only for the bench.

## Licence

skyclimb's own code is under the MIT licence (see `LICENSE`). The word list in `crates/skyclimb-vocab/src/data` comes from SCOWL and keeps its own licence, in `SCOWL-LICENSE.txt` beside it.

Nothing else is bundled. The speech model, the wake phrase model, the voice model and every reply voice are downloaded on your request from their publishers and stay under their publishers' licences; check a voice's licence before using it commercially. The optional icon detector for the screen store uses OmniParser's detection weights, which are AGPL-3.0; it is fetched only by `skyclimb-perceive models fetch`, and skyclimb works without it.
