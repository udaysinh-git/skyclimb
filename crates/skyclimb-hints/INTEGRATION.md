# Wiring "show numbers" and "show grid"

This crate is pure logic. It takes the UI Automation nodes of the front window, picks what to tag,
numbers and places the tags, resolves a spoken label back to an element key, and keeps the tags right
while the window scrolls or changes. `skyclimb-overlay` draws them. Neither crate acts on anything:
every action goes through the engine's `act` path, with its approval rules. A hint click is never a
raw coordinate click.

## 1. Data in: nodes and frame

Build one `HintNode` per node of the engine's outline read (`crates/skyclimb/src/sys/uia.rs`, `Node`),
in document order:

| `HintNode` field | from `uia::Node` |
|---|---|
| `key` | `(runtime_id, control_type)`, the same pair as `outline::Key` |
| `parent` | `parents_from_depths(&depths)` over the `depth` column |
| `rect` | `Rect::from_array(rect)` |
| `control_type`, `name` | same fields |
| `patterns` | `invoke = has_invoke`, `toggle = has_toggle`, `selection_item = has_selection_item`, `expand = has_expand`, `value = has_value`, `scroll = has_scroll` |
| `enabled`, `offscreen`, `focusable`, `caps_ok` | same fields |
| `password` | same field (true when IsPassword could not be read, so it fails closed) |
| `props_failed` | true when the Name, ControlType or IsPassword read failed |

Keep the Text nodes (ControlType 50020) in the list. They never get tags, but placement keeps tags
off plain text around inline links.

`Frame::new(window_rect, monitors)` takes the front window's rect and every monitor with its DPI
(`Monitor { rect, dpi }`). Put the rects of windows above it in z-order, the pop-up included, in
`frame.occluders`. Controls hidden under them get no tag.

