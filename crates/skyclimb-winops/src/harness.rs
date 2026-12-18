use super::*;
use std::{
    process::{Child, Command},
    time::Duration,
};

#[derive(Serialize, Debug)]
pub struct Check {
    pub action: String,
    pub elapsed_us: u64,
    pub result: String,
}
struct Helpers(Vec<(Child, Hwnd)>);
impl Helpers {
    fn validate(&mut self) -> Result<(), String> {
        for (child, id) in &mut self.0 {
            if child.try_wait().map_err(|e| e.to_string())?.is_some() || !owned(child, *id) {
                return Err("lost test window".into());
            }
        }
        Ok(())
    }
}
fn owned(child: &Child, id: Hwnd) -> bool {
    sys::pid(id) == child.id() && sys::class(id) == "SkyclimbWinopsTest"
}
impl Drop for Helpers {
    fn drop(&mut self) {
        for (child, id) in &mut self.0 {
            if matches!(child.try_wait(), Ok(None)) && owned(child, *id) {
                close(*id);
            }
        }
    }
}
pub fn selftest() -> Report<Vec<Check>> {
    let start = Instant::now();
    let mut checks = vec![];
    let result = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let name = format!(
                    "skyclimb-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos()
                );
                sys::desktop(&name, true, || run(&name, &mut checks))
            })
            .join()
            .unwrap_or_else(|_| Err("test thread failed".into()))
    });
    report(start, status(result), vec![], checks)
}
fn verify(id: Hwnd, expected: Rect) -> Result<(), String> {
    let t = Instant::now();
    loop {
        let r = sys::frame(id)?;
        if r.near(expected) {
            return Ok(());
        }
        if t.elapsed() > Duration::from_millis(350) {
            return Err(format!("DWM {r:?} expected {expected:?}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn record<T>(out: &mut Vec<Check>, name: String, r: &Report<T>) -> Result<(), String> {
    let result = format!("{:?}", r.status);
    out.push(Check {
        action: name,
        elapsed_us: r.elapsed_us,
        result: result.clone(),
    });
    if matches!(r.status, Status::Done | Status::NoChange) {
        Ok(())
    } else {
        Err(result)
    }
}
fn run(name: &str, out: &mut Vec<Check>) -> Outcome {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if exe.file_stem().is_none_or(|s| !s.eq_ignore_ascii_case("skyclimb-winops")) {
        return Err("run selftest via the skyclimb-winops CLI".into());
    }
    let mut helpers = Helpers(vec![]);
    let mut ids = vec![];
    for i in 0..3 {
        let mut child = Command::new(&exe)
            .args(["testwindow", "--title", &format!("Winops test {i}")])
            .env("SKYCLIMB_TEST_DESKTOP", name)
            .spawn()
            .map_err(|e| e.to_string())?;
        let start = Instant::now();
        let id = loop {
            if let Some(id) = sys::handles()?
                .into_iter()
                .find(|id| owned(&child, *id) && sys::visible(*id) && sys::frame(*id).is_ok_and(|r| r.width() > 0))
            {
                break id;
            }
            if start.elapsed() > Duration::from_secs(5) || child.try_wait().map_err(|e| e.to_string())?.is_some() {
                return Err("helper unavailable or private desktop has no DWM bounds".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        helpers.0.push((child, id));
        ids.push(id)
    }
    let listed = list_windows();
    record(out, "list".into(), &listed)?;
    let count = listed.value.iter().filter(|w| ids.contains(&w.hwnd)).count();
    out.last_mut().unwrap().result = format!("{count} of 3 helpers visible and uncloaked");
    if count != 3 {
        return Err("expected all three helpers in list_windows".into());
    }
    let id = ids[0];
    let a = sys::current(id)?;
    let work = a.work;
    for zone in Zone::ALL {
        helpers.validate()?;
        let r = snap(id, zone);
        record(out, format!("snap {zone:?}"), &r)?;
        verify(id, zone.rect(work))?;
    }
    for (state, want) in [
        (State::Restore, Show::Normal),
        (State::Minimize, Show::Minimized),
        (State::Restore, Show::Normal),
        (State::Maximize, Show::Maximized),
        (State::ToggleMaximize, Show::Normal),
    ] {
        helpers.validate()?;
        let r = set_state(id, state);
        record(out, format!("state {state:?}"), &r)?;
        if sys::show(id) != want {
            return Err("state mismatch".into());
        }
        if want != Show::Minimized {
            verify(id, if want == Show::Maximized { work } else { Zone::Center.rect(work) })?
        }
        if want != Show::Normal {
            helpers.validate()?;
            let snapped = snap(id, Zone::Right);
            record(out, format!("snap from {want:?}"), &snapped)?;
            verify(id, Zone::Right.rect(work))?;
            helpers.validate()?;
            record(out, format!("undo to {want:?}"), &restore_placements(&snapped.saved))?;
            if sys::show(id) != want {
                return Err("undo state mismatch".into());
            }
            if want == Show::Maximized {
                verify(id, work)?
            }
        }
    }
    for (layout, n) in [
        (Layout::SideBySide, 2),
        (Layout::SideBySide, 3),
        (Layout::Stacked, 3),
        (Layout::Grid, 3),
        (Layout::MainAndStack, 3),
    ] {
        helpers.validate()?;
        let prev = ids[..n].iter().map(|&w| sys::frame(w)).collect::<Result<Vec<_>, _>>()?;
        let r = tile(&ids[..n], layout);
        record(out, format!("tile {layout:?} {n}"), &r)?;
        for (&w, expected) in ids.iter().zip(layout.rects(work, n).unwrap()) {
            verify(w, expected)?
        }
        helpers.validate()?;
        record(out, "undo".into(), &restore_placements(&r.saved))?;
        for (&w, expected) in ids.iter().zip(prev) {
            verify(w, expected)?
        }
    }
    let all = sys::monitors()?;
    if all.len() > 1 {
        let b = &all[(a.index + 1) % all.len()];
        helpers.validate()?;
        let free = ids[2];
        let before = sys::frame(free)?;
        let from = sys::current(free)?;
        let other = &all[(from.index + 1) % all.len()];
        let moved = move_to_monitor(free, Target::Next);
        record(out, "move free".into(), &moved)?;
        verify(free, geometry::transfer(before, &from, other))?;
        helpers.validate()?;
        record(out, "undo move".into(), &restore_placements(&moved.saved))?;
        verify(free, before)?;
        for (target, m) in [
            (Target::Next, b),
            (Target::Previous, &a),
            (Target::Point(b.work.left, b.work.top), b),
            (Target::Index(a.index), &a),
        ] {
            helpers.validate()?;
            record(out, format!("move {target:?}"), &move_to_monitor(id, target))?;
            verify(id, Zone::Center.rect(m.work))?;
        }
    } else {
        out.push(Check {
            action: "move".into(),
            elapsed_us: 0,
            result: "skipped (one monitor)".into(),
        })
    }
    helpers.validate()?;
    let r = focus(ids[1]);
    let accepted = record(out, "focus".into(), &r);
    if accepted.is_ok() && sys::foreground() != ids[1] {
        return Err("focus mismatch".into());
    }
    if let Err(e) = accepted
        && !e.contains("foreground lock")
    {
        return Err(e);
    }
    while !helpers.0.is_empty() {
        helpers.validate()?;
        let (_, w) = helpers.0.pop().unwrap();
        let r = close(w);
        record(out, "close".into(), &r)?;
        if !r.value || sys::exists(w) {
            return Err("helper stayed open".into());
        }
    }
    Ok(true)
}
