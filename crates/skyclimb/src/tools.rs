//! `desk` (windows and apps, through skyclimb-winops) and `draw` (marks, through marks.rs, on a window
//! or on a picture `cN`) on the engine.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use skyclimb_winops::{self as winops, Layout, Report, State as WinState, Status, Target as MonTarget, Zone};

use crate::act::{self, Engine, GUIDE_REFUSAL};
use crate::approve::{self, Gated};
use crate::marks::{self, OnArg, Resolved};
use crate::outline::quote;
use crate::session::{Lookup, WinId};
use crate::sys::uia::Fresh;
use crate::sys::win32::{self, Hwnd};

/// Longest wait for a launched app's window.
const LAUNCH_WAIT: Duration = Duration::from_secs(8);

#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeskArgs {
    pub op: String,
    pub window: Option<String>,
    pub windows: Option<Vec<String>>,
    pub zone: Option<String>,
    pub layout: Option<String>,
    pub state: Option<String>,
    pub monitor: Option<String>,
    pub app: Option<String>,
    pub approval: Option<String>,
}

fn choice<T: serde::de::DeserializeOwned>(what: &str, s: Option<&str>, all: &str) -> Result<T, String> {
    let s = s.ok_or_else(|| format!("{what} missing ({all})"))?;
    let k = s.trim().to_ascii_lowercase().replace([' ', '-'], "_");
    serde_json::from_value(json!(k)).map_err(|_| format!("unknown {what} {s:?} ({all})"))
}

fn status_text(s: &Status) -> Option<String> {
    match s {
        Status::Done => None,
        Status::NoChange => Some("no change".into()),
        Status::Refused(e) => Some(format!("refused: {e}")),
        Status::NotFound => Some("window not found".into()),
        Status::Ambiguous(_) => Some("ambiguous".into()),
    }
}

fn ms(us: u64) -> String {
    if us < 1000 {
        format!("{:.1} ms", us as f64 / 1000.0)
    } else {
        format!("{} ms", us / 1000)
    }
}

impl Engine {
    /// The live window behind a `wN` ref.
    fn desk_win(&mut self, w: Option<&str>) -> Result<(u32, Hwnd, String), String> {
        let w = w.ok_or("window missing: a wN ref from windows")?;
        let win = self.session.win(w)?;
        if !win.id.alive() {
            return Err(format!("w{} is gone", win.n));
        }
        Ok((win.n, win.id.hwnd, win32::title(win.id.hwnd)))
    }

    fn changed(&mut self, r: Report, line: String) -> String {
        if !r.saved.is_empty() {
            self.undo.push(r.saved);
            if self.undo.len() > 32 {
                self.undo.remove(0);
            }
        }
        match status_text(&r.status) {
            None => format!("{line} \u{b7} {}\n", ms(r.elapsed_us)),
            Some(s) => format!("{line}: {s} \u{b7} {}\n", ms(r.elapsed_us)),
        }
    }