The selection rules are in `select.rs`. A node is tagged when it is actionable (a pattern, or a
button, menu item, link, list item or tab, the same set as the engine's `keys::actionable`) or a
focusable field. It must also be enabled, on screen, visible for at least 30% of its area, at least
4 px a side, and not a password field. A button's inert children are dropped, a child that acts and
covers its parent replaces the parent, and anything fully covered by an occluder or a menu is
skipped. `Options::select` changes the limits.

## 2. Showing tags

```rust
let mut hints = Hints::show(&nodes, &frame, filter, Options::default(), now_ms);
let id = overlay.hints(HintTag::from_hints(hints.tags()), AnnotOptions::group("hints"))?;
```

From the pop-up process, the same thing over `skyclimb-overlay serve` is one JSON line:

```json
{"cmd":"hints","group":"hints","tags":[{"text":"7","rect":[l,t,r,b],"target":[l,t,r,b]}]}
```

All tags are one annotation, drawn in one pass into a few windows. The overlay fades them in over
90 ms. `Hints::show` treats speech that began before `now + settle_ms` (100 ms) as stale. If the
overlay reports the first frame later, pass that time to `set_shown_at`.

`filter` comes from the request. `Filter::parse` reads kinds ("buttons", "links", "fields",
"checkboxes"), places ("only the toolbar", "in the dialog", or a named container such as "in the
Favorites pane") and both together ("buttons and links in the toolbar"). `Filter::all()` means
everything. "Show numbers for buttons" while tags are up calls `narrow` (keep the scope, add the
kind). A new scope calls `set_filter`.

`Options::scheme` is `Scheme::Numbers` by default. Numbers skip the tens from 30 to 90 in every
hundred (30, 31, 40, 41, ...), because recognisers mix up "thirteen" and "thirty". A heard "thirty"
resolves to 13 and reports `corrected_from`. `Scheme::Letters` uses 21 letters that sound distinct
(no I, L, O, Q or Z), as single letters when there are 21 tags or fewer and as pairs otherwise. Pairs
are never a prefix of one another, so "A" never waits for a second letter. NATO words are understood.
Plain letter names are flagged `unsure`.

## 3. Keeping tags right

Re-read the outline when UI Automation reports a structure or bounds change, after a scroll, and on
the engine's usual poll. Then:

| call | when |
|---|---|
| `refresh(&nodes, &frame, now)` | new outline for the same window |
| `tick(now)` | on a timer; hides after 2 minutes idle |
| `window_changed()` | the front window changed or closed |
| `acted(now)` | after an action through a tag (hides by default, as Voice Access does) |
| `hide()` | "hide numbers" |
| `touch(now)` | the user said something about the tags without acting |

Each returns an `Update`, which says what to send to the overlay:

| `Update` | overlay call |
|---|---|
| `Same` | nothing |
| `Moved` | `overlay.update(id, Geom::Rects(tag rects in order))`, or `{"cmd":"hints_update","id":..,"rects":[..]}` |
| `Changed`, `Renumbered` | `overlay.update(id, Geom::Tags(HintTag::from_hints(hints.tags())))` |
| `Cleared(reason)` | `overlay.clear(Clear::Group("hints"))` |

A label never moves to another control. A control that stays keeps its label across refreshes. New
controls get labels never used in this generation. If more than half the tags would be new, or the
filter changes, everything is numbered afresh (`Renumbered`, a new `generation()`), and speech heard
before that resolves as `Stale`.

## 4. From a spoken label to an action

The intent layer splits "double click 12" into a verb and a label. `HintAction::parse(verb)` reads the
verb (a bare number means click). `hints.resolve(label_words, heard_at_ms)` returns:

| `Resolution` | what to do |
|---|---|
| `Hit { key, label, corrected_from, unsure, .. }` | act (below). Say the label back first when `unsure` or `corrected_from` is set |
| `Gone { label }` | "12 is no longer there", then refresh |
| `NoSuch { label }` | "there is no 12" |
| `Stale { label }` | the numbers changed while you spoke, say it again |
| `NotShowing` | the numbers are not showing |
| `NotALabel` | not a hint command, pass it on |

To act on a `Hit`:

1. Find the outline line whose key equals `key` in the engine's current read of the same window, and
   take its ref from the session's ref table (`refs.assign`, `crates/skyclimb/src/session.rs`). If the
   key is not in the current read, the answer is `Gone`. Do not act on the old rect.
2. Light the tag: set `lit` on that `HintTag` and send `Geom::Tags`, so the user sees which one is
   being used.
3. Match `HintAction::engine_op()`:
   * `Act(op)`: `Engine::act(window, Some("eN"), op, None, approval)` (click, focus, toggle, expand,
     collapse, select).
   * `Step(op)`: a one-step batch `{"op":"check"|"uncheck","ref":"eN"}`.
   * `Describe`: answer from the node (role, name, state). Nothing is done to it.
   * `Unsupported` (double click, right click): refuse out loud. The engine has no such op yet, and
     these must never be emulated with raw mouse input.
4. Call `hints.acted(now)` and apply the `Update`.

`act` applies the same approval rules as any other call: a step that needs approval is refused until
the user approves it, and the hint path passes the approval id like any other caller. The tag only
chose the element. Patterns, focus handling, the mouse fallback owner checks and logging stay with
the engine.

## 5. The grid

"Show grid" splits the window (or the monitor, for "show grid everywhere") into a 3 by 3 keypad,
numbered 1 to 9 left to right, top to bottom:

```rust
let mut grid = Grid::new(client_rect, dpi as f32 / 96.0);
let id = overlay.grid(to_overlay_rect(grid.region()), AnnotOptions::group("grid"))?;
grid.choose(&Grid::parse_path("3 5").unwrap())?;       // "3", then "5", or both at once
overlay.update(id, Geom::Rect(to_overlay_rect(grid.region())))?;
```

`choose` takes all the digits or none. It refuses a cell that does not exist or one smaller than
24 px times the scale. `back()` undoes a step. When the user says "click", `grid.point()` gives a
`GridPoint` with `coordinate: true`. That is a coordinate action and must stay visibly different from
a hint click:

* send it through the engine's pointer path, which finds the element under the point and applies
  `keys::click_owner` and `keys::hit_ok` before any input, plus the approval rules for coordinate
  actions;
* when the engine has no approved coordinate path for that window, refuse;
* clear the grid before the click. The overlay windows are click-through and excluded from capture,
  so the hit test finds the real control under the point.

## 6. Overlay commands

| JSON line (`skyclimb-overlay serve`) | in-process |
|---|---|
| `{"cmd":"hints","tags":[{"text","rect","target","lit"}],"group":"hints"}` | `Overlay::hints(tags, opts)` |
| `{"cmd":"hints_update","id":7,"tags":[..]}` or `"rects":[[l,t,r,b],..]` | `Overlay::update(id, Geom::Tags / Geom::Rects)` |
| `{"cmd":"grid","rect":[l,t,r,b]}` then `{"cmd":"update","id":8,"rect":[..]}` | `Overlay::grid`, `Overlay::update(id, Geom::Rect)` |
| `{"cmd":"clear","group":"hints"}` | `Overlay::clear` |
| `{"cmd":"font","family":"Segoe UI"}` (`null` for the default) | `skyclimb_overlay::set_font_family` |

The font command sets the family for all overlay text. The pop-up passes the user's font setting
there.

## 7. Cost

Measured on the target machine at 150% on a 2560 x 1440 monitor, release build, while other work held
most of the CPU, so the numbers are upper bounds:

| tags | choose, number, place | draw (build, windows, pixels) | on screen, first frame (1920 x 1080 monitor) | memory while shown |
|---|---|---|---|---|
| 50 | 0.2 ms | 1 to 3 ms | 6.7 ms | 1 MB |
| 200 | 0.9 to 1.3 ms | 9 ms | 8.0 ms | 5 MB |
| 415 | 1.5 to 1.8 ms | 18 ms | 12.5 ms | 8 MB |

The first frame time is from the call to the frame on screen, including the overlay's frame wait. A
single label measures 1 ms there. A static tag set costs nothing per frame. Fades change only the
window alpha. `skyclimb-overlay bench-hints` reruns the offscreen numbers, and `--screen` adds a
short run on a monitor at x >= 2560.
