# skyclimb

skyclimb is an MCP server that lets an agent drive the Windows desktop through a text outline of a window built from UI Automation. The agent reads a window once, acts on elements by ref and gets back only the lines that changed. The same binary also holds the M0 latency bench.

## MCP server

Build it, then open Claude Code in this folder:

```
cargo build --release
claude
```

`.mcp.json` at the repo root registers the server as `skyclimb`. It runs `target\release\skyclimb.exe serve`, and Claude Code asks you to approve it the first time. To register it in another project, run `claude mcp add skyclimb -- E:\path\to\skyclimb.exe serve`.

Tools:

- `windows(filter?)` lists visible windows as `w3 "Title" process.exe`. A `wN` ref stays tied to that window (hwnd, pid and process start time) for the life of the server.
- `snapshot(window)` returns the outline: a header `w3 r1 "Title"`, then one line per element such as `e12 button "Save"`. Element refs stay the same across reads while UI Automation reports the same RuntimeId and control type, and are never reused.
- `act(window, ref, op, value?)` with `op` one of `click`, `set_value`, `toggle`, `select`, `expand`, `collapse`, `focus`. It reads the window again to find the element, makes one UI Automation pattern call, waits up to 1 s for the window to settle and returns a status plus the changed lines: `~` changed, `+` added, `-` removed. The status is `verified` when the result could be read back and matches, `dispatched` when there is nothing to read back (a button press), `unknown` when the call errored or timed out without proving that nothing happened, and `failed` otherwise.

The server never moves the mouse or sends keystrokes. Values of password fields are never read. It makes no network calls and writes nothing unless you start it with `serve --log`, which writes counts and timings (no window text) to `runs/`.

### The agent's pointer

So you can watch what the agent does, `serve` draws a second pointer of its own. It glides to each control the agent acts on, shows the control's name beside it and shows a short ring when it clicks. Your own mouse pointer does not move, the pointer never takes focus, and by default screenshots and screen recordings do not show it. It fades out after 3 s with nothing to do. Nothing is drawn, and no window or thread is created, until the first `act`.

Apart from starting up on the first `act` (about 40 ms, never more than 500 ms), the pointer does not slow the agent down. It starts moving as soon as `act` is called, the action is sent as soon as the element is found again, whether the pointer has arrived or not, and the click ring plays when the pointer gets there. Only `deliberate` waits for the pointer to arrive before acting, for at most 600 ms.

Choose how it moves with `serve --pointer <mode>`:

- `off`: no pointer.
- `instant`: jumps straight to each control.
- `fast` (the default): a quick glide.
- `balanced`: a slower glide.
- `deliberate`: a slow glide, and each action waits until the pointer is on the control.

The environment variable `SKYCLIMB_POINTER` sets the same thing, for example in `.mcp.json`:

```json
"skyclimb": {
  "type": "stdio",
  "command": "${CLAUDE_PROJECT_DIR:-.}/target/release/skyclimb.exe",
  "args": ["serve"],
  "env": { "SKYCLIMB_POINTER": "deliberate" }
}
```

`--pointer` wins when both are given. Add `--pointer-visible-in-capture` if you want screenshots and recordings to include the pointer, for example to record a demo.

If the pointer cannot start or stops working, actions carry on without it. The act result reports the engine's own time, and the pointer's glide time separately as `+ptr`, for example `w1 r4→r5 dispatched 108ms +ptr 95ms` (`+ptr moving` when the glide had not finished yet).

### Checks

`skyclimb mcp-check` starts `serve` as a child process, speaks MCP to it over stdio, presses 2 + 3 = in a Calculator it launched and sets text in a Notepad scratch tab, and prints the time of each call. `--no-notepad` skips Notepad. `--pointer off,instant,fast` runs the Calculator part once per pointer mode, each with a new server and a new Calculator, and prints the act times side by side. While it runs it checks that the foreground window is never one of skyclimb's windows and counts how often the real mouse position changed. `--gap-ms 700` waits that long before each act, like an agent thinking between calls.

`skyclimb dpi-check` launches Calculator and prints its UI Automation rectangles next to its window rectangles. skyclimb runs per-monitor DPI aware, so all of these are physical screen pixels. `dpi-check --unaware` shows what a process without DPI awareness would see.

## M0 bench

Requirements: Windows 10 or 11 and Rust with the `stable-x86_64-pc-windows-msvc` toolchain (pinned in `rust-toolchain.toml`).

```
cargo build --release
target\release\skyclimb.exe windows              # visible top-level windows: hwnd, pid, process, title length
target\release\skyclimb.exe windows --titles     # same, with title text
target\release\skyclimb.exe snapshot --hwnd 0x1234 [--strategy subtree|children|walker]
target\release\skyclimb.exe snapshot --launch calculator
target\release\skyclimb.exe bench [--n 30] [--strategies subtree,children] [--only notepad,calculator]
target\release\skyclimb.exe mutate-demo
```

`bench` launches each target app itself, waits for its window, reads it N times per strategy, diffs each read against the previous one and closes the window. Targets: notepad, calculator, explorer, settings, terminal, browser-blank, browser-heavy, vscode, office. A target that is not installed, or that is already open and would reuse the owner's window, is skipped with the reason printed.

Strategies:

- `subtree`: one `ElementFromHandleBuildCache` call with `TreeScope_Subtree` over the control view.
- `children`: one `BuildUpdatedCache(TreeScope_Children)` call per node, with a node budget (`--budget`, default 5000) and a deadline (`--deadline-ms`, default 3000) checked between nodes.
- `walker`: a cached control-view TreeWalker, one call per node, same budget and deadline.

`mutate-demo` sets text in a Notepad scratch file through the Value pattern and reads it back, then invokes 2 + 3 = in Calculator and reads the result element. It uses UIA patterns only, with no synthetic input.

Each run writes `runs/<timestamp>-bench.jsonl` or `runs/<timestamp>-mutate.jsonl`, one JSON object per operation, with stage timings in microseconds (`acquire_us`, `render_us`, `diff_us`, `dispatch_us`, `settle_us`, `verify_us`) plus app, strategy and node count. Outline text and window titles are never logged. `runs/` is git-ignored.

## What the bench will and will not touch

- It reads only windows it launched: a new top-level window that did not exist before the launch and belongs to the target's process.
- Edge and VS Code run with a throwaway `--user-data-dir` under `%TEMP%\skyclimb-profiles`, so your profile and sessions are not loaded.
- Windows 11 Notepad restores its previous session into any new window. The bench opens a scratch file in `%TEMP%` and writes only after checking that the selected tab is that file. When it closes that tab it answers "Don't save" only on a prompt that names the scratch file. It closes the window only if no other tab is left; a window still holding your restored tabs stays open and the run says so. If Notepad is already running it is skipped.
- Windows are closed with `WM_CLOSE`. No process is killed.
- Apps are launched with `SW_SHOWNOACTIVATE` so they do not take focus where the app honours it.