    pub fn desk(&mut self, a: DeskArgs) -> Result<String, String> {
        let op = a.op.trim().to_ascii_lowercase();
        if op != "apps" && self.guide_mode() {
            return Err(GUIDE_REFUSAL.into());
        }
        let presented = match a.approval.as_deref() {
            Some(x) => Some(approve::parse_id(x).ok_or_else(|| format!("bad approval id {x:?}: expected aN"))?),
            None => None,
        };
        match op.as_str() {
            "snap" => {
                let zone: Zone = choice(
                    "zone",
                    a.zone.as_deref(),
                    "left, right, top, bottom, top_left, top_right, bottom_left, bottom_right, left_third, center_third, right_third, left_two_thirds, right_two_thirds, center, full",
                )?;
                let (n, h, t) = self.desk_win(a.window.as_deref())?;
                self.desk_go()?;
                let r = winops::snap(h, zone);
                self.desk_bump(&[h]);
                let z = a.zone.unwrap_or_default().replace('_', " ");
                Ok(self.changed(r, format!("w{n} {} \u{2192} {z}", quote(&t))))
            }
            "tile" => {
                let layout: Layout = choice("layout", a.layout.as_deref(), "side_by_side, stacked, grid, main_and_stack")?;
                let ws = a.windows.ok_or("windows missing: two or more wN refs")?;
                let mut hs = Vec::new();
                let mut names = Vec::new();
                for w in &ws {
                    let (n, h, _) = self.desk_win(Some(w))?;
                    hs.push(h);
                    names.push(format!("w{n}"));
                }
                self.desk_go()?;
                let r = winops::tile(&hs, layout);
                self.desk_bump(&hs);
                Ok(self.changed(
                    r,
                    format!("{} \u{2192} {}", names.join(" "), a.layout.unwrap_or_default().replace('_', " ")),
                ))
            }
            "state" => {
                let st: WinState = choice("state", a.state.as_deref(), "maximize, minimize, restore, toggle_maximize")?;
                let (n, h, t) = self.desk_win(a.window.as_deref())?;
                self.desk_go()?;
                let r = winops::set_state(h, st);
                self.desk_bump(&[h]);
                Ok(self.changed(r, format!("w{n} {} \u{2192} {}", quote(&t), a.state.unwrap_or_default())))
            }
            "move" => {
                let m = a.monitor.as_deref().unwrap_or("next").trim().to_ascii_lowercase();
                let target = match m.as_str() {
                    "next" => MonTarget::Next,
                    "previous" | "prev" => MonTarget::Previous,
                    x => MonTarget::Index(x.parse().map_err(|_| format!("monitor {x:?}: next, previous or a number from 0"))?),
                };
                let (n, h, t) = self.desk_win(a.window.as_deref())?;
                self.desk_go()?;
                let r = winops::move_to_monitor(h, target);
                self.desk_bump(&[h]);
                Ok(self.changed(r, format!("w{n} {} \u{2192} monitor {m}", quote(&t))))
            }
            "focus" => {
                let (n, h, t) = self.desk_win(a.window.as_deref())?;
                self.desk_go()?;
                let r = self.keys.bring_forward(h, &[]);
                self.desk_bump(&[h]);
                let line = match r {
                    Ok(f) if win32::foreground() == h => {
                        let how = crate::keys::via_name(f.via);
                        let r = Report {
                            status: if f.via == winops::Via::Already {
                                Status::NoChange
                            } else {
                                Status::Done
                            },
                            elapsed_us: f.us,
                            saved: f.saved,
                            value: (),
                        };
                        self.changed(r, format!("w{n} {} \u{2192} foreground, verified ({how})", quote(&t)))
                    }
                    Ok(_) => format!("w{n} {}: refused: Windows kept another window in front\n", quote(&t)),
                    Err(e) => format!("w{n} {}: refused: {e}\n", quote(&t)),
                };
                Ok(line)
            }
            "close" => {
                let (n, h, t) = self.desk_win(a.window.as_deref())?;
                // R5-11: the quiet wait comes first, so the approval is checked and used on the window
                // as it is right before the close, not before the user's activity settled.
                self.desk_go()?;
                let mut gate = {
                    let win = self.session.win(&format!("w{n}"))?;
                    self.gcfg.gate(win, "close", None, presented)
                };
                // R4-7: a close is bound to the window's live selection too.
                {
                    let shared = self.worker.clone();
                    let mut link = crate::link::lock(&shared)?;
                    crate::gating::bind_live_selection(&mut gate, &mut link, h);
                }
                // Bound to the window's title too: a close approved for one document does not close another.
                if let Err(why) = gate.check_el(&approve::El::window(), "close", true)
                    && let Some(g) = approve::gated(&why)
                {
                    let Engine {
                        session, pointer, gcfg, ..
                    } = self;
                    let win = session.win(&format!("w{n}"))?;
                    return Ok(match g {
                        Gated::Stop => "STOPPED by user: nothing was closed\n".into(),
                        Gated::Refuse(m) => format!("refused: {m}\n"),
                        Gated::NotApproved(m) => format!("{m}\n"),
                        Gated::Ask(_) | Gated::Void(_) => format!("{}\n", gcfg.ask(pointer, win, &gate, None, None)),
                    });
                }
                // A stop that came during the check still ends it.
                let g = self.gcfg.generation.load(std::sync::atomic::Ordering::SeqCst);
                if !self.safety.stop.current(g) {
                    return Err(self.safety.stopped_refusal());
                }
                let r = winops::close(h);
                self.desk_bump(&[h]);
                let gone = r.value;
                let line = format!(
                    "w{n} {} \u{2192} {}",
                    quote(&t),
                    if gone { "closed" } else { "asked to close (still open)" }
                );
                Ok(self.changed(Report { value: (), ..strip(r) }, line))
            }
            "undo" => {
                let Some(saved) = self.undo.pop() else {
                    return Ok("nothing to undo\n".into());
                };
                let n = saved.len();
                if let Err(e) = self.desk_go() {
                    self.undo.push(saved);
                    return Err(e);
                }
                let r = winops::restore_placements(&saved);
                self.desk_bump(&saved.iter().map(|s| s.hwnd).collect::<Vec<_>>());
                Ok(match status_text(&r.status) {
                    None => format!("restored {n} window(s) \u{b7} {}\n", ms(r.elapsed_us)),
                    Some(s) => format!("undo: {s} \u{b7} {}\n", ms(r.elapsed_us)),
                })
            }
            "apps" => {
                let r = winops::list_apps();
                if let Some(e) = status_text(&r.status) {
                    return Err(format!("app list: {e}"));
                }
                let f = a.app.as_deref().map(str::to_lowercase).unwrap_or_default();
                let names: Vec<&str> = r
                    .value
                    .apps
                    .iter()
                    .map(|x| x.name.as_str())
                    .filter(|n| f.is_empty() || n.to_lowercase().contains(&f))
                    .collect();
                let mut out = format!("{} apps", names.len());
                if !names.is_empty() {
                    let shown: Vec<&str> = names.iter().take(40).copied().collect();
                    let _ = write!(out, ": {}", shown.join(", "));
                    if names.len() > 40 {
                        out.push_str(", \u{2026}");
                    }
                }
                out.push('\n');
                Ok(out)
            }
            "launch" if std::env::var_os("SKYCLIMB_TEST_ONLY_PID").is_some() => Err("launch is off in this test run".into()),
            "launch" => self.launch(
                a.app.as_deref().ok_or("app missing: a name such as \"Character Map\"")?,
                presented,
                true,
            ),
            other => Err(format!(
                "unknown op {other:?} (snap, tile, state, move, focus, close, launch, undo, apps)"
            )),
        }
    }

