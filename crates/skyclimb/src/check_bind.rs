//! `mcp-check --only bind`: marks stay on what they were drawn on, over real MCP stdio against one
//! `--plain` test window this check launches (no model). A ring on a list item follows a window move,
//! hides when the list scrolls it out of view and comes back; a mark on a window picture moves with
//! the window, stays through a scroll elsewhere, and goes when its window's page changes (the check
//! retitles its own test window); a mark over the scrolled list goes. Nothing else is touched.

use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::Client;
use super::features::{TestWin, init, want};
use crate::sys::{testwin, win32, winevent};

/// How long a mark may take to follow (generous: the check machine may be busy).
const FOLLOW: Duration = Duration::from_millis(1500);

/// A mark in `draw`'s listing: its screen rect (left, top, right, bottom) and whether it is hidden.
fn listed(listing: &str, id: &str) -> Option<([i32; 4], bool)> {
    let l = listing.lines().find(|l| l.split_whitespace().next() == Some(id))?;
    let inner = l.split_once("at [")?.1.split_once(']')?.0;
    let n: Vec<i32> = inner.split(',').filter_map(|v| v.trim().parse().ok()).collect();
    (n.len() == 4).then(|| ([n[0], n[1], n[0] + n[2], n[1] + n[3]], l.contains(" hidden (")))
}

