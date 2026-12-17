//! `mutate-demo`: act through UIA patterns only, in windows this command launched.

use std::time::Duration;

use crate::apps::{self, Launched, Scratch};
use crate::log::{RunLog, V};
use crate::sys::uia::{InvokeReport, TextReport, Worker};
use crate::sys::win32;

const JOB: Duration = Duration::from_secs(30);

fn ms(us: u64) -> String {
    format!("{:.2}", us as f64 / 1000.0)
}

pub fn run(log: &mut RunLog) -> Result<(), String> {
    let worker = Worker::spawn(2000, 5000)?;

    // --- Notepad: set text, read back ------------------------------------
    println!("[notepad] launching with a scratch file");
    let scratch = apps::Scratch::create("mutate").map_err(|e| e.to_string())?;
    match apps::launch(&apps::notepad().with_scratch(&scratch)) {
        Err(e) => {
            println!("  skipped: {e}");
            scratch.remove();
        }
        Ok(l) => {
            std::thread::sleep(Duration::from_millis(1000));
            let h = l.hwnd;
            let text = "skyclimb mutate-demo: hello \"quoted\"\nsecond line 12345";
            let prefix = scratch.tab_prefix.clone();
            match worker.run(JOB, move |u| u.notepad_guarded_set(h, &prefix, text, Duration::from_millis(1000))) {
                Err(e) => println!("  UIA job failed: {e:?}"),
                Ok(Err(e)) => println!("  {e}"),
                Ok(Ok(r)) => report_text(&r, log),
            }
            finish_notepad(&worker, l, &scratch);
        }
    }

    // --- Calculator: 2 + 3 = ---------------------------------------------
    println!("[calculator] launching");
    match apps::launch(&apps::calculator()) {
        Err(e) => println!("  skipped: {e}"),
        Ok(l) => {
            std::thread::sleep(Duration::from_millis(1500));
            let h = l.hwnd;
            let r = worker.run(JOB, move |u| {
                u.invoke_sequence(
                    h,
                    &["clearButton", "num2Button", "plusButton", "num3Button", "equalButton"],
                    "CalculatorResults",
                    "5",
                    Duration::from_millis(1000),
                )
            });
            match r {
                Err(e) => println!("  UIA job failed: {e:?}"),
                Ok(r) => report_invoke(&r, log),
            }
            let cr = l.close(|_| {});
            println!("  closed: {} ({} ms)", cr.closed, cr.waited.as_millis());
        }
    }
    log.flush();
    Ok(())
}

fn report_invoke(r: &InvokeReport, log: &mut RunLog) {
    for s in &r.steps {
        println!(
            "  invoke {:<12} find {:>7} ms  dispatch {:>7} ms  ok {}  foreground: {}{}",
            s.id,
            ms(s.find_us),
            ms(s.dispatch_us),
            s.ok,
            s.foreground,
            s.error.as_ref().map(|e| format!("  error: {e}")).unwrap_or_default()
        );
        log.record(&[
            ("op", V::S("mutate")),
            ("app", V::S("calculator")),
            ("action", V::S("Invoke")),
            ("target", V::S(&s.id)),
            ("ok", V::B(s.ok)),
            ("find_us", V::U(s.find_us)),
            ("dispatch_us", V::U(s.dispatch_us)),
            ("foreground", V::S(&s.foreground)),
        ]);
    }
    println!(
        "  outcome: {}  result element name: {:?}  settle {} ms ({} readbacks)  last readback {} ms",
        r.outcome,
        r.result_text,
        ms(r.settle_us),
        r.readbacks,
        ms(r.verify_us)
    );
    log.record(&[
        ("op", V::S("verify")),
        ("app", V::S("calculator")),
        ("outcome", V::S(r.outcome)),
        ("settle_us", V::U(r.settle_us)),
        ("verify_us", V::U(r.verify_us)),
        ("readbacks", V::U(r.readbacks as u64)),
    ]);
}

fn report_text(r: &TextReport, log: &mut RunLog) {
    println!("  target: {} ({}), route: {}", r.target_role, r.patterns, r.route);
    println!(
        "  outcome: {}  find {} ms  dispatch {} ms  settle {} ms ({} readbacks)  last readback {} ms",
        r.outcome,
        ms(r.find_us),
        ms(r.dispatch_us),
        ms(r.settle_us),
        r.readbacks,
        ms(r.verify_us)
    );
    println!("  foreground: {}", r.foreground);
    for n in &r.notes {
        println!("  note: {n}");
    }
    log.record(&[
        ("op", V::S("mutate")),
        ("app", V::S("notepad")),
        ("action", V::S(r.route)),
        ("outcome", V::S(r.outcome)),
        ("find_us", V::U(r.find_us)),
        ("dispatch_us", V::U(r.dispatch_us)),
        ("settle_us", V::U(r.settle_us)),
        ("verify_us", V::U(r.verify_us)),
        ("readbacks", V::U(r.readbacks as u64)),
        ("foreground", V::S(&r.foreground)),
    ]);
}

pub struct NotepadCleanup {
    pub tab_closed: bool,
    pub window_closed: bool,
    /// Set when the window was left open because it still holds tabs this run did not create.
    pub other_tabs: Option<i32>,
}

/// Close our scratch tab, answering "Don't save" only on a prompt that names our file. The window
/// is closed only if no tab is left in it; a window that still holds tabs this run did not create
/// (Notepad restores the owner's session into new windows) is left open and reported. The scratch
/// file is deleted only if our tab is gone, so Notepad's saved session never points at a missing file.
pub fn finish_notepad(worker: &Worker, l: Launched, scratch: &Scratch) -> NotepadCleanup {
    let h = l.hwnd;
    let (prefix, stem) = (scratch.tab_prefix.clone(), scratch.stem.clone());
    let tab = worker.run(JOB, move |u| u.notepad_close_tab(h, &prefix, &stem));
    let tab_closed = matches!(tab, Ok(Ok(true)));
    let mut c = NotepadCleanup {
        tab_closed,
        window_closed: !win32::is_window(h),
        other_tabs: None,
    };
    if !tab_closed {
        println!("  our scratch tab did not close cleanly ({tab:?}); window left open");
    } else if !c.window_closed {
        let prefix = scratch.tab_prefix.clone();
        match worker.run(JOB, move |u| u.notepad_tab_state(h, &prefix)) {
            Ok(Ok((0, _, _))) => {
                let cr = l.close(|_| {});
                c.window_closed = cr.closed;
            }
            Ok(Ok((n, _, _))) => c.other_tabs = Some(n),
            other => println!("  tab count unreadable ({other:?}); window left open"),
        }
    }
    match c.other_tabs {
        Some(n) => println!("  scratch tab closed; window left open: it holds {n} tab(s) this run did not create"),
        None => println!("  scratch tab closed: {tab_closed}; window closed: {}", c.window_closed),
    }
    if tab_closed {
        scratch.remove();
    } else {
        println!("  left scratch file in place: {}", scratch.path.display());
    }
    c
}