    /// A launch for the pop-up's control pipe: the reply comes as soon as the program starts.
    pub fn launch_direct(&mut self, name: &str, approval: Option<&str>) -> Result<String, String> {
        if self.guide_mode() {
            return Err(GUIDE_REFUSAL.into());
        }
        if std::env::var_os("SKYCLIMB_TEST_ONLY_PID").is_some() {
            return Err("refused: launch is off in this test run".into());
        }
        let presented = match approval {
            Some(x) => Some(approve::parse_id(x).ok_or_else(|| format!("bad approval id {x:?}: expected aN"))?),
            None => None,
        };
        self.launch(name, presented, false)
    }

    /// Nothing that changes the desktop goes out once a stop has come since the operation started,
    /// even one resumed since (R3-3B). R4-17: nor while the user is using the mouse or keyboard
    /// (the quiet period), except for an instant voice command the user just spoke.
    fn desk_go(&self) -> Result<(), String> {
        let g = self.gcfg.generation.load(std::sync::atomic::Ordering::SeqCst);
        if !self.safety.stop.current(g) {
            return Err(self.safety.stopped_refusal());
        }
        if !self.voice_direct
            && let Err(why) = self.safety.wait_quiet(Instant::now() + Duration::from_secs(3))
        {
            return Err(if self.safety.stop.current(g) {
                format!("not run: {why}; nothing was changed")
            } else {
                self.safety.stopped_refusal()
            });
        }
        Ok(())
    }

    /// R4-7: a desk change counts as a change in each window it touched, so an approval bound
    /// before it is void.
    fn desk_bump(&self, hs: &[Hwnd]) {
        for &h in hs {
            self.gcfg.bump(h);
        }
    }