/// Lists the marks until `ok` holds or FOLLOW is up. Returns the last listing and how long it took.
fn until(c: &mut Client, w: &str, ok: impl Fn(&str) -> bool) -> Result<(String, Duration), String> {
    let t = Instant::now();
    loop {
        let (l, _, _) = c.tool("draw", json!({"window": w}))?;
        if ok(&l) || t.elapsed() > FOLLOW {
            return Ok((l, t.elapsed()));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn line_ref(outline: &str, needle: &str) -> Result<String, String> {
    outline
        .lines()
        .find(|l| l.contains(needle))
        .and_then(|l| l.split_whitespace().find(|w| w.starts_with('e') && w[1..].parse::<u64>().is_ok()))
        .map(str::to_string)
        .ok_or_else(|| format!("no line with {needle}"))
}

fn shift(r: [i32; 4], dx: i32, dy: i32) -> [i32; 4] {
    [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy]
}

pub fn run(exe: &Path) -> Result<(), String> {
    println!();
    println!("[bind] launching the test window");
    let t = TestWin::spawn_with(exe, testwin::TITLE, super::spot(1), &["--plain", "--topmost"])?;
    let pipe_name = format!("skyclimb-bind-{}", std::process::id());
    let r = (|| {
        let mut c = Client::start(
            exe,
            &["--pointer", "off", "--test-control", "--control-pipe", &pipe_name, "--images", "on"],
        )?;
        let r = checks(&mut c, &t);
        c.stop();
        r
    })();
    t.end();
    r
}

fn checks(c: &mut Client, t: &TestWin) -> Result<(), String> {
    let mut problems = Vec::new();
    init(c, false)?;
    let (text, _, _) = c.tool("windows", json!({"filter": testwin::TITLE}))?;
    let w = super::single_window(&text)?;
    let (outline, _, _) = c.tool("snapshot", json!({"window": w}))?;
    let item = line_ref(&outline, "\"Item 1\"")?;
    let items = line_ref(&outline, "list \"Items:\"")?;
    let frame = win32::window_rect(t.hwnd).ok_or("no test window rect")?;

    // 1. An element mark follows a window move.
    let (r, err, _) = c.tool(
        "draw",
        json!({"window":w,"marks":[{"kind":"ring","on":item,"id":"b1","life":"pin"}]}),
    )?;
    want(&mut problems, "ring on Item 1", !err && r.contains("b1 ring"));
    let (l, _) = until(c, &w, |l| listed(l, "b1").is_some())?;
    let Some((b0, _)) = listed(&l, "b1") else {
        return Err(format!("b1 not listed: {l}"));
    };
    win32::move_window_no_activate(t.hwnd, frame[0] + 40, frame[1] + 30);
    let (l, took) = until(c, &w, |l| listed(l, "b1").is_some_and(|x| x.0 == shift(b0, 40, 30)))?;
    println!("  b1 followed the move in {} ms", took.as_millis());
    want(
        &mut problems,
        "element mark follows a window move",
        listed(&l, "b1").is_some_and(|x| x.0 == shift(b0, 40, 30)),
    );

    // 2. Scrolled out of view it hides; back in view it shows where the item is.
    let _ = c.tool("batch", json!({"window":w,"steps":[{"op":"scroll","ref":items,"value":"bottom"}]}))?;
    let (l, took) = until(c, &w, |l| listed(l, "b1").is_some_and(|x| x.1))?;
    println!("  b1 hid after the scroll in {} ms", took.as_millis());
    want(
        &mut problems,
        "element mark hides when scrolled away",
        listed(&l, "b1").is_some_and(|x| x.1),
    );
    let _ = c.tool("batch", json!({"window":w,"steps":[{"op":"scroll","ref":items,"value":"top"}]}))?;
    let (l, _) = until(c, &w, |l| listed(l, "b1").is_some_and(|x| !x.1))?;
    want(
        &mut problems,
        "element mark comes back where the item is",
        listed(&l, "b1").is_some_and(|x| !x.1 && x.0 == shift(b0, 40, 30)),
    );

    // 3. Picture marks: p1 near the window's top left, p2 over the whole picture.
    let (pt, err, _) = c.tool("snapshot", json!({"window":w,"image":"window"}))?;
    let first = pt.lines().next().unwrap_or_default();
    let mut parts = first.split_whitespace();
    let cap = parts
        .next()
        .filter(|c| c.starts_with('c') && !err)
        .ok_or_else(|| format!("no capture: {pt}"))?
        .to_string();
    let size: Vec<i64> = parts.nth(1).unwrap_or_default().split('x').filter_map(|v| v.parse().ok()).collect();
    let (pw, ph) = (size.first().copied().unwrap_or(400), size.get(1).copied().unwrap_or(300));
    let (r, err, _) = c.tool(
        "draw",
        json!({"window":cap,"marks":[
            {"kind":"box","on":[10,10,40,20],"id":"p1"},
            {"kind":"box","on":[0,0,pw,ph],"id":"p2"}
        ]}),
    )?;
    want(
        &mut problems,
        "two marks on the window picture",
        !err && r.contains("p1") && r.contains("p2"),
    );
    let (l, _) = until(c, &w, |l| listed(l, "p1").is_some())?;
    let p0 = listed(&l, "p1").map(|x| x.0).unwrap_or_default();
    // The window moves back: p1 moves with it.
    win32::move_window_no_activate(t.hwnd, frame[0], frame[1]);
    let (l, took) = until(c, &w, |l| listed(l, "p1").is_some_and(|x| x.0 == shift(p0, -40, -30)))?;
    println!("  p1 followed the move in {} ms", took.as_millis());
    if listed(&l, "p1").is_none_or(|x| x.0 != shift(p0, -40, -30)) {
        println!("  p1 was at {p0:?}, marks now:\n{l}");
    }
    want(
        &mut problems,
        "picture mark moves with its window",
        listed(&l, "p1").is_some_and(|x| x.0 == shift(p0, -40, -30)),
    );
    // The list scrolls: p2 (over it) goes, p1 (elsewhere) stays.
    let _ = c.tool("batch", json!({"window":w,"steps":[{"op":"scroll","ref":items,"value":"bottom"}]}))?;
    let (l, took) = until(c, &w, |l| listed(l, "p2").is_none())?;
    println!("  p2 went after the scroll in {} ms", took.as_millis());
    want(
        &mut problems,
        "picture mark over the scrolled list goes",
        listed(&l, "p2").is_none(),
    );
    want(&mut problems, "picture mark away from the scroll stays", listed(&l, "p1").is_some());

    // 4. A page change (the window's title): p1 goes, the element mark stays.
    want(
        &mut problems,
        "the test window retitled itself",
        winevent::retitle_test_window(t.hwnd, true),
    );
    let (l, took) = until(c, &w, |l| listed(l, "p1").is_none())?;
    println!("  p1 went after the page change in {} ms", took.as_millis());
    if listed(&l, "p1").is_some() {
        println!("  marks after the page change:\n{l}");
    }
    want(&mut problems, "picture mark goes when the page changes", listed(&l, "p1").is_none());
    want(&mut problems, "element mark stays through a retitle", listed(&l, "b1").is_some());
    winevent::retitle_test_window(t.hwnd, false);
    let _ = c.tool("draw", json!({"window":w,"clear":"all"}))?;
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{} problem(s): {}", problems.len(), problems.join("; ")))
    }
}