    fn launch(&mut self, name: &str, presented: Option<u32>, wait: bool) -> Result<String, String> {
        let t0 = Instant::now();
        // Find what the name means first, then apply the launch policy to the program it would start.
        let planned = match test_entry(name) {
            Some(p) => Ok(p),
            None => winops::plan_launch(name),
        };
        let plan = match planned {
            Ok(p) => p,
            Err(r) => {
                return Ok(match &r.status {
                    Status::Ambiguous(apps) => {
                        let c: Vec<String> = apps.iter().take(8).map(|a| quote(&a.name)).collect();
                        format!("ambiguous app {}: {}\n", quote(name), c.join(", "))
                    }
                    Status::NotFound => format!("no app matches {}\n", quote(name)),
                    Status::Refused(e) => format!("launch {}: refused: {e}\n", quote(name)),
                    _ => format!("launch {}: not started\n", quote(name)),
                });
            }
        };
        // Usability (R4 table): a plan that could never start is refused before anyone is asked,
        // so an approval cannot loop on it.
        if matches!(plan.app.source, winops::Source::Shortcut) && (plan.program.trim().is_empty() || plan.args == "?") {
            return Ok(format!(
                "launch {}: refused: its shortcut could not be read, so what it would start is unknown; nothing was started\n",
                quote(name)
            ));
        }
        let verdict = match approve::launch_verdict(&plan.app.name, &plan.program, &plan.args, self.gcfg.mode) {
            // Outside the catalog of ordinary GUI apps, a launch asks.
            approve::Verdict::Allow if self.gcfg.mode != approve::Mode::Bypass => match approve::ordinary_app(&plan.program) {
                Ok(()) => approve::Verdict::Allow,
                Err(why) => approve::Verdict::Ask(why),
            },
            v => v,
        };
        // The gate needs a window; launching has none, so the binding uses the desktop's identity, and
        // the value is what would start, so an approval covers exactly that program and arguments.
        let fake = crate::session::Win {
            n: 0,
            id: WinId {
                hwnd: 0,
                pid: 0,
                started: 0,
            },
            refs: Default::default(),
            rev: 0,
            last: None,
            revalidate: false,
        };
        // The approval binds the program, its working directory and its arguments (R3-13).
        let started = crate::gating::launch_record(&plan.app.name, &plan.program, &plan.dir, &plan.args);
        let gate = self.gcfg.gate(&fake, "launch", Some(&started), presented);
        if let Err(why) = gate.settle(verdict, &approve::El::named(&plan.app.name), "launch", true)
            && let Some(g) = approve::gated(&why)
        {
            let shown = if plan.args.trim().is_empty() {
                quote(&plan.app.name)
            } else {
                format!("{} with arguments", quote(&plan.app.name))
            };
            return Ok(match g {
                Gated::Ask(_) | Gated::Void(_) => {
                    let Engine { pointer, gcfg, .. } = self;
                    format!(
                        "{}\n",
                        gcfg.ask(pointer, &fake, &gate, None, Some(&started))
                            .replace(" in w0 \"\"", &format!(" {shown}"))
                    )
                }
                Gated::NotApproved(m) => format!("{m}\n"),
                Gated::Refuse(m) => format!("refused: {m}\n"),
                Gated::Stop => "STOPPED by user: nothing was launched\n".into(),
            });
        }
        let before: HashSet<Hwnd> = win32::top_level_windows().into_iter().collect();
        self.desk_go()?;
        let r = winops::launch_plan(&plan);
        if let Status::Refused(e) = &r.status {
            return Ok(format!("launch {}: refused: {e}\n", quote(name)));
        }
        let app = r.value.as_ref().map(|a| a.name.clone()).unwrap_or_else(|| name.to_string());
        if !wait {
            // A voice command: the pop-up waits only a few seconds for the reply, so it gets one now
            // and the window is found by the next snapshot or windows call.
            return Ok(format!("launched {} \u{b7} {} ms\n", quote(&app), t0.elapsed().as_millis()));
        }
        // The new window: visible, titled, not there before. Several new ones are all listed.
        let found = crate::keys::poll(LAUNCH_WAIT, || {
            let new: Vec<Hwnd> = win32::top_level_windows()
                .into_iter()
                .filter(|h| !before.contains(h))
                .filter(|&h| {
                    let i = win32::info(h);
                    i.is_app_window() && i.title_len > 0
                })
                .collect();
            (!new.is_empty()).then_some(new)
        });
        let Some(new) = found else {
            return Ok(format!(
                "launched {} \u{b7} no window yet after {} s\n",
                quote(&app),
                LAUNCH_WAIT.as_secs()
            ));
        };
        // A window that is still being created may get its title a moment later.
        std::thread::sleep(Duration::from_millis(150));
        let mut out = String::new();
        for h in &new {
            let n = self.session.register(WinId::of(*h));
            let info = win32::info(*h);
            let _ = writeln!(
                out,
                "w{n} {} {} \u{2190} launched {}",
                quote(&win32::title(*h)),
                win32::app_process(&info),
                quote(&app)
            );
        }
        if new.len() > 1 {
            out.push_str("note: several new windows; pick one\n");
        }
        // Chromium, Electron and Word build their accessibility tree late: wait for it here (bounded),
        // so the first snapshot is not an empty frame.
        for h in &new {
            if crate::ready::family(&win32::class_name(*h)) == crate::ready::Family::Other {
                continue;
            }
            let n = self.session.register(WinId::of(*h));
            let shared = self.worker.clone();
            let ready = crate::link::lock(&shared).and_then(|mut l| act::read_ready(&mut l, *h, win32::window_pid(*h)));
            match ready {
                Ok((_, None)) => {}
                Ok((_, Some(why))) => {
                    let _ = writeln!(
                        out,
                        "note: w{n} accessibility tree not ready ({why} after {} ms); its first snapshot may be partial",
                        crate::ready::LIMIT.as_millis()
                    );
                }
                Err(e) => {
                    let _ = writeln!(out, "note: w{n} could not be read yet: {e}");
                }
            }
        }
        let _ = writeln!(out, "{} ms", t0.elapsed().as_millis());
        Ok(out)
    }

    /// "Show that again": the last marks the agent drew, drawn again where their elements are now.
    pub fn redraw_last(&mut self) -> Result<String, String> {
        let (w, m) = self.last_draw.clone().ok_or("nothing was drawn yet")?;
        self.draw(&w, &m, None)
    }

    /// `draw`: add marks on `window`, clear some, or list them.
    pub fn draw(&mut self, window: &str, marks_json: &[Value], clear: Option<&Value>) -> Result<String, String> {
        let t0 = Instant::now();
        self.marks.end_turn();
        let mut out = String::new();
        if let Some(c) = clear {
            let n = match c {
                Value::String(s) if s == "all" => self.marks.clear(None),
                Value::Array(a) => {
                    let ids: Vec<String> = a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect();
                    self.marks.clear(Some(&ids))
                }
                _ => return Err("clear: \"all\" or a list of mark ids".into()),
            };
            let _ = writeln!(out, "cleared {n}");
        }
        if marks_json.is_empty() {
            if clear.is_none() {
                let l = self.marks.list();
                return Ok(if l.is_empty() { "no marks\n".into() } else { l });
            }
            return Ok(out);
        }
        // "Show that again" draws these once more.
        self.last_draw = Some((window.to_string(), marks_json.to_vec()));
        // On a picture (cN): coordinates are the picture's pixels.
        if crate::extras::vision::capture_ref(window).is_some() {
            out.push_str(&self.draw_on_picture(window, marks_json)?);
            let _ = writeln!(out, "{} ms", t0.elapsed().as_millis());
            return Ok(out);
        }
        let specs: Vec<marks::Spec> = marks_json
            .iter()
            .enumerate()
            .map(|(i, v)| marks::parse(v).map_err(|e| format!("mark {}: {e}", i + 1)))
            .collect::<Result<_, _>>()?;
        let shared = self.worker.clone();
        let mut guard = crate::link::lock(&shared)?;
        let worker = &mut *guard;
        let Engine { session, pointer, .. } = self;
        let win = session.win(window)?;
        if !win.id.alive() {
            return Err(format!("w{} is gone", win.n));
        }
        let (h, pid) = (win.id.hwnd, win.id.pid);
        let mut resolved = Vec::new();
        let mut full: Option<Vec<crate::sys::uia::Node>> = None;
        for sp in specs {
            let res = match sp.on {
                OnArg::Ref(r) => {
                    let key = match win.refs.lookup(r) {
                        Lookup::Live(k) => k.clone(),
                        Lookup::Retired => return Err(format!("stale e{r}")),
                        Lookup::Unknown => return Err(format!("unknown e{r} in w{}: snapshot first", win.n)),
                    };
                    let node = match act::refresh(worker, h, &key) {
                        Fresh::Node(n) => n,
                        Fresh::Gone => return Err(format!("e{r} is gone")),
                        _ => {
                            if full.is_none() {
                                full = Some(act::read(worker, h, act::surfaces(h, pid, None))?.nodes);
                            }
                            act::find(full.as_deref().unwrap_or_default(), &key)
                                .cloned()
                                .ok_or_else(|| format!("e{r} is not on screen now"))?
                        }
                    };
                    // An underline under a phrase: where the phrase is, from the element's TextPattern.
                    let segs = match (sp.kind, sp.text.as_deref()) {
                        (marks::Kind::Underline, Some(phrase)) if !phrase.is_empty() => {
                            match worker.text_rects(h, &key, phrase, act::JOB_TIMEOUT) {
                                Ok(Ok(Some(v))) if !v.is_empty() => Some(v),
                                Ok(Ok(Some(_))) => {
                                    let _ = writeln!(out, "note: {} not found in e{r}; underlined the element", quote(phrase));
                                    None
                                }
                                Ok(Ok(None)) => {
                                    let _ = writeln!(out, "note: e{r} has no text pattern; underlined the element");
                                    None
                                }
                                Ok(Err(e)) => {
                                    let _ = writeln!(out, "note: e{r} text: {e}; underlined the element");
                                    None
                                }
                                Err(e) => {
                                    let why = act::why_unanswered(&e, "text search");
                                    return Err(format!("{why}{}", act::respawn(worker)));
                                }
                            }
                        }
                        _ => None,
                    };
                    // Explain: where the related controls are now.
                    let mut links = Vec::new();
                    for (lr, tag) in &sp.links {
                        let lk = match win.refs.lookup(*lr) {
                            Lookup::Live(k) => k.clone(),
                            _ => return Err(format!("links: unknown or stale e{lr}")),
                        };
                        let ln = match act::refresh(worker, h, &lk) {
                            Fresh::Node(n) => n,
                            _ => {
                                if full.is_none() {
                                    full = Some(act::read(worker, h, act::surfaces(h, pid, None))?.nodes);
                                }
                                act::find(full.as_deref().unwrap_or_default(), &lk)
                                    .cloned()
                                    .ok_or_else(|| format!("links: e{lr} is not on screen now"))?
                            }
                        };
                        if ln.password {
                            return Err(format!("links: e{lr} is a password field"));
                        }
                        links.push((ln.rect, tag.clone()));
                    }
                    Some(Resolved { r, key, node, segs, links })
                }
                _ => None,
            };
            resolved.push((sp, res));
        }
        let refs: HashMap<crate::outline::Key, u64> = win.refs.key_map();
        let ov = pointer.annotations();
        out.push_str(&self.marks.add(ov, h, resolved, refs)?);
        let _ = writeln!(out, "{} ms", t0.elapsed().as_millis());
        Ok(out)
    }

    /// `draw` on capture `cap`: marks placed by picture pixels, mapped to the screen. On a window
    /// picture they follow the window; on a display picture they stay where they are.
    fn draw_on_picture(&mut self, cap: &str, marks_json: &[Value]) -> Result<String, String> {
        let c = crate::extras::vision::lookup(cap)?;
        if c.hwnd != 0 && !win32::is_window(c.hwnd) {
            return Err(format!("the window in c{} is gone", c.id));
        }
        let specs = crate::extras::vision::place_marks(&c, marks_json)?;
        let ov = self.pointer.annotations();
        self.marks
            .add(ov, c.hwnd, specs.into_iter().map(|s| (s, None)).collect(), HashMap::new())
    }
}

fn strip(r: Report<bool>) -> Report<()> {
    Report {
        status: r.status,
        elapsed_us: r.elapsed_us,
        saved: r.saved,
        value: (),
    }
}

/// A test build's catalog entries (`SKYCLIMB_TEST_CATALOG` set): "skyclimb slow window" starts this
/// program's own test window, so the deadline check can launch something without real apps;
/// "skyclimb packaged probe" is a packaged app that does not exist.
#[cfg(feature = "test-control")]
fn test_entry(name: &str) -> Option<winops::LaunchPlan> {
    let at = std::env::var("SKYCLIMB_TEST_CATALOG").ok()?;
    // R5-4: a packaged entry whose id names no installed app, so the activation manager is really
    // acquired and an activation, if it ever ran, would start nothing.
    if name.eq_ignore_ascii_case("skyclimb packaged probe") {
        let id = "skyclimb.test.none_0000000000000!App".to_string();
        return Some(winops::LaunchPlan {
            app: winops::App {
                name: "skyclimb packaged probe".into(),
                source: winops::Source::Packaged,
                target: id.clone(),
                score: 100,
            },
            program: id,
            args: String::new(),
            dir: String::new(),
        });
    }
    if !name.eq_ignore_ascii_case("skyclimb slow window") {
        return None;
    }
    let exe = std::env::current_exe().ok()?.to_string_lossy().to_string();
    Some(winops::LaunchPlan {
        app: winops::App {
            name: "skyclimb slow window".into(),
            source: winops::Source::Shortcut,
            target: exe.clone(),
            score: 100,
        },
        program: exe,
        args: format!("test-window --title \"skyclimb slow window\" --at {at}"),
        dir: String::new(),
    })
}

#[cfg(not(feature = "test-control"))]
fn test_entry(_: &str) -> Option<winops::LaunchPlan> {
    None
}
